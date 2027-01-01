use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use snip_geometry::Point;
use windows::Win32::Foundation::COLORREF;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, LWA_ALPHA, MSG, MsgWaitForMultipleObjects,
    PM_REMOVE, PeekMessageW, QS_ALLINPUT, SetLayeredWindowAttributes, TranslateMessage,
    WINDOW_STYLE, WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use super::*;
use crate::fixtures::rect;

mod embedded;
mod panels;
mod parts;
mod retries;
mod web;
mod window_list;

fn part(control: u16, rect: Rect, depth: u16) -> Zone {
    Zone {
        rect,
        kind: ZoneKind::Part,
        control,
        depth,
        raw_depth: 0,
    }
}

fn child_zone(rect: Rect) -> Zone {
    Zone {
        kind: ZoneKind::Child,
        ..part(0, rect, 1)
    }
}

fn complete(parts: Vec<Zone>) -> Snapshot<Zone> {
    Snapshot {
        parts,
        truncated: false,
    }
}

struct FakePartsEnv<F> {
    frame: Option<WindowFrame>,
    chromium: Option<u64>,
    native_children: Vec<Zone>,
    failure: ReadError,
    capped: Option<u64>,
    /// None once the client is ready, otherwise the number of failed starts left.
    client_failures: Option<u32>,
    now: Instant,
    retry_gap: Duration,
    retry_gaps: usize,
    renderers: HashMap<u64, Vec<(HWND, Rect)>>,
    on_snapshot: F,
}

impl<F> FakePartsEnv<F> {
    fn new(on_snapshot: F) -> Self {
        Self {
            frame: None,
            chromium: None,
            native_children: Vec::new(),
            failure: ReadError::Unavailable,
            capped: None,
            client_failures: None,
            now: Instant::now(),
            retry_gap: Duration::ZERO,
            retry_gaps: 0,
            renderers: HashMap::new(),
            on_snapshot,
        }
    }
}

impl<F> PartsEnv for FakePartsEnv<F>
where
    F: FnMut(&mut Instant, HWND, Rect, Instant) -> Option<Vec<Zone>>,
{
    fn current(&self, job: &Job) -> bool {
        job.frame.is_none_or(|frame| same_frame(frame, self.frame))
    }

    fn has_client(&self) -> bool {
        self.client_failures.is_none()
    }

    fn remake_client(&mut self) {
        self.client_failures = self.client_failures.and_then(|n| n.checked_sub(1));
    }

    fn skip_window(&mut self, _hwnd: HWND) -> bool {
        false
    }

    fn clip(&mut self, window: Rect) -> Rect {
        window
    }

    fn window_kind(&mut self, hwnd: HWND) -> WindowKind {
        if self.chromium.map(hwnd_of) == Some(hwnd) {
            WindowKind::Chromium
        } else {
            WindowKind::Other
        }
    }

    fn placement(&mut self, _window: Rect) -> Placement {
        100.into()
    }

    fn children_and_renderers(
        &mut self,
        hwnd: HWND,
        _window: Rect,
        _kind: WindowKind,
    ) -> (Vec<Zone>, Vec<(HWND, Rect)>) {
        let list = self
            .renderers
            .get(&(hwnd.0 as usize as u64))
            .cloned()
            .unwrap_or_default();
        let children = list
            .iter()
            .rev()
            .map(|&(_, r)| Zone {
                rect: r,
                kind: ZoneKind::Child,
                depth: 1,
                raw_depth: 0,
                control: 0,
            })
            .chain(self.native_children.iter().copied())
            .collect();
        (children, list)
    }

    fn now(&mut self) -> Instant {
        self.now
    }

    fn retry_gap(&mut self) -> Duration {
        self.retry_gaps += 1;
        self.retry_gap
    }

    fn snapshot_one(
        &mut self,
        hwnd: HWND,
        area: Rect,
        _children: &[Zone],
        _scale: u32,
        _view: View,
        deadline: Instant,
    ) -> Result<Snapshot<Zone>, ReadError> {
        (self.on_snapshot)(&mut self.now, hwnd, area, deadline)
            .map(|parts| Snapshot {
                parts,
                truncated: self.capped.map(hwnd_of) == Some(hwnd),
            })
            .ok_or(if self.now >= deadline {
                ReadError::TimedOut
            } else {
                self.failure
            })
    }

    fn browser_page(
        &mut self,
        _hwnd: HWND,
        job: &Job,
        _clip: Rect,
        deadline: Instant,
    ) -> Result<(ZoneTree, Rect, BrowserPage), ReadError> {
        let (renderer, area) = self.renderers[&job.id][0];
        self.snapshot_one(renderer, area, &[], 100, View::Pages, deadline)?;
        Err(ReadError::Unavailable)
    }
}

fn test_parts_job(id: u64, window: Rect, ahead: bool) -> Job {
    Job {
        ahead,
        ..Job::new(Stage::Parts, 0, id, window, None, Arc::default())
    }
}

fn mixed_dpi_placement(scale: u32) -> Placement {
    use snip_geometry::{Layout, Monitor, MonitorId};
    let screen = |id, left, right, scale_percent| Monitor {
        id: MonitorId(id),
        bounds: rect(left, 0, right, 900),
        scale_percent,
        hdr: false,
    };
    Placement {
        scale,
        layout: Some(Layout::new(vec![screen(0, -1200, 0, 100), screen(1, 0, 1200, 150)]).unwrap()),
    }
}

fn picture_layout(tree: &ZoneTree, panes: &[Rect]) -> Box<PanelLayout> {
    Box::new(PanelLayout {
        panes: panes.iter().map(|&r| part(50_033, r, 1)).collect(),
        native: PanelNative::from_tree(tree).unwrap(),
        placement: 100.into(),
    })
}

fn default_hit(tree: &ZoneTree, x: i32, y: i32) -> Rect {
    let mut chain = tree.chain(Point { x, y });
    snip_geometry::ZoneLevel::default()
        .build(&mut chain, ZoneScale::new(100))
        .unwrap()
        .rect
}

const X: i32 = 120;
const Y: i32 = 140;

/// `(x, y, w, h)` relative to the test window, as screen pixels.
fn at(x: i32, y: i32, w: i32, h: i32) -> Rect {
    rect(X + x, Y + y, X + x + w, Y + y + h)
}

/// An invisible (alpha 0), click-through, never-activated 400 × 300 window with a few
/// standard controls, destroyed on drop.
struct TestWindow {
    hwnd: HWND,
}

impl TestWindow {
    fn new() -> TestWindow {
        // SAFETY: plain window creation on this thread with system classes; the parent
        // handles are the windows made just before.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("snip-zones-test"),
                WS_POPUP | WS_VISIBLE,
                X,
                Y,
                400,
                300,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA).unwrap();
            let child = |class: PCWSTR, parent: HWND, style: WINDOW_STYLE, r: [i32; 4]| {
                CreateWindowExW(
                    Default::default(),
                    class,
                    w!("z"),
                    WS_CHILD | style,
                    r[0],
                    r[1],
                    r[2],
                    r[3],
                    Some(parent),
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            child(w!("BUTTON"), hwnd, WS_VISIBLE, [10, 10, 100, 30]);
            child(w!("EDIT"), hwnd, WS_VISIBLE, [10, 50, 200, 24]);
            // Too small, and hidden: left out.
            child(w!("BUTTON"), hwnd, WS_VISIBLE, [300, 10, 5, 5]);
            child(w!("BUTTON"), hwnd, WINDOW_STYLE(0), [300, 40, 50, 20]);
            // Half outside the window: clipped.
            child(w!("BUTTON"), hwnd, WS_VISIBLE, [380, 280, 60, 60]);
            let panel = child(w!("STATIC"), hwnd, WS_VISIBLE, [220, 100, 150, 100]);
            child(w!("BUTTON"), panel, WS_VISIBLE, [10, 10, 60, 40]);
            // Half outside its panel: clipped to the panel.
            child(w!("BUTTON"), panel, WS_VISIBLE, [120, 80, 60, 40]);
            TestWindow { hwnd }
        }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: the window this thread made; destroying it destroys its children.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// A source with no workers: the test takes the jobs and sends what they came to.
fn source_without_workers() -> (
    ZoneSource,
    Receiver<Job>,
    Sender<Done>,
    Receiver<ListRequest>,
) {
    let (lists, requests) = channel();
    let (source, children, done) = test_source(channel().0, lists);
    (source, children, done, requests)
}

fn source_with_parts() -> (ZoneSource, Receiver<Job>, Sender<Done>, Receiver<Job>) {
    let (parts, requests) = channel();
    let (source, children, done) = test_source(parts, channel().0);
    (source, children, done, requests)
}

fn test_source(
    parts: Sender<Job>,
    lists: Sender<ListRequest>,
) -> (ZoneSource, Receiver<Job>, Sender<Done>) {
    let (children, children_jobs) = channel();
    let (done_tx, done) = channel();
    let source = ZoneSource {
        children,
        parts,
        done,
        next_reply: None,
        session: Arc::new(AtomicU64::new(0)),
        wake: None,
        cache: IdMap::default(),
        windows: None,
        frames: Arc::default(),
        windows_asked: false,
        lists,
        progress: Arc::default(),
        popups: Vec::new(),
        waiting_cards: None,
        last_hover: None,
        popup_busy: Arc::default(),
        desktop: RefCell::default(),
        ahead: None,
        cards: Vec::new(),
        cards_state: State::NotAsked,
    };
    (source, children_jobs, done_tx)
}
