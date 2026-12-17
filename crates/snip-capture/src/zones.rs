//! Zones for Rectangle mode: the child windows and the UI Automation parts of a top-level
//! window, gathered off the overlay's thread.
//!
//! [`ZoneSource`] is what the overlay calls on every hover frame: [`ZoneSource::request`]
//! only queues work, [`ZoneSource::poll`] takes in what the workers finished and
//! [`ZoneSource::get`] returns the best tree so far. Two worker threads do the work: one
//! lists child windows (well under a millisecond), the other owns COM and one UI Automation
//! client and takes one snapshot of the window at a time, so a slow application never holds
//! up child windows of the next one. Windows asked for ahead ([`ZoneSource::prefetch`])
//! wait behind every hover's request.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect, WindowInfo, Zone, ZoneKind, ZoneScale, ZoneTree};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, FindWindowExW, GWL_STYLE, GetClassNameW, GetParent, GetWindowLongW,
    GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, WS_VISIBLE,
};
use windows::core::{BOOL, w};

use crate::LumaGrid;
use crate::uia::View;
use crate::windows::{frame_bounds, is_cloaked, is_shell_desktop, virtual_screen_bounds};

/// The smallest child window offered, in pixels on each side.
pub const MIN_CHILD_PX: u32 = 8;

/// The child windows of top-level window `hwnd`: visible, at least [`MIN_CHILD_PX`] on each
/// side, each clipped to its parent's visible bounds (the top-level window's visible
/// frame, as [`crate::window_snapshot`] gives it). Physical pixels on the virtual screen
/// when the process is per-monitor DPI aware.
///
/// In [`ZoneTree`] order: a child window later in the list is on top of an earlier one it
/// overlaps. Empty for a cloaked window or one that is gone.
pub fn child_zones(hwnd: HWND) -> Vec<Zone> {
    let Some(window) = top_level_bounds(hwnd) else {
        return Vec::new();
    };
    collect_children(hwnd, window, false, false).0
}

/// [`child_zones`] with the top-level window's visible frame already known, for a window
/// that was visible in the frozen picture (even if it hid itself since).
fn child_zones_in(hwnd: HWND, window: Rect) -> Vec<Zone> {
    collect_children(hwnd, window, false, true).0
}

/// [`child_zones_in`] plus any visible descendant `Chrome_RenderWidgetHostHWND` renderers
/// (such as WebView2 hosted inside a WPF/Win32 window), topmost first (as `EnumChildWindows`
/// enumerates them).
fn child_zones_and_renderers(hwnd: HWND, window: Rect) -> (Vec<Zone>, Vec<(HWND, Rect)>) {
    collect_children(hwnd, window, true, true)
}

fn collect_children(
    hwnd: HWND,
    window: Rect,
    collect_renderers: bool,
    allow_hidden_top: bool,
) -> (Vec<Zone>, Vec<(HWND, Rect)>) {
    // SAFETY: plain read-only query.
    let top_visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let mut state = ChildState {
        top: hwnd,
        window,
        top_visible,
        allow_hidden_top,
        clips: IdMap::default(),
        zones: Vec::new(),
        collect_renderers,
        renderers: Vec::new(),
    };
    // SAFETY: the callback only accesses `state`, which outlives the call. A failed
    // enumeration leaves what was collected so far.
    let _ = unsafe {
        EnumChildWindows(
            Some(hwnd),
            Some(collect_child),
            LPARAM((&raw mut state) as isize),
        )
    };
    state.finish()
}

/// The visible frame of top-level window `hwnd`, or `None` when it is gone or cloaked.
fn top_level_bounds(hwnd: HWND) -> Option<Rect> {
    let raw = window_rect(hwnd)?;
    if is_cloaked(hwnd) {
        return None;
    }
    let bounds = frame_bounds(hwnd, raw);
    (!bounds.is_empty()).then_some(bounds)
}

fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: `r` is a valid out pointer.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

struct ChildState {
    top: HWND,
    window: Rect,
    top_visible: bool,
    allow_hidden_top: bool,
    /// Only visible, nonempty clips can contribute to a descendant.
    clips: IdMap<isize, Rect>,
    zones: Vec<Zone>,
    collect_renderers: bool,
    renderers: Vec<(HWND, Rect)>,
}

impl ChildState {
    fn finish(mut self) -> (Vec<Zone>, Vec<(HWND, Rect)>) {
        // `EnumChildWindows` lists siblings in z-order, topmost first: the tree wants child
        // zones bottommost first (topmost last), while embedded renderers are snapshotted
        // topmost first so foreground renderers take priority and occlude ones below them.
        self.zones.reverse();
        (self.zones, self.renderers)
    }

    fn visit(
        &mut self,
        h: HWND,
        parent: impl FnOnce() -> HWND,
        is_visible: impl FnOnce() -> bool,
        style: impl FnOnce() -> u32,
        rect: impl FnOnce() -> Option<Rect>,
        is_renderer: impl FnOnce() -> bool,
    ) {
        let visible = if self.top_visible || !self.allow_hidden_top {
            is_visible()
        } else {
            style() & WS_VISIBLE.0 != 0
        };
        if !visible {
            return;
        }
        let parent = parent();
        let parent_clip = if parent == self.top {
            Some(self.window)
        } else {
            self.clips.get(&(parent.0 as isize)).copied()
        };
        let Some(clip) = parent_clip.and_then(|p| rect()?.intersect(&p)) else {
            return;
        };
        self.clips.insert(h.0 as isize, clip);
        if clip.width() >= MIN_CHILD_PX && clip.height() >= MIN_CHILD_PX {
            self.zones.push(Zone {
                rect: clip,
                kind: ZoneKind::Child,
                depth: 1,
                raw_depth: 0,
                control: 0,
            });
            if self.collect_renderers && is_renderer() {
                self.renderers.push((h, clip));
            }
        }
    }
}

fn is_chrome_renderer(h: HWND) -> bool {
    const NAME: &str = "Chrome_RenderWidgetHostHWND";
    // Room beyond NAME.len() (27) so a longer class sharing the prefix is not truncated to it.
    let mut buf = [0u16; 32];
    // SAFETY: the stack buffer is valid for its slice length.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    n > 0 && buf[..n as usize].iter().copied().eq(NAME.encode_utf16())
}

unsafe extern "system" fn collect_child(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut ChildState` that `collect_children` passed, alive during the
    // enumeration and used by nothing else meanwhile.
    let state = unsafe { &mut *(data.0 as *mut ChildState) };
    let top = state.top;
    state.visit(
        h,
        // SAFETY: plain read-only query. Children come after their parent in the enumeration.
        || unsafe { GetParent(h) }.unwrap_or(top),
        // SAFETY: plain read-only query; false when an ancestor is hidden too.
        || unsafe { IsWindowVisible(h) }.as_bool(),
        // SAFETY: plain read-only query on the enumerated child handle.
        || unsafe { GetWindowLongW(h, GWL_STYLE) as u32 },
        || window_rect(h),
        || is_chrome_renderer(h),
    );
    BOOL(1)
}

/// True when window `hwnd` belongs to this process: Facet's own windows get no UI
/// Automation snapshot.
fn is_own_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out pointer.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    thread != 0 && pid == std::process::id()
}

/// Hashes window handles for the maps the overlay reads on every pointer move. Handles
/// come from Windows, not from an attacker, so std's SipHash buys nothing here and costs
/// most of each lookup. A multiply per word, as in Firefox's and rustc's hashers; the
/// rotation brings the well mixed high bits to where the table takes its bucket index.
#[derive(Default, Clone, Copy)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(5) ^ n).wrapping_mul(0xf135_7aea_2e62_a9c5);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

type IdMap<K, V> = HashMap<K, V, BuildHasherDefault<IdHasher>>;

/// Wakes the overlay when a worker has something new: the overlay posts itself a message
/// and calls [`ZoneSource::poll`] from it. Called on a worker thread; keep it short.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// What a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The top-level windows ([`crate::window_snapshot`]); the job's `id` and `window` are
    /// unused.
    Windows,
    /// Wake the overlay after a preceding key-press list on the same queue.
    Wake,
    Children,
    Parts,
    /// Upgrade an already loaded web page to the whole browser.
    Browser,
    Panels,
    /// Narrow the shell band windows of the window list to the cards they show in the
    /// frozen picture ([`ZoneSource::request_cards`]); the job's `id` and `window` are
    /// unused.
    Cards,
}

struct Job {
    stage: Stage,
    /// Where this hover needs parts. Prefetch has no pointer yet.
    pointer: Option<Point>,
    session: u64,
    id: u64,
    window: Rect,
    wake: Option<Wake>,
    picture: Option<PanelJob>,
    /// Asked for ahead ([`ZoneSource::prefetch`]): taken only while no other request waits.
    ahead: bool,
}

struct PanelJob {
    grid: Arc<LumaGrid>,
    bounds: Rect,
    above: Vec<Rect>,
    native: Arc<[Zone]>,
    /// For [`Stage::Cards`]: the shell band windows, each by id with its box.
    cards: Vec<(u64, Rect)>,
}

impl PanelJob {
    fn detect(&self, window: Rect, scale: u32) -> Outcome {
        // Split inside the client surface. Otherwise a slightly inset native
        // pane would be a later overlapping sibling, hiding every inferred cut.
        let client = self
            .native
            .iter()
            .filter(|z| fills_client(window, z.rect) || page_surface(window, z))
            .fold(window, |r, z| r.intersect(&z.rect).unwrap_or(r));
        let panes = crate::panels::panels(&self.grid, self.bounds, client, scale, &self.above);
        if panes.is_empty() {
            return Outcome::Nothing;
        }
        let zones = panes.into_iter().chain(self.native.iter().copied());
        Outcome::Tree(ZoneTree::at_scale(window, zones, ZoneScale::new(scale)))
    }
}

enum Outcome {
    /// The top-level windows, front to back, and the shell band windows among them, each
    /// by id with its box, to narrow to their cards ([`ZoneSource::request_cards`]).
    Windows(Vec<WindowInfo>, Vec<(u64, Rect)>),
    /// The shell windows whose cards were found, each by id with its cards, the first one
    /// first ([`crate::windows::find_cards`]).
    Cards(Vec<(u64, Vec<Rect>)>),
    /// The tree with this stage's zones.
    Tree(ZoneTree),
    /// A page and the area where the browser's own controls are still far away.
    Page(ZoneTree, Rect),
    /// Nothing, for good: the window is gone, is Facet's own, or its application was too
    /// slow.
    Nothing,
    /// Not done yet: a newer request came first, or a browser's controls could not be
    /// read in the background. Ask again when the pointer is back (or nears the controls).
    Later,
}

struct Done {
    session: u64,
    id: u64,
    window: Rect,
    stage: Stage,
    outcome: Outcome,
    panel_native: Option<Arc<[Zone]>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    NotAsked,
    Waiting,
    Done,
}

struct Entry {
    window: Rect,
    tree: ZoneTree,
    children: State,
    parts: State,
    /// The parts wait as asked for ahead: a hover's request asks again, at the front.
    parts_ahead: bool,
    page: Option<Rect>,
    panels: State,
    /// True while `tree` holds pixel-inferred panels installed by [`Stage::Panels`].
    inferred_panels: bool,
    /// Prepared on the worker only if the interior lacks useful parts.
    panel_native: Option<Arc<[Zone]>>,
}

fn fills_client(w: Rect, r: Rect) -> bool {
    r.width() >= w.width() - w.width() / 8 && r.height() >= w.height() - w.height() / 8
}

/// A broad document under the browser controls can occupy less than
/// seven eighths of a short window. Use the same size limits as the
/// renderer lookup, and require it to reach the foot of the window.
fn page_surface(w: Rect, z: &Zone) -> bool {
    let r = z.rect;
    z.control == 50_030
        && r.height() < w.height() - w.height() / 8
        && r.width() >= w.width() - w.width() / 8
        && r.height() >= w.height() - w.height() / 4
        && r.bottom.abs_diff(w.bottom) <= w.height() / 16
}

/// Minimum number of vertically stacked, horizontally aligned generic `Group` rows needed
/// to treat sub-48px `Group` rows (such as Raycast ControlView rows) as non-sparse content.
const GROUP_ROW_MIN_COUNT: usize = 3;
/// Maximum `left` / `width` difference in pixels for generic `Group` rows to count as aligned.
const GROUP_ROW_ALIGN_PX: u32 = 4;
/// Maximum vertical rounding overlap in pixels allowed between adjacent stacked `Group` rows.
const GROUP_ROW_OVERLAP_PX: i32 = 2;

/// True when `z` (clipped to `r`) is a substantial interior control: at least 48x48 px,
/// or a selectable/list row at least 20 px tall (such as 36 px-high Raycast list items
/// at 100 % DPI).
fn useful_interior_part(z: &Zone, r: Rect) -> bool {
    if r.width() >= 48 && r.height() >= 48 {
        return true;
    }
    // Selectable list/menu/tree/data rows: ListItem, MenuItem, TreeItem, DataItem.
    matches!(z.control, 50_007 | 50_011 | 50_024 | 50_029) && r.width() >= 48 && r.height() >= 20
}

/// True when `z` (clipped to `r`) is a candidate generic `Group` row (e.g. Raycast exposes
/// list items as ControlView Groups). A single `Group` does not count on its own; see
/// [`has_aligned_group_rows`].
fn group_row_candidate(z: &Zone, r: Rect) -> bool {
    z.control == 50_026 && r.width() >= 96 && r.height() >= 20
}

/// True when `rows` contains at least [`GROUP_ROW_MIN_COUNT`] vertically stacked `Group`
/// rows whose `left` values and `width` values each span at most [`GROUP_ROW_ALIGN_PX`].
fn has_aligned_group_rows(rows: &mut [Rect]) -> bool {
    if rows.len() < GROUP_ROW_MIN_COUNT {
        return false;
    }
    rows.sort_unstable_by_key(|r| (r.left, r.width()));
    let mut by_width: Vec<Rect> = Vec::new();
    let mut ys: Vec<(i32, i32)> = Vec::new();
    for i in 0..rows.len() {
        let min_left = rows[i].left;
        if i > 0 && min_left == rows[i - 1].left {
            continue;
        }
        let end =
            i + rows[i..].partition_point(|r| r.left.abs_diff(min_left) <= GROUP_ROW_ALIGN_PX);
        if end - i < GROUP_ROW_MIN_COUNT {
            continue;
        }
        by_width.clear();
        by_width.extend_from_slice(&rows[i..end]);
        by_width.sort_unstable_by_key(Rect::width);
        for j in 0..by_width.len() {
            let min_width = by_width[j].width();
            if j > 0 && min_width == by_width[j - 1].width() {
                continue;
            }
            let w_end =
                j + by_width[j..].partition_point(|r| r.width() - min_width <= GROUP_ROW_ALIGN_PX);
            if w_end - j < GROUP_ROW_MIN_COUNT {
                continue;
            }
            ys.clear();
            ys.extend(by_width[j..w_end].iter().map(|r| (r.top, r.bottom)));
            ys.sort_unstable_by_key(|&(top, bottom)| (bottom, top));
            let mut count = 1usize;
            let mut prev_bottom = ys[0].1;
            for &(top, bottom) in &ys[1..] {
                if top.saturating_add(GROUP_ROW_OVERLAP_PX) >= prev_bottom && bottom > prev_bottom {
                    count += 1;
                    prev_bottom = bottom;
                    if count >= GROUP_ROW_MIN_COUNT {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn has_useful_interior(items: impl IntoIterator<Item = (Zone, Rect)>) -> bool {
    let mut group_rows = Vec::new();
    for (z, r) in items {
        if useful_interior_part(&z, r) {
            return true;
        }
        if group_row_candidate(&z, r) {
            group_rows.push(r);
        }
    }
    has_aligned_group_rows(&mut group_rows)
}

/// True when `tree` contains at least one UI Automation part beyond near-full window/page
/// surfaces or a bare `Document`.
fn has_real_parts(tree: &ZoneTree) -> bool {
    let w = tree.window().rect;
    tree.zones().skip(1).any(|z| {
        z.kind == ZoneKind::Part
            && z.control != 50_030
            && !fills_client(w, z.rect)
            && !page_surface(w, &z)
    })
}

/// Ignore title-bar controls and near-full client surfaces when deciding
/// whether an app exposes its layout. Chromium can have dozens of toolbar
/// buttons before it exposes the first page control. Worker threads only.
fn sparse(tree: &ZoneTree) -> bool {
    let w = tree.window().rect;
    // Zones are placed largest first. No page surface can be smaller than
    // half the window (at least 7/8 of its width and 3/4 of its height).
    let half = u64::from(w.width()) * u64::from(w.height()) / 2;
    if let Some(page) = tree
        .zones()
        .skip(1)
        .take_while(|z| u64::from(z.rect.width()) * u64::from(z.rect.height()) >= half)
        .find(|z| page_surface(w, z))
    {
        return !has_useful_interior(tree.zones().filter_map(|z| {
            let r = z.rect.intersect(&page.rect)?;
            (!fills_client(page.rect, r)).then_some((z, r))
        }));
    }
    !has_useful_interior(tree.zones().skip(1).filter_map(|z| {
        let r = z.rect;
        (r.bottom.abs_diff(w.top) > w.height() / 8
            && r.top.abs_diff(w.bottom) > w.height() / 8
            && !fills_client(w, r))
        .then_some((z, r))
    }))
}

/// The zones of the windows the pointer has been over during one overlay session, filled
/// in by two worker threads. Start it once at launch, so the first snapshot does not pay for
/// starting COM and the UI Automation client; call it from one thread (the overlay's).
pub struct ZoneSource {
    children: Sender<Job>,
    parts: Sender<Job>,
    done: Receiver<Done>,
    /// The current session; the workers skip jobs of an older one.
    session: Arc<AtomicU64>,
    wake: Option<Wake>,
    cache: IdMap<u64, Entry>,
    /// The top-level windows of this session, once listed.
    windows: Option<Vec<WindowInfo>>,
    windows_asked: bool,
    /// Which top-level windows are the shell's desktop ([`ZoneSource::is_desktop`]), as
    /// looked up this session.
    desktop: RefCell<IdMap<u64, bool>>,
    /// The session whose window list was asked for at the key press
    /// ([`ZoneSource::windows_ahead`]).
    ahead: Option<u64>,
    /// The shell band windows of the window list, each by id with its box: they get no
    /// pixel-inferred panels, and wait for their cards ([`ZoneSource::request_cards`]).
    cards: Vec<(u64, Rect)>,
    cards_state: State,
}

impl ZoneSource {
    /// Starts the two worker threads. The UI Automation worker joins COM's multithreaded
    /// apartment and makes its client right away.
    pub fn start() -> std::io::Result<ZoneSource> {
        let session = Arc::new(AtomicU64::new(0));
        let (done_tx, done) = channel();
        let (children_tx, children_rx) = channel::<Job>();
        let (parts_tx, parts_rx) = channel::<Job>();
        {
            let (done_tx, session) = (done_tx.clone(), Arc::clone(&session));
            // In COM's multithreaded apartment for the UI Automation look at what
            // frameless popups show, when the window list has one.
            std::thread::Builder::new()
                .name("zones-children".into())
                .spawn(move || {
                    snip_win::with_mta(|| children_worker(&children_rx, &done_tx, &session));
                })?;
        }
        {
            let session = Arc::clone(&session);
            std::thread::Builder::new()
                .name("zones-uia".into())
                .spawn(move || {
                    snip_win::with_mta(|| {
                        let client = crate::uia::Client::new().ok();
                        parts_worker(client.as_ref(), &parts_rx, &done_tx, &session);
                    });
                })?;
        }
        Ok(ZoneSource {
            children: children_tx,
            parts: parts_tx,
            done,
            session,
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        })
    }

    /// Starts an overlay session: forgets every window's zones (kept since the last session
    /// ended) and whatever the workers still had queued, and wakes the overlay with `wake`
    /// when new zones are ready.
    ///
    /// A window list asked for at the key press ([`ZoneSource::windows_ahead`]) is this
    /// session's: when it is in already, [`ZoneSource::windows`] has it at once and
    /// [`ZoneSource::request_windows`] asks for nothing.
    pub fn begin_session(&mut self, wake: Wake) {
        let session = self.session.load(Ordering::Relaxed);
        let ahead = self.ahead == Some(session) && self.wake.is_none();
        if !ahead {
            self.end_session();
            self.forget_windows();
        }
        self.cache.clear();
        // windows_ahead cleared the previous list. A poll between the key
        // press and the first frame may already have taken in this one.
        self.windows_asked = self.windows.is_some();
        self.desktop.get_mut().clear();
        while let Ok(done) = self.done.try_recv() {
            if ahead
                && !self.windows_asked
                && done.session == session
                && let Outcome::Windows(list, cards) = done.outcome
            {
                self.windows = Some(list);
                self.cards = cards;
                self.windows_asked = true;
            }
        }
        self.wake = Some(wake);
    }

    /// Ends the session: the workers skip what is still queued, and nothing more wakes the
    /// overlay. What it gathered is freed by [`ZoneSource::trim_idle`] or when the next
    /// session begins, not here: the session ends as the overlay closes (a capture on its
    /// way to the clipboard), where freeing every window's tree would only add to the wait.
    pub fn end_session(&mut self) {
        self.session.fetch_add(1, Ordering::Relaxed);
        self.wake = None;
    }

    /// Frees what the last session gathered (every hovered window's tree, the window list)
    /// and its memory: for Core's idle trim, off any capture's path. Does nothing while a
    /// session is open.
    pub fn trim_idle(&mut self) {
        if self.wake.is_some() {
            return;
        }
        self.cache = IdMap::default();
        self.ahead = None;
        self.forget_windows();
        self.cards = Vec::new();
        self.windows_asked = false;
        *self.desktop.get_mut() = IdMap::default();
        while self.done.try_recv().is_ok() {}
    }

    /// Asks for the zones of top-level window `id` (its `HWND`, as
    /// [`snip_geometry::WindowInfo::id`]) whose visible frame is `window`, with its UI
    /// Automation parts when `parts` is set. Never waits: it only queues what is not cached
    /// or queued yet, so call it on every hover frame. A different `window` for the same
    /// `id` starts over.
    pub fn request(&mut self, id: u64, window: Rect, parts: bool) {
        self.request_inner(id, window, parts, None);
    }

    /// Asks for the parts at `p`. A returned page interior needs another
    /// request when the pointer leaves it, even inside the same window.
    pub fn request_at(&mut self, id: u64, window: Rect, p: Point) -> Option<Rect> {
        self.request_inner(id, window, true, Some(p))
    }

    fn request_inner(
        &mut self,
        id: u64,
        window: Rect,
        parts: bool,
        p: Option<Point>,
    ) -> Option<Rect> {
        let entry = self.cache.entry(id).or_insert_with(|| Entry::new(window));
        if entry.window != window {
            *entry = Entry::new(window);
        }
        let session = self.session.load(Ordering::Relaxed);
        let job = |stage: Stage, wake: &Option<Wake>| Job {
            stage,
            pointer: p,
            session,
            id,
            window,
            wake: wake.clone(),
            picture: None,
            ahead: false,
        };
        if entry.children == State::NotAsked {
            entry.children = State::Waiting;
            let _ = self.children.send(job(Stage::Children, &self.wake));
        }
        let ahead = entry.parts == State::Waiting && entry.parts_ahead;
        if parts && let Some(page) = entry.page {
            if p.is_some_and(|p| page.contains(p)) {
                return Some(page);
            }
            if entry.parts != State::Waiting {
                entry.parts = State::Waiting;
                let _ = self.parts.send(job(Stage::Browser, &self.wake));
            }
        } else if parts && (entry.parts == State::NotAsked || ahead) {
            entry.parts = State::Waiting;
            entry.parts_ahead = false;
            let _ = self.parts.send(job(Stage::Parts, &self.wake));
        }
        None
    }

    /// Asks ahead for the UI Automation parts (with the child windows) of top-level window
    /// `id` whose visible frame is `window`, before the pointer gets there: the worker takes
    /// it only while no [`ZoneSource::request`] waits, and a request for it then is taken at
    /// once. Does nothing for a window already asked for. Never waits.
    pub fn prefetch(&mut self, id: u64, window: Rect) {
        let entry = self.cache.entry(id).or_insert_with(|| Entry::new(window));
        if entry.window != window || entry.parts != State::NotAsked {
            return;
        }
        entry.parts = State::Waiting;
        entry.parts_ahead = true;
        let _ = self.parts.send(Job {
            stage: Stage::Parts,
            pointer: None,
            session: self.session.load(Ordering::Relaxed),
            id,
            window,
            wake: self.wake.clone(),
            picture: None,
            ahead: true,
        });
    }

    /// Only after both native results, once per window in this session.
    /// Never for a shell band window: its zone is the whole card it shows.
    pub fn needs_panels(&self, id: u64) -> bool {
        !self.is_band(id) && self.cache.get(&id).and_then(Entry::panel_input).is_some()
    }

    /// Shares the session's frozen pixels with the child-window worker. Called
    /// on readback completion, never from a mouse move.
    pub fn request_panels(&mut self, id: u64, bounds: Rect, grid: &Arc<LumaGrid>, above: &[Rect]) {
        if self.is_band(id) {
            return;
        }
        let Some(entry) = self.cache.get_mut(&id) else {
            return;
        };
        let Some(native) = entry.panel_input() else {
            return;
        };
        let job = Job {
            stage: Stage::Panels,
            pointer: None,
            session: self.session.load(Ordering::Relaxed),
            id,
            window: entry.window,
            wake: self.wake.clone(),
            picture: Some(PanelJob {
                grid: Arc::clone(grid),
                bounds,
                above: above.to_vec(),
                native: Arc::clone(native),
                cards: Vec::new(),
            }),
            ahead: false,
        };
        entry.panels = if self.children.send(job).is_ok() {
            State::Waiting
        } else {
            State::Done
        };
    }

    /// Asks for the top-level windows now, at the key press, for the session about to
    /// begin: a worker lists them while the screen is frozen, so the list shows what the
    /// frozen picture shows. A menu, a flyout or a tooltip closes as the overlay takes the
    /// foreground, and a list made after that has lost it. Never waits (one send); does
    /// nothing while a session is open. [`ZoneSource::begin_session`] takes the list in.
    pub fn windows_ahead(&mut self) {
        if self.wake.is_some() {
            return;
        }
        // The session starts here for the workers: what the last one left queued is
        // skipped from now on, and this job is the new one's first.
        let session = self.session.fetch_add(1, Ordering::Relaxed) + 1;
        self.forget_windows();
        self.windows_asked = false;
        self.ahead = Some(session);
        let _ = self.children.send(Job {
            stage: Stage::Windows,
            pointer: None,
            session,
            id: 0,
            window: Rect::default(),
            wake: None,
            picture: None,
            ahead: false,
        });
    }

    /// The key press's capture opens no overlay after all (an instant game recording, a
    /// failed freeze): its list ([`ZoneSource::windows_ahead`]) is no later session's, and
    /// the worker skips the job if it has not run yet. Nothing while a session is open.
    pub fn drop_ahead(&mut self) {
        if self.wake.is_some() || self.ahead.take().is_none() {
            return;
        }
        self.session.fetch_add(1, Ordering::Relaxed);
        self.forget_windows();
        self.windows_asked = false;
    }

    fn forget_windows(&mut self) {
        self.windows = None;
        self.cards.clear();
        self.cards_state = State::NotAsked;
    }

    /// True for a shell band window of this session's list ([`ZoneSource::request_cards`]).
    fn is_band(&self, id: u64) -> bool {
        self.cards.iter().any(|&(c, _)| c == id)
    }

    /// True while `p` is in the box of a shell band window of this session's list whose card
    /// is still being looked for ([`ZoneSource::request_cards`]): nothing may light there yet.
    pub fn card_pending_at(&self, p: Point) -> bool {
        self.cards_state != State::Done && self.cards.iter().any(|(_, b)| b.contains(p))
    }

    /// The frozen picture cannot be read back for the cards: the shell band windows keep
    /// what they were listed with (a panel its box, Start's host out of reach).
    pub fn give_up_cards(&mut self) {
        self.cards_state = State::Done;
    }

    /// True once this session's window list holds shell band windows (the Search panel,
    /// Start, a jump list) whose cards were not asked for yet: the overlay then reads its
    /// frozen picture back for [`ZoneSource::request_cards`]. At idle none is shown.
    pub fn needs_cards(&self) -> bool {
        self.cards_state == State::NotAsked && !self.cards.is_empty()
    }

    /// Shares the session's frozen pixels (`grid`, covering `bounds`) with the child-window
    /// worker, which narrows each shell band window of the list to the card it shows
    /// ([`crate::Hug::cards`]). Once a session; called once the picture is read back,
    /// never from a mouse move. [`ZoneSource::windows`] has the narrowed list after a
    /// [`ZoneSource::poll`] that returned true: one spanning its monitor is out of reach
    /// until then, and stays so if no card is found.
    pub fn request_cards(&mut self, bounds: Rect, grid: &Arc<LumaGrid>) {
        if !self.needs_cards() {
            return;
        }
        let job = Job {
            stage: Stage::Cards,
            pointer: None,
            session: self.session.load(Ordering::Relaxed),
            id: 0,
            window: Rect::default(),
            wake: self.wake.clone(),
            picture: Some(PanelJob {
                grid: Arc::clone(grid),
                bounds,
                above: Vec::new(),
                native: Arc::from([]),
                cards: self.cards.clone(),
            }),
            ahead: false,
        };
        self.cards_state = if self.children.send(job).is_ok() {
            State::Waiting
        } else {
            State::Done
        };
    }

    /// Asks once per session for the top-level windows, listed on a worker thread as
    /// [`crate::window_snapshot`] does (Rectangle mode opens without them, so its first
    /// frame never waits for `EnumWindows`). [`ZoneSource::windows`] has them after a
    /// [`ZoneSource::poll`] that returned true.
    pub fn request_windows(&mut self) {
        if self.windows_asked {
            return;
        }
        self.windows_asked = true;
        // The key-press request has no wake yet. The same worker must
        // have sent its list before it reaches this job, even if a popup
        // took a long time to answer. Never wait for a second popup read.
        let session = self.session.load(Ordering::Relaxed);
        let _ = self.children.send(Job {
            stage: if self.ahead == Some(session) {
                Stage::Wake
            } else {
                Stage::Windows
            },
            pointer: None,
            session,
            id: 0,
            window: Rect::default(),
            wake: self.wake.clone(),
            picture: None,
            ahead: false,
        });
    }

    /// The top-level windows of this session, front to back, once listed.
    pub fn windows(&self) -> Option<&[WindowInfo]> {
        self.windows.as_deref()
    }

    /// True when top-level window `id` is the shell's desktop (Progman or WorkerW, under
    /// the icons and the wallpaper): it spans every monitor, so it is never a zone. Looked
    /// up once per window and session (a class name, no message to the shell).
    pub fn is_desktop(&self, id: u64) -> bool {
        *self
            .desktop
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| is_shell_desktop(hwnd_of(id)))
    }

    /// Takes in what the workers finished. True when a tree or the window list changed, or
    /// a window's parts were put off for a newer request, so the overlay hit tests again
    /// (and asks again for the window still under the pointer).
    pub fn poll(&mut self) -> bool {
        let session = self.session.load(Ordering::Relaxed);
        let mut changed = false;
        while let Ok(done) = self.done.try_recv() {
            if done.session != session {
                continue;
            }
            if let Outcome::Windows(list, cards) = done.outcome {
                // A session's first list stands.
                if self.windows.is_none() {
                    self.windows = Some(list);
                    self.cards = cards;
                    changed = true;
                }
                continue;
            }
            if let Outcome::Cards(mut found) = done.outcome {
                self.cards_state = State::Done;
                // Their boxes may light now, as their cards or as they were listed.
                changed = true;
                if let Some(list) = &self.windows {
                    // Only a card that fits the window's look stands (two popups of
                    // ShellHost.exe can share a box: [`crate::windows::card_fits`]).
                    found.retain(|(id, cards)| {
                        let look = list.iter().find(|w| w.id == *id).map(|w| w.bounds);
                        crate::windows::cards_union(cards)
                            .is_some_and(|union| crate::windows::card_fits(union, look))
                    });
                }
                if let Some(list) = &self.windows
                    && !found.is_empty()
                {
                    let narrowed = crate::Hugged(
                        found
                            .iter()
                            .filter_map(|(id, cards)| {
                                Some((*id, crate::windows::cards_union(cards)?))
                            })
                            .collect(),
                    );
                    // A window showing two cards (Start and its phone panel) is the pair,
                    // with each card a zone in it: no worker has more to tell of it.
                    for (id, cards) in found.iter().filter(|(_, cards)| cards.len() > 1) {
                        let Some(&(_, window)) = narrowed.0.iter().find(|(n, _)| n == id) else {
                            continue;
                        };
                        let scale = ZoneScale::new(snip_win::scale_percent_of(window));
                        let panels = cards.iter().map(|&rect| Zone {
                            rect,
                            kind: ZoneKind::Part,
                            depth: 1,
                            raw_depth: 0,
                            control: 0,
                        });
                        let mut entry = Entry::new(window);
                        entry.tree = ZoneTree::at_scale(window, panels, scale);
                        entry.children = State::Done;
                        entry.parts = State::Done;
                        self.cache.insert(*id, entry);
                    }
                    // A new list, made while the old one still holds its memory: the
                    // overlay knows a list by its address and length, and must take the
                    // narrowed windows as a new one.
                    let mut list = list.clone();
                    narrowed.apply(&mut list);
                    self.windows = Some(list);
                    changed = true;
                }
                continue;
            }
            let Some(entry) = self.cache.get_mut(&done.id) else {
                continue;
            };
            if entry.window != done.window {
                continue;
            }
            if matches!(done.stage, Stage::Parts | Stage::Browser) {
                entry.page = match &done.outcome {
                    Outcome::Page(_, page) => Some(*page),
                    Outcome::Later => entry.page,
                    _ => None,
                };
            }
            match (done.stage, done.outcome) {
                (Stage::Children, Outcome::Tree(tree)) => {
                    entry.children = State::Done;
                    // A tree with parts holds the child windows already.
                    if entry.page.is_none()
                        && !entry.inferred_panels
                        && (entry.parts != State::Done || entry.tree.len() == 1)
                    {
                        entry.panel_native = done.panel_native;
                        entry.tree = tree;
                        changed = true;
                    }
                }
                (Stage::Children, _) => entry.children = State::Done,
                (Stage::Windows | Stage::Wake | Stage::Cards, _) => continue,
                (Stage::Parts | Stage::Browser, Outcome::Tree(tree) | Outcome::Page(tree, _)) => {
                    // Keep pixel-inferred panels when a late/retry parts pass is still sparse.
                    if entry.inferred_panels && done.panel_native.is_some() {
                        entry.parts = State::Done;
                        entry.parts_ahead = false;
                        continue;
                    }
                    // A prefetched page already contains the native children.
                    if entry.page.is_some() && entry.children == State::NotAsked {
                        entry.children = State::Done;
                    }
                    // A page's browser controls are already on their way: the worker queues
                    // them right after the page.
                    entry.parts = if entry.page.is_some() {
                        State::Waiting
                    } else {
                        State::Done
                    };
                    entry.parts_ahead = false;
                    entry.inferred_panels = false;
                    entry.panel_native = done.panel_native;
                    entry.tree = tree;
                    changed = true;
                }
                (
                    Stage::Parts | Stage::Browser,
                    Outcome::Nothing | Outcome::Windows(..) | Outcome::Cards(_),
                ) => {
                    entry.parts = State::Done;
                    entry.parts_ahead = false;
                }
                (Stage::Parts | Stage::Browser, Outcome::Later) => {
                    // A queued hover can lose to a newer one after its prefetch
                    // already delivered. The worker won't take those parts again.
                    if done.stage == Stage::Parts
                        && (entry.parts == State::Done || entry.page.is_some())
                    {
                        continue;
                    }
                    entry.parts = State::NotAsked;
                    entry.parts_ahead = false;
                    changed = true;
                }
                (Stage::Panels, outcome) => {
                    entry.panels = State::Done;
                    // A Chromium retry can deliver real controls during the pass.
                    if let Outcome::Tree(tree) = outcome
                        && entry.panel_native.take().is_some()
                    {
                        entry.tree = tree;
                        entry.inferred_panels = true;
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// The best tree of window `id` so far: the window alone at once, then with its child
    /// windows, then with its parts. `None` for a window never requested this session.
    pub fn get(&self, id: u64) -> Option<&ZoneTree> {
        self.cache.get(&id).map(|e| &e.tree)
    }

    /// True while a worker still owes window `id` something.
    pub fn pending(&self, id: u64) -> bool {
        self.cache
            .get(&id)
            .is_some_and(|e| [e.children, e.parts, e.panels].contains(&State::Waiting))
    }
}

impl Entry {
    fn panel_input(&self) -> Option<&Arc<[Zone]>> {
        let native = self.panel_native.as_ref()?;
        (self.children == State::Done
            && self.parts == State::Done
            && self.panels == State::NotAsked
            && self.window.width() >= 200
            && self.window.height() >= 120)
            .then_some(native)
    }

    fn new(window: Rect) -> Entry {
        Entry {
            window,
            tree: ZoneTree::new(window, []),
            children: State::NotAsked,
            parts: State::NotAsked,
            parts_ahead: false,
            page: None,
            panels: State::NotAsked,
            inferred_panels: false,
            panel_native: None,
        }
    }
}

/// The level rules of the monitor holding most of `window`: the tree's levels are worked
/// out once, as the zones arrive, at that monitor's scale.
fn window_scale(window: Rect) -> ZoneScale {
    ZoneScale::new(snip_win::scale_percent_of(window))
}

fn hwnd_of(id: u64) -> HWND {
    HWND(id as usize as *mut core::ffi::c_void)
}

/// Sends what a job came to and wakes the overlay, whatever it is: each outcome changes or
/// releases the window's state, which only [`ZoneSource::poll`] takes in (a job put off
/// for a newer one must be asked again if the pointer is still on its window).
fn finish(done: &Sender<Done>, job: &Job, stage: Stage, outcome: Outcome) -> bool {
    let panel_native = match &outcome {
        Outcome::Tree(tree) if stage != Stage::Panels && sparse(tree) => {
            Some(tree.zones().skip(1).collect())
        }
        _ => None,
    };
    let sent = done
        .send(Done {
            session: job.session,
            id: job.id,
            window: job.window,
            stage,
            outcome,
            panel_native,
        })
        .is_ok();
    if sent && let Some(w) = &job.wake {
        w();
    }
    sent
}

fn children_worker(jobs: &Receiver<Job>, done: &Sender<Done>, session: &AtomicU64) {
    // Kept for the next session's window list ([`crate::Hug::run_on`]).
    let mut hug_client = None;
    while let Ok(job) = jobs.recv() {
        if job.session != session.load(Ordering::Relaxed) {
            continue;
        }
        if job.stage == Stage::Wake {
            if let Some(wake) = job.wake {
                wake();
            }
            continue;
        }
        if job.stage == Stage::Windows {
            // As `crate::window_snapshot` lists them.
            // Its shell band windows wait for the frozen picture (`request_cards`).
            let (mut list, hug) = crate::window_snapshot_quick();
            let mut cards = Vec::new();
            if let Some(mut hug) = hug {
                cards = hug.take_cards();
                hug.run_on(&mut hug_client).apply(&mut list);
            }
            if !finish(done, &job, Stage::Windows, Outcome::Windows(list, cards)) {
                return;
            }
            continue;
        }
        if let Some(picture) = &job.picture {
            let outcome = if job.stage == Stage::Cards {
                Outcome::Cards(crate::windows::find_cards(
                    &picture.cards,
                    &picture.grid,
                    picture.bounds,
                ))
            } else {
                picture.detect(job.window, snip_win::scale_percent_of(job.window))
            };
            if job.session == session.load(Ordering::Relaxed)
                && !finish(done, &job, job.stage, outcome)
            {
                return;
            }
            continue;
        }
        let zones = child_zones_in(hwnd_of(job.id), job.window);
        let tree = ZoneTree::at_scale(job.window, zones, window_scale(job.window));
        if !finish(done, &job, Stage::Children, Outcome::Tree(tree)) {
            return;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowKind {
    Chromium,
    Taskbar,
    Other,
}

/// Decide which windows need non-control Groups in the same class query
/// that identifies Chromium for the sparse retry.
fn window_kind(hwnd: HWND) -> WindowKind {
    let mut class = [0; 64];
    // SAFETY: the name goes into the supplied slice. A closed window yields zero.
    let n = unsafe { GetClassNameW(hwnd, &mut class) };
    let is = |name: &str| n > 0 && class[..n as usize].iter().copied().eq(name.encode_utf16());
    if is("Chrome_WidgetWin_1") {
        WindowKind::Chromium
    } else if is("Shell_TrayWnd") || is("Shell_SecondaryTrayWnd") {
        WindowKind::Taskbar
    } else {
        WindowKind::Other
    }
}

/// The page area a whole-window tree gives, so the page snaps to the same rectangle
/// before and after the browser's controls load. Edge insets its renderer from the pane
/// around it by the same amount on the left, right and bottom; the whole-window walk
/// collapses the renderer's document into that pane, which is flush with the client child
/// window (whose right and bottom can round a pixel inward). Anything else keeps the
/// renderer's own `area`.
fn page_bounds(area: Rect, clip: Rect, children: &[Zone], scale: u32) -> Rect {
    let rules = ZoneScale::new(scale);
    for child in children {
        let client = child.rect;
        if client.top >= area.top || client.left >= area.left {
            continue;
        }
        let inset = area.left.abs_diff(client.left);
        let pane = Rect {
            left: client.left,
            top: area.top,
            right: area.right.saturating_add_unsigned(inset),
            bottom: area.bottom.saturating_add_unsigned(inset),
        };
        if rules.near(&pane, &area)
            && pane.right.abs_diff(client.right) <= 1
            && pane.bottom.abs_diff(client.bottom) <= 1
        {
            return pane.intersect(&clip).unwrap_or(area);
        }
    }
    area
}

/// A delivered page, kept on the worker until the whole browser is read: its native child
/// windows first, then its own zones (the page area and its parts) with the exact
/// rectangles and order of the page's snapshot.
struct BrowserPage {
    bounds: Rect,
    zones: Vec<Zone>,
    native_count: usize,
    scale: u32,
}

impl BrowserPage {
    fn native(&self) -> &[Zone] {
        &self.zones[..self.native_count]
    }

    /// The page's tree plus the browser's `controls` (a whole-window snapshot) outside the
    /// page area. The browser may show different content by this second read, so nothing
    /// of it inside the page counts: no added zone touches the page area, and the chain
    /// under every point of the page stays the one the page's tree gave.
    fn with_controls(&self, window: Rect, mut controls: Vec<Zone>) -> Option<ZoneTree> {
        controls.retain(|z| z.rect.intersect(&self.bounds).is_none());
        if controls.is_empty() {
            return None;
        }
        crate::bands::top(window, &mut controls, self.scale, Some(self.bounds.top));
        // As in a whole-window tree: child windows, then the controls above them.
        let (native, page) = self.zones.split_at(self.native_count);
        let zones = native
            .iter()
            .copied()
            .chain(controls)
            .chain(page.iter().copied());
        Some(ZoneTree::at_scale(
            window,
            zones,
            ZoneScale::new(self.scale),
        ))
    }
}

/// Reads the browser's controls of a delivered page next: after every waiting hover, before
/// the other windows asked for ahead.
fn queue_browser(ahead: &mut VecDeque<Job>, page: &Job) {
    ahead.push_front(Job {
        stage: Stage::Browser,
        pointer: None,
        session: page.session,
        id: page.id,
        window: page.window,
        wake: page.wake.clone(),
        picture: None,
        ahead: true,
    });
}

/// The renderer exposes the document directly. Walking the browser above it
/// would also visit hundreds of controls in the title bar and toolbars.
fn browser_page(
    client: &crate::uia::Client,
    hwnd: HWND,
    job: &Job,
    clip: Rect,
    deadline: Instant,
) -> Option<(ZoneTree, Rect, BrowserPage)> {
    let window = job.window;
    let mut previous = None;
    let mut renderer = None;
    // SAFETY: read-only child queries with a static class name. A closed
    // window ends the search or fails the subsequent snapshot.
    while let Ok(child) = unsafe {
        FindWindowExW(
            Some(hwnd),
            previous,
            w!("Chrome_RenderWidgetHostHWND"),
            None,
        )
    } {
        previous = Some(child);
        // SAFETY: a read-only visibility query on the enumerated handle.
        if unsafe { IsWindowVisible(child) }.as_bool() && renderer.replace(child).is_some() {
            return None;
        }
    }
    let renderer = renderer?;
    let scale = snip_win::scale_percent_of(window);
    let area = window_rect(renderer)?.intersect(&window)?;
    let inset = (64 * scale / 100) as i32;
    if area.width() < window.width() * 7 / 8
        || area.height() < window.height() * 3 / 4
        || area.top - window.top < inset / 2
    {
        return None;
    }
    // A hover outside the page (near the browser's controls) reads the whole window at once.
    let page = Rect {
        left: area.left + inset,
        top: area.top + inset,
        right: area.right - inset,
        bottom: area.bottom - inset,
    };
    if page.is_empty() || !(job.ahead || job.pointer.is_some_and(|p| page.contains(p))) {
        return None;
    }
    let mut zones = child_zones_in(hwnd, window);
    let parts = client.snapshot(
        renderer,
        clip.intersect(&area)?,
        &zones,
        scale,
        View::Groups,
        deadline,
    )?;
    if !parts
        .iter()
        .any(|z| z.control == 50_030 && fills_client(area, z.rect))
        || !parts.iter().any(|z| !fills_client(area, z.rect))
    {
        return None;
    }
    let native_count = zones.len();
    let bounds = page_bounds(area, clip, &zones, scale);
    if bounds != area {
        zones.push(Zone {
            rect: bounds,
            kind: ZoneKind::Part,
            control: 50_033,
            depth: 1,
            raw_depth: 0,
        });
    }
    zones.extend(parts);
    let tree = ZoneTree::at_scale(window, zones.iter().copied(), ZoneScale::new(scale));
    (!sparse(&tree)).then_some((
        tree,
        page,
        BrowserPage {
            bounds,
            zones,
            native_count,
            scale,
        },
    ))
}

/// The parts worker's next job: of the requests queued, only the newest counts (the
/// pointer has moved on from the others, which are put off and asked again when it comes
/// back); with none, the oldest window asked for ahead; with neither, it waits. `None` once
/// the overlay is gone.
fn next_parts_job(
    jobs: &Receiver<Job>,
    done: &Sender<Done>,
    queued: &mut Option<Job>,
    ahead: &mut VecDeque<Job>,
) -> Option<Job> {
    loop {
        let mut hover = queued.take();
        loop {
            match jobs.try_recv() {
                Ok(job) if job.ahead => ahead.push_back(job),
                Ok(job) => {
                    if let Some(old) = hover.replace(job)
                        && !finish(done, &old, old.stage, Outcome::Later)
                    {
                        return None;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return None,
            }
        }
        if let Some(job) = hover.or_else(|| ahead.pop_front()) {
            return Some(job);
        }
        match jobs.recv() {
            Ok(job) if job.ahead => ahead.push_back(job),
            Ok(job) => *queued = Some(job),
            Err(_) => return None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingHover {
    None,
    PromoteSelf,
    Other,
}

/// True when two jobs target the same session, stage, window handle, and frame rect.
fn same_job(a: &Job, b: &Job) -> bool {
    a.session == b.session && a.stage == b.stage && a.id == b.id && a.window == b.window
}

/// Drains pending jobs from `jobs` into `queued` (newest hover, deferring older hovers)
/// and `ahead` (prefetches). Promotes `current` if a hover for the same window arrived;
/// signals `Other` when a hover for a different window or stage is waiting.
fn check_pending_hover(
    jobs: &Receiver<Job>,
    done: &Sender<Done>,
    queued: &mut Option<Job>,
    ahead: &mut VecDeque<Job>,
    current: &Job,
) -> Result<PendingHover, ()> {
    loop {
        match jobs.try_recv() {
            Ok(next) if next.ahead => ahead.push_back(next),
            Ok(next) => {
                if let Some(old) = queued.replace(next)
                    && !finish(done, &old, old.stage, Outcome::Later)
                {
                    return Err(());
                }
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    let Some(pending) = queued.as_ref() else {
        return Ok(PendingHover::None);
    };
    if same_job(pending, current) {
        *queued = None;
        Ok(PendingHover::PromoteSelf)
    } else {
        Ok(PendingHover::Other)
    }
}

/// At most this many embedded `Chrome_RenderWidgetHostHWND` renderers are snapshotted for
/// one non-Chromium host window, keeping total latency bounded.
const MAX_EMBEDDED_RENDERERS: usize = 4;

enum HostDocument {
    /// Host UIA tree did not reach a `Document` covering the renderer area.
    Missing,
    /// Host UIA tree reached a covering `Document`, but none of its own descendants
    /// include an unoccluded substantial interior control yet (cold WebView2).
    Sparse,
    /// Host UIA tree reached a covering `Document` with unoccluded substantial interior
    /// descendants.
    Warm,
}

/// Checks whether `parts` from a host window's own UI Automation snapshot (in UIA
/// pre-order with nesting `depth`) already include a `Document`
/// (`UIA_DocumentControlTypeId`) covering an embedded Chromium/WebView2 renderer's
/// `area` (for example WPF's `HwndHost` -> `Static` -> `Chrome_WidgetWin_0` ->
/// `Chrome_WidgetWin_1` -> `Chrome_RenderWidgetHostHWND` stops at `Static`, returning
/// [`HostDocument::Missing`]), and if so whether any covering `Document`'s own
/// descendants contain an unoccluded substantial interior control.
fn host_document_state(area: Rect, parts: &[Zone], occluders: &[Rect]) -> HostDocument {
    let mut found = false;
    let mut i = 0;
    while i < parts.len() {
        let z = &parts[i];
        if z.control == 50_030
            && z.rect
                .intersect(&area)
                .is_some_and(|r| fills_client(area, r))
        {
            found = true;
            let doc_depth = z.depth;
            let start = i + 1;
            let mut end = start;
            while end < parts.len() && parts[end].depth > doc_depth {
                end += 1;
            }
            if !renderer_sparse(area, &parts[start..end], occluders) {
                return HostDocument::Warm;
            }
            // Any nested covering Document inside `start..end` was already inspected as
            // part of this Document's subtree, so advance past it.
            i = end;
        } else {
            i += 1;
        }
    }
    if found {
        HostDocument::Sparse
    } else {
        HostDocument::Missing
    }
}

/// True when unoccluded `parts` inside `area` contain no substantial interior control
/// (see [`has_useful_interior`]), matching `sparse`'s page-content rule.
fn renderer_sparse(area: Rect, parts: &[Zone], occluders: &[Rect]) -> bool {
    !has_useful_interior(parts.iter().filter_map(|&z| {
        if !occluders.iter().all(|c| z.rect.intersect(c).is_none()) {
            return None;
        }
        let r = z.rect.intersect(&area)?;
        (!fills_client(area, r)).then_some((z, r))
    }))
}

enum WindowSnapshot {
    Done {
        tree: ZoneTree,
        /// True when at least one eligible embedded renderer could hold interior controls
        /// but returned none (empty, bare Document, failed, or ran out of budget).
        embedded_incomplete: bool,
        /// How many embedded renderers produced useful interior controls (either through
        /// the host UIA tree or via an embedded renderer snapshot).
        useful_renderers: usize,
    },
    Yielded,
    None {
        embedded_incomplete: bool,
    },
}

/// Builds a window's zone tree from its native children, its top-level UI Automation
/// snapshot, and any embedded `Chrome_RenderWidgetHostHWND` renderers (topmost first) whose
/// contents the host window's own UIA tree did not reach, sharing one absolute `deadline`.
#[expect(clippy::too_many_arguments)]
fn snapshot_window_parts<Yield, F>(
    kind: WindowKind,
    window: Rect,
    clip: Rect,
    scale: u32,
    zones: &mut Vec<Zone>,
    renderers: &[(HWND, Rect)],
    start: Instant,
    deadline: Instant,
    mut should_yield: Yield,
    mut snapshot_one: F,
) -> WindowSnapshot
where
    Yield: FnMut() -> bool,
    F: FnMut(Option<HWND>, Rect, &[Zone], View, Instant) -> (Option<Vec<Zone>>, Instant),
{
    let view = match kind {
        WindowKind::Chromium | WindowKind::Taskbar => View::Groups,
        WindowKind::Other => View::Controls,
    };
    let mut now = start;
    let top_parts = if now < deadline {
        let (res, after) = snapshot_one(None, clip, zones, view, deadline);
        now = after;
        res.filter(|_| now <= deadline)
    } else {
        None
    };
    let mut got_snapshot = top_parts.is_some();
    let host_parts = top_parts.unwrap_or_default();
    let mut renderer_parts: Vec<Vec<Zone>> = Vec::new();
    let mut embedded_incomplete = false;
    let mut useful_renderers = 0usize;
    if kind == WindowKind::Other && !renderers.is_empty() {
        let mut above: Vec<Rect> = Vec::new();
        let mut scratch = snip_geometry::OccludeScratch::default();
        let mut uncovered = Vec::new();
        let mut attempted = 0usize;
        for &(renderer, area) in renderers {
            if attempted >= MAX_EMBEDDED_RENDERERS {
                break;
            }
            let Some(area) = area.intersect(&clip) else {
                continue;
            };
            let above_len = above.len();
            let (covered, can_have_controls) = if above_len > 0 {
                if snip_geometry::occlude_rects(area, &above, true, &mut scratch, &mut uncovered) {
                    (
                        uncovered.is_empty(),
                        uncovered
                            .iter()
                            .any(|r| r.width() >= 48 && r.height() >= 48),
                    )
                } else {
                    (false, area.width() >= 64 && area.height() >= 64)
                }
            } else {
                (false, area.width() >= 64 && area.height() >= 64)
            };
            if covered {
                continue;
            }
            above.push(area);
            let occluders = &above[..above_len];
            match host_document_state(area, &host_parts, occluders) {
                HostDocument::Warm => {
                    if can_have_controls {
                        useful_renderers += 1;
                    }
                    continue;
                }
                HostDocument::Sparse => {
                    if can_have_controls {
                        embedded_incomplete = true;
                    }
                    continue;
                }
                HostDocument::Missing => {}
            }
            if should_yield() {
                return WindowSnapshot::Yielded;
            }
            if now >= deadline {
                if can_have_controls {
                    embedded_incomplete = true;
                    break;
                }
                continue;
            }
            attempted += 1;
            let (res, after) = snapshot_one(Some(renderer), area, zones, View::Controls, deadline);
            now = after;
            if now > deadline {
                if can_have_controls {
                    embedded_incomplete = true;
                    break;
                }
                continue;
            }
            match res {
                Some(mut sub) => {
                    let occluders = &above[..above_len];
                    if !occluders.is_empty() {
                        sub.retain(|z| occluders.iter().all(|c| z.rect.intersect(c).is_none()));
                    }
                    if can_have_controls {
                        if renderer_sparse(area, &sub, &[]) {
                            embedded_incomplete = true;
                        } else {
                            useful_renderers += 1;
                        }
                    }
                    renderer_parts.push(sub);
                    got_snapshot = true;
                }
                None => {
                    if can_have_controls {
                        embedded_incomplete = true;
                    }
                }
            }
        }
    }
    if !got_snapshot {
        return WindowSnapshot::None {
            embedded_incomplete,
        };
    }
    zones.extend(host_parts);
    // Append embedded renderers bottommost first (topmost last), matching ZoneTree z-order.
    for sub in renderer_parts.into_iter().rev() {
        zones.extend(sub);
    }
    if kind == WindowKind::Taskbar {
        crate::bands::taskbar(window, zones);
    } else {
        crate::bands::top(window, zones, scale, None);
    }
    WindowSnapshot::Done {
        tree: ZoneTree::at_scale(window, zones.iter().copied(), ZoneScale::new(scale)),
        embedded_incomplete,
        useful_renderers,
    }
}

trait PartsEnv {
    fn has_client(&self) -> bool;
    fn is_own(&mut self, hwnd: HWND) -> bool;
    fn clip(&mut self, window: Rect) -> Rect;
    fn window_kind(&mut self, hwnd: HWND) -> WindowKind;
    fn scale(&mut self, window: Rect) -> u32;
    fn children_and_renderers(
        &mut self,
        hwnd: HWND,
        window: Rect,
        kind: WindowKind,
    ) -> (Vec<Zone>, Vec<(HWND, Rect)>);
    fn now(&mut self) -> Instant;
    fn retry_gap(&mut self) -> Duration {
        Duration::from_millis(90)
    }
    fn snapshot_one(
        &mut self,
        hwnd: HWND,
        area: Rect,
        children: &[Zone],
        scale: u32,
        view: View,
        deadline: Instant,
    ) -> Option<Vec<Zone>>;
    fn browser_page(
        &mut self,
        hwnd: HWND,
        job: &Job,
        clip: Rect,
        deadline: Instant,
    ) -> Option<(ZoneTree, Rect, BrowserPage)>;
}

struct LivePartsEnv<'a> {
    client: Option<&'a crate::uia::Client>,
}

impl PartsEnv for LivePartsEnv<'_> {
    fn has_client(&self) -> bool {
        self.client.is_some()
    }

    fn is_own(&mut self, hwnd: HWND) -> bool {
        is_own_window(hwnd)
    }

    fn clip(&mut self, window: Rect) -> Rect {
        virtual_screen_bounds()
            .and_then(|vs| window.intersect(&vs))
            .unwrap_or(window)
    }

    fn window_kind(&mut self, hwnd: HWND) -> WindowKind {
        window_kind(hwnd)
    }

    fn scale(&mut self, window: Rect) -> u32 {
        snip_win::scale_percent_of(window)
    }

    fn children_and_renderers(
        &mut self,
        hwnd: HWND,
        window: Rect,
        kind: WindowKind,
    ) -> (Vec<Zone>, Vec<(HWND, Rect)>) {
        if kind == WindowKind::Other {
            child_zones_and_renderers(hwnd, window)
        } else {
            (child_zones_in(hwnd, window), Vec::new())
        }
    }

    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn snapshot_one(
        &mut self,
        hwnd: HWND,
        area: Rect,
        children: &[Zone],
        scale: u32,
        view: View,
        deadline: Instant,
    ) -> Option<Vec<Zone>> {
        self.client?
            .snapshot(hwnd, area, children, scale, view, deadline)
    }

    fn browser_page(
        &mut self,
        hwnd: HWND,
        job: &Job,
        clip: Rect,
        deadline: Instant,
    ) -> Option<(ZoneTree, Rect, BrowserPage)> {
        browser_page(self.client?, hwnd, job, clip, deadline)
    }
}

fn parts_worker(
    client: Option<&crate::uia::Client>,
    jobs: &Receiver<Job>,
    done: &Sender<Done>,
    session: &AtomicU64,
) {
    let mut env = LivePartsEnv { client };
    parts_worker_with(&mut env, jobs, done, session);
}

fn parts_worker_with<E: PartsEnv>(
    env: &mut E,
    jobs: &Receiver<Job>,
    done: &Sender<Done>,
    session: &AtomicU64,
) {
    let mut queued = None;
    let mut ahead = VecDeque::new();
    // The windows (id and frame) snapshot in `taken.0`'s session, whose outcome went out
    // already: a request for one asked for ahead meanwhile, or the reverse, is done with.
    let mut taken: (u64, HashSet<(u64, Rect)>) = (0, HashSet::new());
    // The pages delivered this session whose browser controls are still to be read.
    let mut pages: HashMap<(u64, Rect), BrowserPage> = HashMap::new();
    while let Some(mut job) = next_parts_job(jobs, done, &mut queued, &mut ahead) {
        let now = session.load(Ordering::Relaxed);
        if job.session != now {
            continue;
        }
        if taken.0 != now {
            taken = (now, HashSet::new());
            pages.clear();
        }
        if job.stage != Stage::Browser && !taken.1.insert((job.id, job.window)) {
            continue;
        }
        let hwnd = hwnd_of(job.id);
        let clip = env.clip(job.window);
        if job.stage == Stage::Browser {
            let key = (job.id, job.window);
            let tree = pages.get(&key).and_then(|page| {
                if !env.has_client() || env.is_own(hwnd) {
                    return None;
                }
                let deadline = env.now() + crate::uia::DEADLINE;
                let parts = env.snapshot_one(
                    hwnd,
                    clip,
                    page.native(),
                    page.scale,
                    View::Browser(page.bounds),
                    deadline,
                )?;
                page.with_controls(job.window, parts)
            });
            if job.session != session.load(Ordering::Relaxed) {
                continue;
            }
            // A failed read in the background is tried again when the pointer nears the
            // controls; a failed one then leaves the page as it is.
            let outcome = match tree {
                Some(tree) => Outcome::Tree(tree),
                None if job.ahead && pages.contains_key(&key) => Outcome::Later,
                None => Outcome::Nothing,
            };
            if !matches!(outcome, Outcome::Later) {
                pages.remove(&key);
            }
            if !finish(done, &job, Stage::Browser, outcome) {
                return;
            }
            continue;
        }
        let kind = env.window_kind(hwnd);
        let is_chromium = kind == WindowKind::Chromium;
        if is_chromium && env.has_client() && !env.is_own(hwnd) {
            let start = env.now();
            let deadline = start + crate::uia::DEADLINE;
            let page = env.browser_page(hwnd, &job, clip, deadline);
            if job.session != session.load(Ordering::Relaxed) {
                continue;
            }
            if let Some((tree, page, inputs)) = page {
                if !finish(done, &job, Stage::Parts, Outcome::Page(tree, page)) {
                    return;
                }
                pages.insert((job.id, job.window), inputs);
                queue_browser(&mut ahead, &job);
                continue;
            }
            if env.now().saturating_duration_since(start) >= crate::uia::DEADLINE {
                if !finish(done, &job, Stage::Parts, Outcome::Nothing) {
                    return;
                }
                continue;
            }
        }
        let run_snapshot = |env: &mut E,
                            job: &mut Job,
                            queued: &mut Option<Job>,
                            ahead: &mut VecDeque<Job>|
         -> Option<WindowSnapshot> {
            if !env.has_client() || env.is_own(hwnd) {
                return Some(WindowSnapshot::None {
                    embedded_incomplete: false,
                });
            }
            let start = env.now();
            let deadline = start + crate::uia::DEADLINE;
            let scale = env.scale(job.window);
            let (mut zones, renderers) = env.children_and_renderers(hwnd, job.window, kind);
            let mut disconnected = false;
            let mut promoted = false;
            let snap = snapshot_window_parts(
                kind,
                job.window,
                clip,
                scale,
                &mut zones,
                &renderers,
                start,
                deadline,
                || {
                    if job.session != session.load(Ordering::Relaxed) {
                        return true;
                    }
                    match check_pending_hover(jobs, done, queued, ahead, job) {
                        Ok(PendingHover::None) => false,
                        Ok(PendingHover::PromoteSelf) => {
                            promoted = true;
                            false
                        }
                        Ok(PendingHover::Other) => true,
                        Err(()) => {
                            disconnected = true;
                            true
                        }
                    }
                },
                |target, area, children, view, deadline| {
                    let res = env.snapshot_one(
                        target.unwrap_or(hwnd),
                        area,
                        children,
                        scale,
                        view,
                        deadline,
                    );
                    (res, env.now())
                },
            );
            if disconnected {
                return None;
            }
            if promoted {
                job.ahead = false;
            }
            Some(snap)
        };
        let Some(first) = run_snapshot(env, &mut job, &mut queued, &mut ahead) else {
            return;
        };
        if job.session != session.load(Ordering::Relaxed) {
            continue;
        }
        let (tree, embedded_incomplete, useful_renderers) = match first {
            WindowSnapshot::Done {
                tree,
                embedded_incomplete,
                useful_renderers,
            } => (Some(tree), embedded_incomplete, useful_renderers),
            WindowSnapshot::Yielded => {
                taken.1.remove(&(job.id, job.window));
                if !finish(done, &job, Stage::Parts, Outcome::Later) {
                    return;
                }
                continue;
            }
            WindowSnapshot::None {
                embedded_incomplete,
            } => (None, embedded_incomplete, 0),
        };
        let retry = (is_chromium && tree.as_ref().is_some_and(sparse)) || embedded_incomplete;
        let first_sparse = retry && !job.ahead && !is_chromium && tree.as_ref().is_none_or(sparse);
        let first_had_real_parts = tree.as_ref().is_some_and(has_real_parts);
        // A Chromium window or embedded renderer asked for ahead that is still bringing up
        // its accessibility is asked again when the pointer gets there, with the retry below.
        let outcome = if retry && job.ahead {
            taken.1.remove(&(job.id, job.window));
            Outcome::Later
        } else {
            match tree {
                Some(tree) => Outcome::Tree(tree),
                None => Outcome::Nothing,
            }
        };
        if !finish(done, &job, Stage::Parts, outcome) {
            return;
        }
        if !retry || job.ahead {
            continue;
        }
        // Publish the first result immediately. Allow one follow-up only in
        // an idle gap, with the next window always taking priority (windows asked for
        // ahead wait, and duplicate hovers for this same window coalesce).
        let gap = Instant::now() + env.retry_gap();
        let idle = loop {
            match jobs.recv_timeout(gap.saturating_duration_since(Instant::now())) {
                Ok(next) if next.ahead => ahead.push_back(next),
                Ok(next) if same_job(&next, &job) => {}
                Ok(next) => {
                    queued = Some(next);
                    break false;
                }
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => break true,
            }
        };
        if idle && job.session == session.load(Ordering::Relaxed) {
            let Some(second) = run_snapshot(env, &mut job, &mut queued, &mut ahead) else {
                return;
            };
            if let WindowSnapshot::Done {
                tree,
                embedded_incomplete: retry_incomplete,
                useful_renderers: retry_useful,
            } = second
            {
                let improved = if is_chromium {
                    !sparse(&tree)
                } else {
                    retry_useful > useful_renderers
                        || (embedded_incomplete
                            && !retry_incomplete
                            && (!sparse(&tree) || retry_useful > 0))
                        || (first_sparse && !sparse(&tree))
                        || (!first_had_real_parts && has_real_parts(&tree))
                };
                if improved
                    && job.session == session.load(Ordering::Relaxed)
                    && !finish(done, &job, Stage::Parts, Outcome::Tree(tree))
                {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    use snip_geometry::Point;
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, LWA_ALPHA, MSG,
        MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
        SetLayeredWindowAttributes, TranslateMessage, WINDOW_STYLE, WS_CHILD, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    use super::*;

    #[test]
    fn self_hidden_launcher_keeps_visible_styled_children_and_renderer_while_skipping_hidden_ones()
    {
        // A self-hiding launcher (Raycast) clears WS_VISIBLE on its top-level HWND while
        // leaving WS_VISIBLE set on its WebView2 chain. IsWindowVisible reports false for
        // every descendant, yet the session worker must still find the active renderer and
        // still drop genuinely hidden subtrees (such as a hidden tab or container).
        let h = |id: usize| HWND(id as *mut core::ffi::c_void);
        let (top, static_host, w0, w1, renderer, hidden_box, under_hidden) =
            (h(1), h(2), h(3), h(4), h(5), h(6), h(7));
        let window = rect(1358, 391, 2483, 1104);
        let renderer_raw = rect(1358, 391, 2483, 1105);
        let vis = WS_VISIBLE.0;

        let run = |allow_hidden_top| {
            let mut state = ChildState {
                top,
                window,
                top_visible: false,
                allow_hidden_top,
                clips: IdMap::default(),
                zones: Vec::new(),
                collect_renderers: true,
                renderers: Vec::new(),
            };
            for (child, parent, style, r, is_rend) in [
                (static_host, top, vis, window, false),
                (w0, static_host, vis, window, false),
                (w1, w0, vis, window, false),
                (renderer, w1, vis, renderer_raw, true),
                (hidden_box, top, 0, rect(1400, 420, 1800, 600), false),
                (
                    under_hidden,
                    hidden_box,
                    vis,
                    rect(1410, 430, 1790, 590),
                    true,
                ),
            ] {
                state.visit(child, || parent, || false, || style, || Some(r), || is_rend);
            }
            (state.zones, state.renderers)
        };

        let (zones, renderers) = run(true);
        assert_eq!(zones.len(), 4);
        assert_eq!(renderers, [(renderer, window)]);

        let (zones, renderers) = run(false);
        assert!(zones.is_empty());
        assert!(renderers.is_empty());
    }

    #[test]
    fn embedded_webview_host_snapshots_renderer_when_host_uia_stops_at_wrapper() {
        // Raycast at 150 %: WPF HwndHost -> Static stops top-level UIA before the nested
        // WebView2 Chrome_RenderWidgetHostHWND; its list items are 57 px (38 DIP) ControlView
        // Groups and its action bar is 64 px (43 DIP).
        let window = rect(1358, 391, 2483, 1104);
        let renderer = HWND(0x3BC0AEEusize as *mut core::ffi::c_void);
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let host_only = vec![part(50_033, window, 1), part(50_020, window, 2)];
        let nav = rect(1358, 392, 2483, 491);
        let search = rect(1433, 417, 2441, 466);
        let list = rect(1358, 491, 2483, 1042);
        let item1 = rect(1370, 539, 2471, 596);
        let item2 = rect(1370, 596, 2471, 653);
        let action_bar = rect(1358, 1041, 2483, 1104);
        let action_btn = rect(2089, 1053, 2287, 1093);
        let webview_parts = vec![
            part(50_030, rect(1358, 392, 2483, 1104), 1),
            part(50_026, nav, 2),
            part(50_004, search, 3),
            part(50_026, list, 2),
            part(50_026, item1, 3),
            part(50_026, item2, 3),
            part(50_026, action_bar, 2),
            part(50_000, action_btn, 3),
        ];

        // 1. Host UIA stopped at Static: embedded renderer must be snapshotted with Controls
        // view so 57 px list rows and 64 px action bar survive and light up as defaults.
        let t0 = Instant::now();
        let deadline = t0 + crate::uia::DEADLINE;
        let mut renderer_views = Vec::new();
        let mut zones = vec![Zone {
            rect: window,
            kind: ZoneKind::Child,
            depth: 1,
            raw_depth: 0,
            control: 0,
        }];
        let WindowSnapshot::Done {
            tree,
            embedded_incomplete,
            useful_renderers,
        } = snapshot_window_parts(
            WindowKind::Other,
            window,
            window,
            150,
            &mut zones,
            &[(renderer, window)],
            t0,
            deadline,
            || false,
            |target, _, _, view, _| {
                let res = if target == Some(renderer) {
                    renderer_views.push(matches!(view, View::Controls));
                    Some(webview_parts.clone())
                } else {
                    Some(host_only.clone())
                };
                (res, t0)
            },
        )
        else {
            panic!("tree from embedded renderer");
        };
        assert!(!embedded_incomplete);
        assert_eq!(useful_renderers, 1);
        assert_eq!(renderer_views, [true]);
        assert!(!sparse(&tree), "real UIA parts must bypass pixel panels");
        let scale = ZoneScale::new(150);
        for (p, want) in [
            (Point { x: 1600, y: 440 }, search),
            (Point { x: 1600, y: 565 }, item1),
            (Point { x: 1600, y: 620 }, item2),
            (Point { x: 1700, y: 1070 }, action_bar),
            (Point { x: 2150, y: 1070 }, action_btn),
        ] {
            let mut chain = tree.chain(p);
            let pick = snip_geometry::ZoneLevel::default().build(&mut chain, scale);
            assert_eq!(pick.map(|z| z.rect), Some(want), "at {p:?}");
        }

        // 2. Host UIA already bridged into the Document: skip redundant renderer snapshot.
        let mut renderer_calls = 0usize;
        let mut zones = Vec::new();
        assert!(matches!(
            snapshot_window_parts(
                WindowKind::Other,
                window,
                window,
                150,
                &mut zones,
                &[(renderer, window)],
                t0,
                deadline,
                || false,
                |target, _, _, _, _| {
                    if target.is_some() {
                        renderer_calls += 1;
                    }
                    (Some(webview_parts.clone()), t0)
                },
            ),
            WindowSnapshot::Done { .. }
        ));
        assert_eq!(renderer_calls, 0);

        // 3. Host top-level UIA fails fast while embedded renderer still answers: succeed.
        let mut zones = Vec::new();
        let WindowSnapshot::Done { tree: fallback, .. } = snapshot_window_parts(
            WindowKind::Other,
            window,
            window,
            150,
            &mut zones,
            &[(renderer, window)],
            t0,
            deadline,
            || false,
            |target, _, _, _, _| {
                (
                    (target == Some(renderer)).then(|| webview_parts.clone()),
                    t0,
                )
            },
        ) else {
            panic!("embedded renderer rescues failed host snapshot");
        };
        assert!(!sparse(&fallback));
    }

    #[test]
    fn embedded_renderer_cap_counts_only_eligible_attempts() {
        let h = |id: usize| HWND(id as *mut core::ffi::c_void);
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let t0 = Instant::now();
        let deadline = t0 + crate::uia::DEADLINE;
        let window = rect(0, 0, 1200, 800);
        let clip = rect(0, 0, 1000, 800);
        let host_doc1 = rect(0, 0, 300, 400);
        let host_doc2 = rect(0, 400, 300, 800);
        let fifth_area = rect(400, 100, 900, 700);
        let fifth_btn = rect(450, 150, 650, 220);

        let host_parts = vec![part(50_030, host_doc1, 1), part(50_030, host_doc2, 1)];
        // Four ineligible candidates (two off-screen, two already covered by host Documents)
        // followed by a fifth eligible renderer: the fifth must still be snapshotted.
        let renderers = [
            (h(1), rect(1050, 0, 1200, 400)),
            (h(2), rect(1050, 400, 1200, 800)),
            (h(3), host_doc1),
            (h(4), host_doc2),
            (h(5), fifth_area),
        ];
        let mut attempted = Vec::new();
        let mut zones = Vec::new();
        let WindowSnapshot::Done { tree, .. } = snapshot_window_parts(
            WindowKind::Other,
            window,
            clip,
            100,
            &mut zones,
            &renderers,
            t0,
            deadline,
            || false,
            |target, _, _, _, _| {
                let res = if let Some(t) = target {
                    attempted.push(t);
                    Some(vec![
                        part(50_030, fifth_area, 1),
                        part(50_000, fifth_btn, 2),
                    ])
                } else {
                    Some(host_parts.clone())
                };
                (res, t0)
            },
        ) else {
            panic!("window snapshot");
        };
        assert_eq!(attempted, [h(5)]);
        assert_eq!(
            tree.chain(Point { x: 500, y: 180 }).last().map(|z| z.rect),
            Some(fifth_btn)
        );

        // Five eligible renderers still stop at MAX_EMBEDDED_RENDERERS attempts.
        let eligible = [
            (h(11), rect(0, 0, 180, 300)),
            (h(12), rect(200, 0, 380, 300)),
            (h(13), rect(400, 0, 580, 300)),
            (h(14), rect(600, 0, 780, 300)),
            (h(15), rect(800, 0, 980, 300)),
        ];
        let mut attempted = Vec::new();
        let mut zones = Vec::new();
        assert!(matches!(
            snapshot_window_parts(
                WindowKind::Other,
                window,
                clip,
                100,
                &mut zones,
                &eligible,
                t0,
                deadline,
                || false,
                |target, area, _, _, _| {
                    let res = if let Some(t) = target {
                        attempted.push(t);
                        Some(vec![part(50_030, area, 1)])
                    } else {
                        Some(Vec::new())
                    };
                    (res, t0)
                },
            ),
            WindowSnapshot::Done { .. }
        ));
        assert_eq!(attempted.len(), MAX_EMBEDDED_RENDERERS);
    }

    #[test]
    fn foreground_embedded_renderer_beats_overlapping_background_renderer() {
        let h = |id: usize| HWND(id as *mut core::ffi::c_void);
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let t0 = Instant::now();
        let deadline = t0 + crate::uia::DEADLINE;
        let window = rect(0, 0, 1000, 800);
        let top_host = h(1);
        let top_area = rect(400, 0, 1000, 800);
        let bot_area = window;
        let top_rend = h(2);
        let bot_rend = h(3);

        // 1. Partial overlap: EnumChildWindows visits topmost (foreground) first.
        let mut state = ChildState {
            top: top_host,
            window,
            top_visible: true,
            allow_hidden_top: true,
            clips: IdMap::default(),
            zones: Vec::new(),
            collect_renderers: true,
            renderers: Vec::new(),
        };
        for (child, r) in [(top_rend, top_area), (bot_rend, bot_area)] {
            state.visit(
                child,
                || top_host,
                || true,
                || WS_VISIBLE.0,
                || Some(r),
                || true,
            );
        }
        let (mut zones, renderers) = state.finish();

        let top_btn = rect(500, 100, 700, 180);
        let bot_visible_btn = rect(50, 100, 250, 180);
        let bot_obscured_btn = rect(750, 350, 900, 450);
        let bot_straddling_card = rect(300, 500, 600, 620);

        let mut attempted = Vec::new();
        let WindowSnapshot::Done { tree, .. } = snapshot_window_parts(
            WindowKind::Other,
            window,
            window,
            100,
            &mut zones,
            &renderers,
            t0,
            deadline,
            || false,
            |target, _, _, _, _| {
                let res = match target {
                    None => Some(vec![part(50_033, window, 1)]),
                    Some(t) if t == top_rend => {
                        attempted.push(t);
                        Some(vec![part(50_030, top_area, 1), part(50_000, top_btn, 2)])
                    }
                    Some(t) if t == bot_rend => {
                        attempted.push(t);
                        Some(vec![
                            part(50_030, bot_area, 1),
                            part(50_000, bot_visible_btn, 2),
                            part(50_000, bot_obscured_btn, 2),
                            part(50_026, bot_straddling_card, 2),
                        ])
                    }
                    _ => None,
                };
                (res, t0)
            },
        ) else {
            panic!("window snapshot");
        };

        assert_eq!(attempted, [top_rend, bot_rend]);
        assert_eq!(
            tree.chain(Point { x: 550, y: 140 }).last().map(|z| z.rect),
            Some(top_btn)
        );
        assert_eq!(
            tree.chain(Point { x: 800, y: 400 }).last().map(|z| z.rect),
            Some(top_area),
            "obscured background control must not leak through empty space of foreground renderer"
        );
        assert_eq!(
            tree.chain(Point { x: 150, y: 140 }).last().map(|z| z.rect),
            Some(bot_visible_btn)
        );
        let rects: Vec<Rect> = tree.zones().map(|z| z.rect).collect();
        assert!(!rects.contains(&bot_obscured_btn));
        assert!(!rects.contains(&bot_straddling_card));

        // 2. Full overlap: foreground renderer completely covers background renderer.
        let top_full = h(4);
        let bot_full = h(5);
        let mut state = ChildState {
            top: top_host,
            window,
            top_visible: true,
            allow_hidden_top: true,
            clips: IdMap::default(),
            zones: Vec::new(),
            collect_renderers: true,
            renderers: Vec::new(),
        };
        for child in [top_full, bot_full] {
            state.visit(
                child,
                || top_host,
                || true,
                || WS_VISIBLE.0,
                || Some(window),
                || true,
            );
        }
        let (mut zones, renderers) = state.finish();
        let top_only_btn = rect(100, 100, 300, 180);
        let bot_hidden_btn = rect(500, 300, 700, 380);
        let mut attempted = Vec::new();
        let WindowSnapshot::Done { tree, .. } = snapshot_window_parts(
            WindowKind::Other,
            window,
            window,
            100,
            &mut zones,
            &renderers,
            t0,
            deadline,
            || false,
            |target, _, _, _, _| {
                let res = match target {
                    None => Some(Vec::new()),
                    Some(t) if t == top_full => {
                        attempted.push(t);
                        Some(vec![part(50_030, window, 1), part(50_000, top_only_btn, 2)])
                    }
                    Some(t) if t == bot_full => {
                        attempted.push(t);
                        Some(vec![
                            part(50_030, window, 1),
                            part(50_000, bot_hidden_btn, 2),
                        ])
                    }
                    _ => None,
                };
                (res, t0)
            },
        ) else {
            panic!("window snapshot");
        };
        assert_eq!(attempted, [top_full]);
        assert_eq!(
            tree.chain(Point { x: 200, y: 140 }).last().map(|z| z.rect),
            Some(top_only_btn)
        );
        assert!(!tree.zones().any(|z| z.rect == bot_hidden_btn));
    }

    struct FakePartsEnv<F> {
        now: Instant,
        retry_gap: Duration,
        retry_gaps: usize,
        renderers: HashMap<u64, Vec<(HWND, Rect)>>,
        on_snapshot: F,
    }

    impl<F> PartsEnv for FakePartsEnv<F>
    where
        F: FnMut(&mut Instant, HWND, Rect, Instant) -> Option<Vec<Zone>>,
    {
        fn has_client(&self) -> bool {
            true
        }

        fn is_own(&mut self, _hwnd: HWND) -> bool {
            false
        }

        fn clip(&mut self, window: Rect) -> Rect {
            window
        }

        fn window_kind(&mut self, _hwnd: HWND) -> WindowKind {
            WindowKind::Other
        }

        fn scale(&mut self, _window: Rect) -> u32 {
            100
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
        ) -> Option<Vec<Zone>> {
            (self.on_snapshot)(&mut self.now, hwnd, area, deadline)
        }

        fn browser_page(
            &mut self,
            _hwnd: HWND,
            _job: &Job,
            _clip: Rect,
            _deadline: Instant,
        ) -> Option<(ZoneTree, Rect, BrowserPage)> {
            None
        }
    }

    fn test_parts_job(id: u64, window: Rect, ahead: bool) -> Job {
        Job {
            stage: Stage::Parts,
            pointer: None,
            session: 0,
            id,
            window,
            wake: None,
            picture: None,
            ahead,
        }
    }

    #[test]
    fn shared_deadline_bounds_host_and_embedded_renderers_and_keeps_host_snapshot() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 1000, 800);
        let host_id = 10u64;
        let r1_id = 11u64;
        let r2_id = 12u64;
        let r1_area = rect(250, 0, 620, 800);
        let r2_area = rect(630, 0, 1000, 800);
        let host_btn = rect(20, 150, 220, 220);
        let late_r1_btn = rect(300, 150, 500, 220);

        let (tx, rx) = channel();
        let (done_tx, done_rx) = channel();
        let session = AtomicU64::new(0);
        tx.send(test_parts_job(host_id, window, false)).unwrap();

        let t0 = Instant::now();
        let (done, budgets, r2_called) = std::thread::scope(|scope| {
            let session_ref = &session;
            let worker = scope.spawn(move || {
                let mut budgets = Vec::new();
                let mut r2_called = false;
                let mut env = FakePartsEnv {
                    now: t0,
                    retry_gap: Duration::from_secs(10),
                    retry_gaps: 0,
                    renderers: HashMap::from([(
                        host_id,
                        vec![(hwnd_of(r1_id), r1_area), (hwnd_of(r2_id), r2_area)],
                    )]),
                    on_snapshot: |clock: &mut Instant,
                                  hwnd: HWND,
                                  _area: Rect,
                                  deadline: Instant| {
                        let id = hwnd.0 as usize as u64;
                        let remaining = deadline.saturating_duration_since(*clock);
                        budgets.push((id, remaining));
                        if id == host_id {
                            // Host takes 140 ms (within 150 ms DEADLINE) and succeeds.
                            *clock += Duration::from_millis(140);
                            Some(vec![part(50_000, host_btn, 1)])
                        } else if id == r1_id {
                            // Renderer takes 20 ms (160 ms total > 150 ms DEADLINE), returning late.
                            *clock += Duration::from_millis(20);
                            Some(vec![part(50_030, r1_area, 1), part(50_000, late_r1_btn, 2)])
                        } else {
                            r2_called = true;
                            Some(vec![part(50_030, r2_area, 1)])
                        }
                    },
                };
                parts_worker_with(&mut env, &rx, &done_tx, session_ref);
                (budgets, r2_called)
            });
            let first = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            drop(tx);
            let (budgets, r2_called) = worker.join().unwrap();
            (first, budgets, r2_called)
        });

        // Host snapshot gets full DEADLINE; renderer 1 gets only the remaining 10 ms.
        assert_eq!(
            budgets,
            [
                (host_id, crate::uia::DEADLINE),
                (r1_id, Duration::from_millis(10)),
            ]
        );
        assert!(
            !r2_called,
            "second renderer must not run once deadline passed"
        );
        // Successful host snapshot is kept, while the late renderer result is rejected.
        let Outcome::Tree(tree) = done.outcome else {
            panic!("expected host tree to be kept");
        };
        assert_eq!(
            tree.chain(Point { x: 100, y: 180 }).last().map(|z| z.rect),
            Some(host_btn)
        );
        assert!(
            !tree.zones().any(|z| z.rect == late_r1_btn),
            "late renderer result past the shared deadline must be rejected"
        );
    }

    #[test]
    fn waiting_hover_preempts_prefetch_embedded_renderer_work() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 1000, 800);
        let webview_id = 20u64;
        let renderer_id = 21u64;
        let explorer_id = 30u64;
        let explorer_btn = rect(40, 150, 240, 220);
        let webview_btn = rect(300, 150, 500, 220);

        let (tx, rx) = channel();
        let (done_tx, done_rx) = channel();
        let session = AtomicU64::new(0);
        // Start with a background prefetch of a WebView2 host.
        tx.send(test_parts_job(webview_id, window, true)).unwrap();

        let mut tx_from_host = Some(tx.clone());
        let outcomes = std::thread::scope(|scope| {
            let session_ref = &session;
            let worker = scope.spawn(move || {
                let mut call_order = Vec::new();
                let mut env = FakePartsEnv {
                    now: Instant::now(),
                    retry_gap: Duration::ZERO,
                    retry_gaps: 0,
                    renderers: HashMap::from([(webview_id, vec![(hwnd_of(renderer_id), window)])]),
                    on_snapshot: |clock: &mut Instant,
                                  hwnd: HWND,
                                  _area: Rect,
                                  _deadline: Instant| {
                        let id = hwnd.0 as usize as u64;
                        *clock += Duration::from_millis(5);
                        call_order.push(id);
                        if id == webview_id {
                            // While the prefetch's host snapshot runs, the user hovers Explorer.
                            if let Some(sender) = tx_from_host.take() {
                                sender
                                    .send(test_parts_job(explorer_id, window, false))
                                    .unwrap();
                            }
                            Some(vec![part(50_033, window, 1)])
                        } else if id == explorer_id {
                            Some(vec![part(50_000, explorer_btn, 1)])
                        } else if id == renderer_id {
                            Some(vec![part(50_030, window, 1), part(50_000, webview_btn, 2)])
                        } else {
                            None
                        }
                    },
                };
                parts_worker_with(&mut env, &rx, &done_tx, session_ref);
                call_order
            });
            let first = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let second = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            // Now the user hovers the WebView2 window later; it must run and read the renderer.
            tx.send(test_parts_job(webview_id, window, false)).unwrap();
            let third = done_rx.recv_timeout(Duration::from_secs(1)).ok();
            drop(tx);
            let calls = worker.join().unwrap();
            (first, second, third, calls)
        });

        // Explorer's hover must run BEFORE the prefetch's embedded renderer.
        assert_eq!(
            outcomes.3,
            [webview_id, explorer_id, webview_id, renderer_id]
        );
        assert_eq!(outcomes.0.id, webview_id);
        assert!(matches!(outcomes.0.outcome, Outcome::Later));
        assert_eq!(outcomes.1.id, explorer_id);
        assert!(matches!(outcomes.1.outcome, Outcome::Tree(_)));
        let third = outcomes
            .2
            .expect("hovered WebView2 must run after deferral");
        assert_eq!(third.id, webview_id);
        let Outcome::Tree(tree) = third.outcome else {
            panic!("expected hovered WebView2 tree");
        };
        assert_eq!(
            tree.chain(Point { x: 400, y: 180 }).last().map(|z| z.rect),
            Some(webview_btn)
        );
    }

    #[test]
    fn cold_embedded_renderer_retries_even_when_native_sidebar_makes_tree_non_sparse() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 1200, 800);
        let sidebar_btn1 = rect(20, 140, 220, 210);
        let sidebar_btn2 = rect(20, 230, 220, 300);
        let host_parts = vec![part(50_000, sidebar_btn1, 1), part(50_000, sidebar_btn2, 1)];
        let inset_area = rect(260, 60, 1200, 800);
        let webview_card = rect(320, 140, 900, 340);

        let app_id = 40u64;
        let rend_id = 41u64;
        let app2_id = 50u64;
        let rend2_id = 51u64;
        let other_id = 60u64;
        let other_btn = rect(40, 150, 240, 220);

        // Sanity check: the native sidebar alone makes the combined tree non-sparse.
        let combined = ZoneTree::new(
            window,
            host_parts
                .iter()
                .copied()
                .chain([part(50_030, inset_area, 1)]),
        );
        assert!(
            !sparse(&combined),
            "native sidebar makes whole-window sparse() return false"
        );

        let (tx, rx) = channel();
        let (done_tx, done_rx) = channel();
        let session = AtomicU64::new(0);

        // 1. Prefetch while the inset renderer is cold: must defer (Outcome::Later), not
        // finalize the host-only tree.
        tx.send(test_parts_job(app_id, window, true)).unwrap();

        let mut tx_interrupt = Some(tx.clone());
        let (
            prefetch_out,
            hover_initial,
            hover_retry,
            app2_out,
            other_out,
            rend_calls,
            rend2_calls,
        ) = std::thread::scope(|scope| {
            let session_ref = &session;
            let worker = scope.spawn(move || {
                let mut rend_calls = 0usize;
                let mut rend2_calls = 0usize;
                let mut env = FakePartsEnv {
                    now: Instant::now(),
                    retry_gap: Duration::ZERO,
                    retry_gaps: 0,
                    renderers: HashMap::from([
                        (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                        (app2_id, vec![(hwnd_of(rend2_id), inset_area)]),
                    ]),
                    on_snapshot: |clock: &mut Instant,
                                  hwnd: HWND,
                                  _area: Rect,
                                  _deadline: Instant| {
                        *clock += Duration::from_millis(5);
                        let id = hwnd.0 as usize as u64;
                        if id == app_id || id == app2_id {
                            Some(host_parts.clone())
                        } else if id == rend_id {
                            rend_calls += 1;
                            // Attempts 1 (prefetch) and 2 (initial hover): cold bare Document.
                            // Attempt 3 (idle-gap retry): warm with real interior controls.
                            if rend_calls < 3 {
                                Some(vec![part(50_030, inset_area, 1)])
                            } else {
                                Some(vec![
                                    part(50_030, inset_area, 1),
                                    part(50_026, webview_card, 2),
                                ])
                            }
                        } else if id == rend2_id {
                            rend2_calls += 1;
                            // Queue a newer hover before the idle gap starts so retry is skipped.
                            if let Some(sender) = tx_interrupt.take() {
                                sender
                                    .send(test_parts_job(other_id, window, false))
                                    .unwrap();
                            }
                            Some(vec![part(50_030, inset_area, 1)])
                        } else if id == other_id {
                            Some(vec![part(50_000, other_btn, 1)])
                        } else {
                            None
                        }
                    },
                };
                parts_worker_with(&mut env, &rx, &done_tx, session_ref);
                (rend_calls, rend2_calls)
            });

            let prefetch_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();

            // 2. Hover the same window: initial tree publishes immediately, then one idle-gap
            // retry delivers the warmed-up inset WebView2 card.
            tx.send(test_parts_job(app_id, window, false)).unwrap();
            let hover_initial = done_rx.recv_timeout(Duration::from_secs(1)).ok();
            let hover_retry = done_rx.recv_timeout(Duration::from_secs(1)).ok();

            // 3. Hover another window with a cold renderer, interrupted by a newer hover:
            // the newer hover preempts the idle-gap retry.
            tx.send(test_parts_job(app2_id, window, false)).unwrap();
            let app2_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let other_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();

            drop(tx);
            let (rend_calls, rend2_calls) = worker.join().unwrap();
            (
                prefetch_out,
                hover_initial,
                hover_retry,
                app2_out,
                other_out,
                rend_calls,
                rend2_calls,
            )
        });

        assert_eq!(prefetch_out.id, app_id);
        assert!(
            matches!(prefetch_out.outcome, Outcome::Later),
            "cold embedded renderer prefetch must be deferred even when host sidebar is non-sparse"
        );

        let hover_initial = hover_initial.expect("initial hover tree");
        assert_eq!(hover_initial.id, app_id);
        let Outcome::Tree(initial_tree) = hover_initial.outcome else {
            panic!("expected initial hover tree");
        };
        assert_eq!(
            initial_tree
                .chain(Point { x: 100, y: 170 })
                .last()
                .map(|z| z.rect),
            Some(sidebar_btn1)
        );
        assert!(!initial_tree.zones().any(|z| z.rect == webview_card));

        let hover_retry = hover_retry.expect("idle-gap retry tree with warmed-up renderer");
        assert_eq!(hover_retry.id, app_id);
        let Outcome::Tree(retry_tree) = hover_retry.outcome else {
            panic!("expected retry tree");
        };
        assert_eq!(
            retry_tree
                .chain(Point { x: 500, y: 200 })
                .last()
                .map(|z| z.rect),
            Some(webview_card)
        );
        assert_eq!(
            rend_calls, 3,
            "prefetch + initial hover + single idle retry"
        );

        assert_eq!(app2_out.id, app2_id);
        assert!(matches!(app2_out.outcome, Outcome::Tree(_)));
        assert_eq!(other_out.id, other_id);
        assert!(matches!(other_out.outcome, Outcome::Tree(_)));
        assert_eq!(
            rend2_calls, 1,
            "newer hover during idle gap must cancel the cold-renderer retry"
        );
    }

    #[test]
    fn host_bare_document_keeps_cold_retry_without_extra_renderer_call() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 1200, 800);
        let sidebar_btn1 = rect(20, 140, 220, 210);
        let sidebar_btn2 = rect(20, 230, 220, 300);
        let inset_area = rect(260, 60, 1200, 800);
        let webview_card = rect(320, 140, 900, 340);

        let cold_host = vec![
            part(50_000, sidebar_btn1, 1),
            part(50_000, sidebar_btn2, 1),
            part(50_030, inset_area, 1),
        ];
        let warm_host = vec![
            part(50_000, sidebar_btn1, 1),
            part(50_000, sidebar_btn2, 1),
            part(50_030, inset_area, 1),
            part(50_026, webview_card, 2),
        ];

        let app_id = 70u64;
        let rend_id = 71u64;
        let warm_app_id = 72u64;
        let warm_rend_id = 73u64;

        let (tx, rx) = channel();
        let (done_tx, done_rx) = channel();
        let session = AtomicU64::new(0);

        // 1. Prefetch sees host's bare Document covering the renderer: must defer (Later)
        // and must NOT make an extra renderer snapshot call.
        tx.send(test_parts_job(app_id, window, true)).unwrap();

        let (
            prefetch_out,
            hover_initial,
            hover_retry,
            warm_out,
            warm_extra,
            host_calls,
            rend_calls,
            warm_host_calls,
            warm_rend_calls,
            retry_gaps,
        ) = std::thread::scope(|scope| {
            let session_ref = &session;
            let worker = scope.spawn(move || {
                let mut host_calls = 0usize;
                let mut rend_calls = 0usize;
                let mut warm_host_calls = 0usize;
                let mut warm_rend_calls = 0usize;
                let mut env = FakePartsEnv {
                    now: Instant::now(),
                    retry_gap: Duration::ZERO,
                    retry_gaps: 0,
                    renderers: HashMap::from([
                        (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                        (warm_app_id, vec![(hwnd_of(warm_rend_id), inset_area)]),
                    ]),
                    on_snapshot: |clock: &mut Instant,
                                  hwnd: HWND,
                                  _area: Rect,
                                  _deadline: Instant| {
                        *clock += Duration::from_millis(5);
                        let id = hwnd.0 as usize as u64;
                        if id == app_id {
                            host_calls += 1;
                            if host_calls < 3 {
                                Some(cold_host.clone())
                            } else {
                                Some(warm_host.clone())
                            }
                        } else if id == rend_id {
                            rend_calls += 1;
                            None
                        } else if id == warm_app_id {
                            warm_host_calls += 1;
                            Some(warm_host.clone())
                        } else if id == warm_rend_id {
                            warm_rend_calls += 1;
                            None
                        } else {
                            None
                        }
                    },
                };
                parts_worker_with(&mut env, &rx, &done_tx, session_ref);
                let retry_gaps = env.retry_gaps;
                (
                    host_calls,
                    rend_calls,
                    warm_host_calls,
                    warm_rend_calls,
                    retry_gaps,
                )
            });

            let prefetch_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();

            // 2. Hover sees bare Document initially, then retry delivers warmed-up controls.
            tx.send(test_parts_job(app_id, window, false)).unwrap();
            let hover_initial = done_rx.recv_timeout(Duration::from_secs(1)).ok();
            let hover_retry = done_rx.recv_timeout(Duration::from_secs(1)).ok();

            // 3. Warm host Document with interior controls completes without retry or renderer call.
            tx.send(test_parts_job(warm_app_id, window, false)).unwrap();
            let warm_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();

            drop(tx);
            let counts = worker.join().unwrap();
            let warm_extra = done_rx.try_recv().ok();
            (
                prefetch_out,
                hover_initial,
                hover_retry,
                warm_out,
                warm_extra,
                counts.0,
                counts.1,
                counts.2,
                counts.3,
                counts.4,
            )
        });

        assert_eq!(prefetch_out.id, app_id);
        assert!(
            matches!(prefetch_out.outcome, Outcome::Later),
            "bare host Document on prefetch must defer rather than finalize for the session"
        );
        let hover_initial = hover_initial.expect("initial hover tree");
        assert!(matches!(hover_initial.outcome, Outcome::Tree(_)));
        let hover_retry = hover_retry.expect("retry tree after bare host Document warms up");
        let Outcome::Tree(retry_tree) = hover_retry.outcome else {
            panic!("expected retry tree");
        };
        assert_eq!(
            retry_tree
                .chain(Point { x: 500, y: 200 })
                .last()
                .map(|z| z.rect),
            Some(webview_card)
        );
        assert_eq!(host_calls, 3, "prefetch + initial hover + retry");
        assert_eq!(
            rend_calls, 0,
            "no extra renderer COM call when host has Document"
        );

        assert_eq!(warm_out.id, warm_app_id);
        assert!(matches!(warm_out.outcome, Outcome::Tree(_)));
        assert!(warm_extra.is_none(), "warm host Document must not retry");
        assert_eq!(
            retry_gaps, 1,
            "only the cold bare Document hover may enter a retry gap"
        );
        assert_eq!(warm_host_calls, 1);
        assert_eq!(warm_rend_calls, 0);
    }

    #[test]
    fn failed_host_and_renderer_snapshots_preserve_embedded_incompleteness() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 1000, 800);
        let inset_area = rect(200, 60, 1000, 800);
        let webview_card = rect(260, 140, 860, 340);
        let app_id = 80u64;
        let rend_id = 81u64;

        let (tx, rx) = channel();
        let (done_tx, done_rx) = channel();
        let session = AtomicU64::new(0);

        // 1. Prefetch: both host and renderer fail (WindowSnapshot::None).
        tx.send(test_parts_job(app_id, window, true)).unwrap();

        let (prefetch_out, hover_initial, hover_retry, rend_calls) = std::thread::scope(|scope| {
            let session_ref = &session;
            let worker = scope.spawn(move || {
                let mut rend_calls = 0usize;
                let mut env = FakePartsEnv {
                    now: Instant::now(),
                    retry_gap: Duration::ZERO,
                    retry_gaps: 0,
                    renderers: HashMap::from([(app_id, vec![(hwnd_of(rend_id), inset_area)])]),
                    on_snapshot: |clock: &mut Instant,
                                  hwnd: HWND,
                                  _area: Rect,
                                  _deadline: Instant| {
                        *clock += Duration::from_millis(5);
                        let id = hwnd.0 as usize as u64;
                        if id == rend_id {
                            rend_calls += 1;
                            if rend_calls < 3 {
                                None
                            } else {
                                Some(vec![
                                    part(50_030, inset_area, 1),
                                    part(50_026, webview_card, 2),
                                ])
                            }
                        } else {
                            None
                        }
                    },
                };
                parts_worker_with(&mut env, &rx, &done_tx, session_ref);
                rend_calls
            });

            let prefetch_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();

            // 2. Hover: both fail initially (Outcome::Nothing), then idle-gap retry recovers.
            tx.send(test_parts_job(app_id, window, false)).unwrap();
            let hover_initial = done_rx.recv_timeout(Duration::from_secs(1)).ok();
            let hover_retry = done_rx.recv_timeout(Duration::from_secs(1)).ok();

            drop(tx);
            let rend_calls = worker.join().unwrap();
            (prefetch_out, hover_initial, hover_retry, rend_calls)
        });

        assert_eq!(prefetch_out.id, app_id);
        assert!(
            matches!(prefetch_out.outcome, Outcome::Later),
            "all-failed prefetch with eligible embedded renderer must defer, not finalize"
        );
        let hover_initial = hover_initial.expect("initial hover outcome");
        assert!(matches!(hover_initial.outcome, Outcome::Nothing));
        let hover_retry = hover_retry.expect("retry tree after all-failed initial hover");
        let Outcome::Tree(retry_tree) = hover_retry.outcome else {
            panic!("expected retry tree");
        };
        assert_eq!(
            retry_tree
                .chain(Point { x: 400, y: 200 })
                .last()
                .map(|z| z.rect),
            Some(webview_card)
        );
        assert_eq!(rend_calls, 3);
    }

    #[test]
    fn still_sparse_retry_after_nothing_keeps_inferred_panels() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 1000, 800);
        let inset_area = rect(0, 40, 1000, 800);
        let webview_card = rect(260, 140, 860, 340);
        let app_id = 82u64;
        let rend_id = 83u64;
        let app2_id = 84u64;
        let rend2_id = 85u64;

        let grid = Arc::new(LumaGrid {
            size: window.size(),
            luma: (0..1000 * 800)
                .map(|p| if p % 1000 < 250 { 24 } else { 28 })
                .collect(),
        });

        let (app1_before_retry, app1_after_retry, app2_after_retry, rend_calls, rend2_calls) =
            std::thread::scope(|scope| {
                let (children_tx, children_rx) = channel();
                let (parts_tx, parts_rx) = channel();
                let (done_tx, done_rx) = channel();
                let session = Arc::new(AtomicU64::new(0));
                let mut source = ZoneSource {
                    children: children_tx,
                    parts: parts_tx,
                    done: done_rx,
                    session: Arc::clone(&session),
                    wake: None,
                    cache: IdMap::default(),
                    windows: None,
                    windows_asked: false,
                    desktop: RefCell::default(),
                    ahead: None,
                    cards: Vec::new(),
                    cards_state: State::NotAsked,
                };
                source.begin_session(Arc::new(|| {}));

                let (app1_retry_entered_tx, app1_retry_entered_rx) = channel();
                let (app1_allow_retry_tx, app1_allow_retry_rx) = channel();
                let (app1_retry_done_tx, app1_retry_done_rx) = channel();
                let (app2_retry_entered_tx, app2_retry_entered_rx) = channel();
                let (app2_allow_retry_tx, app2_allow_retry_rx) = channel();
                let (app2_retry_done_tx, app2_retry_done_rx) = channel();

                let worker_done_tx = done_tx.clone();
                let worker_session = Arc::clone(&session);
                let worker = scope.spawn(move || {
                    let mut host_calls = 0usize;
                    let mut rend_calls = 0usize;
                    let mut host2_calls = 0usize;
                    let mut rend2_calls = 0usize;
                    let mut env = FakePartsEnv {
                        now: Instant::now(),
                        retry_gap: Duration::ZERO,
                        retry_gaps: 0,
                        renderers: HashMap::from([
                            (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                            (app2_id, vec![(hwnd_of(rend2_id), inset_area)]),
                        ]),
                        on_snapshot: |clock: &mut Instant,
                                      hwnd: HWND,
                                      _area: Rect,
                                      _deadline: Instant| {
                            *clock += Duration::from_millis(5);
                            let id = hwnd.0 as usize as u64;
                            if id == app_id {
                                host_calls += 1;
                                if host_calls == 1 {
                                    None
                                } else {
                                    let _ = app1_retry_entered_tx.send(());
                                    let _ = app1_allow_retry_rx.recv();
                                    Some(Vec::new())
                                }
                            } else if id == rend_id {
                                rend_calls += 1;
                                if rend_calls == 1 {
                                    None
                                } else {
                                    let _ = app1_retry_done_tx.send(());
                                    Some(vec![part(50_030, inset_area, 1)])
                                }
                            } else if id == app2_id {
                                host2_calls += 1;
                                if host2_calls == 1 {
                                    None
                                } else {
                                    let _ = app2_retry_entered_tx.send(());
                                    let _ = app2_allow_retry_rx.recv();
                                    Some(Vec::new())
                                }
                            } else if id == rend2_id {
                                rend2_calls += 1;
                                if rend2_calls == 1 {
                                    None
                                } else {
                                    let _ = app2_retry_done_tx.send(());
                                    Some(vec![
                                        part(50_030, inset_area, 1),
                                        part(50_026, webview_card, 2),
                                    ])
                                }
                            } else {
                                None
                            }
                        },
                    };
                    parts_worker_with(&mut env, &parts_rx, &worker_done_tx, &worker_session);
                    (rend_calls, rend2_calls)
                });

                // 1. First hover fails completely (Nothing); panels are inferred during the retry
                //    gap; retry returns only an empty host + bare Document and must keep them.
                source.request(app_id, window, true);
                let child_job = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                app1_retry_entered_rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("retry started after Nothing");
                finish(
                    &done_tx,
                    &child_job,
                    Stage::Children,
                    Outcome::Tree(ZoneTree::new(window, [])),
                );
                assert!(source.poll());
                assert!(source.needs_panels(app_id));
                source.request_panels(app_id, window, &grid, &[]);
                let panel_job = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                let panel_outcome = panel_job.picture.as_ref().unwrap().detect(window, 100);
                finish(&done_tx, &panel_job, Stage::Panels, panel_outcome);
                assert!(source.poll());
                let app1_before_retry = source
                    .get(app_id)
                    .unwrap()
                    .chain(Point { x: 100, y: 300 })
                    .last()
                    .map(|z| z.rect);

                app1_allow_retry_tx.send(()).unwrap();
                app1_retry_done_rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("still-sparse retry completed");

                // 2. When the retry DOES deliver useful controls, it replaces the inferred panels.
                source.request(app2_id, window, true);
                let child_job2 = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                app2_retry_entered_rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("app2 retry started after Nothing");
                finish(
                    &done_tx,
                    &child_job2,
                    Stage::Children,
                    Outcome::Tree(ZoneTree::new(window, [])),
                );
                assert!(source.poll());
                assert!(source.needs_panels(app2_id));
                source.request_panels(app2_id, window, &grid, &[]);
                let panel_job2 = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                let panel_outcome2 = panel_job2.picture.as_ref().unwrap().detect(window, 100);
                finish(&done_tx, &panel_job2, Stage::Panels, panel_outcome2);
                assert!(source.poll());

                app2_allow_retry_tx.send(()).unwrap();
                app2_retry_done_rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("warm retry completed");

                // Disconnect the parts worker and join it before checking final state.
                let (dummy_tx, _dummy_rx) = channel();
                let _ = std::mem::replace(&mut source.parts, dummy_tx);
                let (rend_calls, rend2_calls) = worker.join().unwrap();
                source.poll();
                let app1_after_retry = source
                    .get(app_id)
                    .unwrap()
                    .chain(Point { x: 100, y: 300 })
                    .last()
                    .map(|z| z.rect);
                let app2_after_retry = source
                    .get(app2_id)
                    .unwrap()
                    .chain(Point { x: 400, y: 200 })
                    .last()
                    .map(|z| z.rect);
                (
                    app1_before_retry,
                    app1_after_retry,
                    app2_after_retry,
                    rend_calls,
                    rend2_calls,
                )
            });

        assert_eq!(rend_calls, 2);
        assert_eq!(rend2_calls, 2);
        assert_eq!(
            app1_before_retry,
            Some(rect(0, 0, 250, 800)),
            "inferred panel must be active before retry finishes"
        );
        assert_eq!(
            app1_after_retry,
            Some(rect(0, 0, 250, 800)),
            "still-sparse retry must keep inferred panels"
        );
        assert_eq!(
            app2_after_retry,
            Some(webview_card),
            "useful retry controls must replace inferred panels"
        );
    }

    #[test]
    fn overlapping_native_sibling_does_not_mark_bare_host_document_warm() {
        let h = |id: usize| HWND(id as *mut core::ffi::c_void);
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 1200, 800);
        let inset_area = rect(260, 60, 1200, 800);
        let sidebar_btn = rect(20, 140, 220, 210);
        // Native host siblings overlapping the bare WebView2 Document area (60x100 px and a
        // sibling container with a deeper child) must NOT count as renderer content.
        let overlap_before = rect(300, 120, 360, 220);
        let overlap_after_box = rect(400, 120, 480, 240);
        let overlap_after_child = rect(410, 130, 470, 230);
        let webview_card = rect(520, 180, 960, 380);

        let cold_host = vec![
            part(50_033, window, 1),
            part(50_000, sidebar_btn, 2),
            part(50_000, overlap_before, 2),
            part(50_030, inset_area, 2),
            part(50_033, overlap_after_box, 2),
            part(50_000, overlap_after_child, 3),
        ];
        let warm_host = vec![
            part(50_033, window, 1),
            part(50_000, sidebar_btn, 2),
            part(50_000, overlap_before, 2),
            part(50_030, inset_area, 2),
            part(50_026, webview_card, 3),
            part(50_033, overlap_after_box, 2),
            part(50_000, overlap_after_child, 3),
        ];

        // 1. Direct snapshot check: bare host Document with overlapping native siblings is still
        //    incomplete and does not trigger an extra renderer snapshot call.
        let t0 = Instant::now();
        let deadline = t0 + crate::uia::DEADLINE;
        let mut rend_calls = 0usize;
        let mut zones = Vec::new();
        let WindowSnapshot::Done {
            embedded_incomplete,
            useful_renderers,
            ..
        } = snapshot_window_parts(
            WindowKind::Other,
            window,
            window,
            100,
            &mut zones,
            &[(h(99), inset_area)],
            t0,
            deadline,
            || false,
            |target, _, _, _, _| {
                if target.is_some() {
                    rend_calls += 1;
                    (None, t0)
                } else {
                    (Some(cold_host.clone()), t0)
                }
            },
        )
        else {
            panic!("expected host snapshot");
        };
        assert!(
            embedded_incomplete,
            "overlapping native sibling must not suppress cold retry for a bare host Document"
        );
        assert_eq!(useful_renderers, 0);
        assert_eq!(
            rend_calls, 0,
            "no extra renderer COM call when host already exposes covering Document"
        );

        // 2. Worker check: cold hover retries and delivers the Document's own descendant once warm.
        let app_id = 86u64;
        let rend_id = 87u64;
        let (tx, rx) = channel();
        let (done_tx, done_rx) = channel();
        let session = AtomicU64::new(0);
        tx.send(test_parts_job(app_id, window, false)).unwrap();

        let (initial, retry, host_calls, worker_rend_calls) = std::thread::scope(|scope| {
            let session_ref = &session;
            let worker = scope.spawn(move || {
                let mut host_calls = 0usize;
                let mut rend_calls = 0usize;
                let mut env = FakePartsEnv {
                    now: Instant::now(),
                    retry_gap: Duration::ZERO,
                    retry_gaps: 0,
                    renderers: HashMap::from([(app_id, vec![(hwnd_of(rend_id), inset_area)])]),
                    on_snapshot: |clock: &mut Instant,
                                  hwnd: HWND,
                                  _area: Rect,
                                  _deadline: Instant| {
                        *clock += Duration::from_millis(5);
                        let id = hwnd.0 as usize as u64;
                        if id == app_id {
                            host_calls += 1;
                            if host_calls == 1 {
                                Some(cold_host.clone())
                            } else {
                                Some(warm_host.clone())
                            }
                        } else if id == rend_id {
                            rend_calls += 1;
                            None
                        } else {
                            None
                        }
                    },
                };
                parts_worker_with(&mut env, &rx, &done_tx, session_ref);
                (host_calls, rend_calls)
            });

            let initial = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let retry = done_rx.recv_timeout(Duration::from_secs(1)).ok();
            drop(tx);
            let (host_calls, worker_rend_calls) = worker.join().unwrap();
            (initial, retry, host_calls, worker_rend_calls)
        });

        assert!(matches!(initial.outcome, Outcome::Tree(_)));
        let retry = retry.expect("bare host Document with overlapping sibling must retry");
        let Outcome::Tree(retry_tree) = retry.outcome else {
            panic!("expected retry tree");
        };
        assert_eq!(
            retry_tree
                .chain(Point { x: 600, y: 240 })
                .last()
                .map(|z| z.rect),
            Some(webview_card)
        );
        assert_eq!(host_calls, 2);
        assert_eq!(worker_rend_calls, 0);
    }

    #[test]
    fn empty_bounds_native_sibling_does_not_inflate_child_depth_into_bare_document() {
        let h = |id: usize| HWND(id as *mut core::ffi::c_void);
        let raw = |rect, parent, control| snip_geometry::RawPart {
            rect,
            parent,
            control,
            skip: false,
        };
        let window = rect(0, 0, 1200, 800);
        let inset_area = rect(260, 60, 1200, 800);
        let overlap_btn = rect(300, 120, 380, 220);
        let webview_card = rect(520, 180, 960, 380);

        // An empty-bounds native sibling wrapper is dropped during clipping, while its
        // visible overlapping button survives. Its button must NOT inherit an inflated
        // depth that makes it look like a descendant of the preceding bare Document.
        let cold_raw = [
            raw(window, None, 50_033),
            raw(inset_area, Some(0), 50_030),
            raw(Rect::default(), Some(0), 50_033),
            raw(overlap_btn, Some(2), 50_000),
        ];
        let cold_host = snip_geometry::clip_parts_to_ancestors(window, &cold_raw);

        // Conversely, an empty-bounds wrapper INSIDE the Document must still keep its
        // real WebView2 descendant inside the Document's subtree.
        let warm_raw = [
            raw(window, None, 50_033),
            raw(inset_area, Some(0), 50_030),
            raw(Rect::default(), Some(1), 50_026),
            raw(webview_card, Some(2), 50_026),
            raw(Rect::default(), Some(0), 50_033),
            raw(overlap_btn, Some(4), 50_000),
        ];
        let warm_host = snip_geometry::clip_parts_to_ancestors(window, &warm_raw);

        let t0 = Instant::now();
        let deadline = t0 + crate::uia::DEADLINE;
        let mut rend_calls = 0usize;
        let mut zones = Vec::new();
        let WindowSnapshot::Done {
            embedded_incomplete,
            useful_renderers,
            ..
        } = snapshot_window_parts(
            WindowKind::Other,
            window,
            window,
            100,
            &mut zones,
            &[(h(98), inset_area)],
            t0,
            deadline,
            || false,
            |target, _, _, _, _| {
                if target.is_some() {
                    rend_calls += 1;
                    (None, t0)
                } else {
                    (Some(cold_host.clone()), t0)
                }
            },
        )
        else {
            panic!("expected host snapshot");
        };
        assert!(
            embedded_incomplete,
            "child of dropped empty-bounds native sibling must not mark bare Document warm"
        );
        assert_eq!(useful_renderers, 0);
        assert_eq!(rend_calls, 0);

        let mut zones = Vec::new();
        let WindowSnapshot::Done {
            embedded_incomplete: warm_incomplete,
            useful_renderers: warm_useful,
            ..
        } = snapshot_window_parts(
            WindowKind::Other,
            window,
            window,
            100,
            &mut zones,
            &[(h(98), inset_area)],
            t0,
            deadline,
            || false,
            |target, _, _, _, _| {
                if target.is_some() {
                    rend_calls += 1;
                    (None, t0)
                } else {
                    (Some(warm_host.clone()), t0)
                }
            },
        )
        else {
            panic!("expected warm host snapshot");
        };
        assert!(
            !warm_incomplete,
            "descendant through an empty wrapper inside the Document must mark it warm"
        );
        assert_eq!(warm_useful, 1);
        assert_eq!(rend_calls, 0);
    }

    #[test]
    fn full_window_webview_retry_accepts_36px_rows_and_fallback_parts_without_overwriting_panels() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 800, 600);
        // Typical Raycast-style 36 px-high selectable rows at 100 % DPI.
        let row1 = rect(12, 120, 788, 156);
        let row2 = rect(12, 156, 788, 192);
        let row3 = rect(12, 192, 788, 228);
        // Sub-48 px non-row control near the top (still sparse by itself).
        let search_box = rect(12, 16, 788, 52);

        let rows_app = 94u64;
        let rows_rend = 95u64;
        let sparse_no_panels_app = 96u64;
        let sparse_no_panels_rend = 97u64;
        let sparse_with_panels_app = 98u64;
        let sparse_with_panels_rend = 99u64;

        let panel_grid = Arc::new(LumaGrid {
            size: window.size(),
            luma: (0..800 * 600)
                .map(|p| if p % 800 < 200 { 24 } else { 28 })
                .collect(),
        });

        let (rows_hit, rows_sparse, fallback_hit, protected_panel_hit) =
            std::thread::scope(|scope| {
                let (children_tx, children_rx) = channel();
                let (parts_tx, parts_rx) = channel();
                let (done_tx, done_rx) = channel();
                let session = Arc::new(AtomicU64::new(0));
                let mut source = ZoneSource {
                    children: children_tx,
                    parts: parts_tx,
                    done: done_rx,
                    session: Arc::clone(&session),
                    wake: None,
                    cache: IdMap::default(),
                    windows: None,
                    windows_asked: false,
                    desktop: RefCell::default(),
                    ahead: None,
                    cards: Vec::new(),
                    cards_state: State::NotAsked,
                };
                source.begin_session(Arc::new(|| {}));

                let (done1_tx, done1_rx) = channel();
                let (done2_tx, done2_rx) = channel();
                let (enter3_tx, enter3_rx) = channel();
                let (allow3_tx, allow3_rx) = channel();
                let (done3_tx, done3_rx) = channel();

                let worker_done_tx = done_tx.clone();
                let worker_session = Arc::clone(&session);
                let worker = scope.spawn(move || {
                    let mut calls: HashMap<u64, usize> = HashMap::new();
                    let mut env = FakePartsEnv {
                        now: Instant::now(),
                        retry_gap: Duration::ZERO,
                        retry_gaps: 0,
                        renderers: HashMap::from([
                            (rows_app, vec![(hwnd_of(rows_rend), window)]),
                            (
                                sparse_no_panels_app,
                                vec![(hwnd_of(sparse_no_panels_rend), window)],
                            ),
                            (
                                sparse_with_panels_app,
                                vec![(hwnd_of(sparse_with_panels_rend), window)],
                            ),
                        ]),
                        on_snapshot: |clock: &mut Instant,
                                      hwnd: HWND,
                                      _area: Rect,
                                      _deadline: Instant| {
                            *clock += Duration::from_millis(5);
                            let id = hwnd.0 as usize as u64;
                            let n = calls.entry(id).or_default();
                            *n += 1;
                            if *n == 1 {
                                return None;
                            }
                            if id == rows_app || id == sparse_no_panels_app {
                                Some(Vec::new())
                            } else if id == rows_rend {
                                let _ = done1_tx.send(());
                                Some(vec![
                                    part(50_030, window, 1),
                                    part(50_026, row1, 2),
                                    part(50_007, row2, 2),
                                    part(50_026, row3, 2),
                                ])
                            } else if id == sparse_no_panels_rend {
                                let _ = done2_tx.send(());
                                Some(vec![part(50_030, window, 1), part(50_004, search_box, 2)])
                            } else if id == sparse_with_panels_app {
                                let _ = enter3_tx.send(());
                                let _ = allow3_rx.recv();
                                Some(Vec::new())
                            } else if id == sparse_with_panels_rend {
                                let _ = done3_tx.send(());
                                Some(vec![part(50_030, window, 1), part(50_004, search_box, 2)])
                            } else {
                                None
                            }
                        },
                    };
                    parts_worker_with(&mut env, &parts_rx, &worker_done_tx, &worker_session);
                });

                // 1. After Outcome::Nothing with no inferred panels, 36 px-high selectable rows
                //    must be accepted (and treated as non-sparse useful content).
                source.request(rows_app, window, true);
                let child1 = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                finish(
                    &done_tx,
                    &child1,
                    Stage::Children,
                    Outcome::Tree(ZoneTree::new(window, [])),
                );
                done1_rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("rows_app retry completed");
                // 2. After Outcome::Nothing with no inferred panels, even still-sparse real parts
                //    (a 36 px Edit search box) must replace an empty window.
                source.request(sparse_no_panels_app, window, true);
                let child2 = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                finish(
                    &done_tx,
                    &child2,
                    Stage::Children,
                    Outcome::Tree(ZoneTree::new(window, [])),
                );
                done2_rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("sparse_no_panels_app retry completed");
                // 3. When inferred panels ARE installed before a still-sparse retry finishes,
                //    the still-sparse retry must keep the inferred panels intact.
                source.request(sparse_with_panels_app, window, true);
                let child3 = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                enter3_rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("app3 retry entered");
                finish(
                    &done_tx,
                    &child3,
                    Stage::Children,
                    Outcome::Tree(ZoneTree::new(window, [])),
                );
                assert!(source.poll());
                assert!(source.needs_panels(sparse_with_panels_app));
                source.request_panels(sparse_with_panels_app, window, &panel_grid, &[]);
                let panel3 = children_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                let panel3_out = panel3.picture.as_ref().unwrap().detect(window, 100);
                finish(&done_tx, &panel3, Stage::Panels, panel3_out);
                assert!(source.poll());

                allow3_tx.send(()).unwrap();
                done3_rx
                    .recv_timeout(Duration::from_secs(1))
                    .expect("app3 retry completed");

                let (dummy_tx, _dummy_rx) = channel();
                let _ = std::mem::replace(&mut source.parts, dummy_tx);
                worker.join().unwrap();
                source.poll();

                let rows_tree = source.get(rows_app).unwrap();
                let rows_hit = rows_tree
                    .chain(Point { x: 400, y: 138 })
                    .last()
                    .map(|z| z.rect);
                let rows_sparse = sparse(rows_tree);
                let fallback_hit = source
                    .get(sparse_no_panels_app)
                    .unwrap()
                    .chain(Point { x: 400, y: 34 })
                    .last()
                    .map(|z| z.rect);
                let protected_panel_hit = source
                    .get(sparse_with_panels_app)
                    .unwrap()
                    .chain(Point { x: 100, y: 300 })
                    .last()
                    .map(|z| z.rect);
                (rows_hit, rows_sparse, fallback_hit, protected_panel_hit)
            });

        assert_eq!(
            rows_hit,
            Some(row1),
            "36 px selectable rows recovered on retry must not be discarded"
        );
        assert!(
            !rows_sparse,
            "36 px selectable rows must count as non-sparse content"
        );
        assert_eq!(
            fallback_hit,
            Some(search_box),
            "real parts recovered after Outcome::Nothing must be used when no panels exist"
        );
        assert_eq!(
            protected_panel_hit,
            Some(rect(0, 0, 200, 600)),
            "still-sparse retry must not overwrite inferred panels"
        );
    }

    #[test]
    fn single_generic_group_stays_sparse_while_stacked_aligned_group_rows_and_list_items_count() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 800, 600);
        let single_group = part(50_026, rect(100, 200, 200, 224), 1);

        // A single 100x24 generic Group in an otherwise empty 800x600 window must remain
        // sparse so panel inference is not suppressed.
        let single_tree = ZoneTree::new(window, [single_group]);
        assert!(
            sparse(&single_tree),
            "single 100x24 generic Group must not suppress panel inference"
        );

        // Inside a WebView2 Document, a single 100x24 generic Group (or nested duplicates at
        // the same rect, or only two rows) must stay sparse so the cold retry is not suppressed.
        let doc = part(50_030, window, 1);
        let single_in_doc = [doc, part(50_026, rect(100, 200, 200, 224), 2)];
        assert!(
            matches!(
                host_document_state(window, &single_in_doc, &[]),
                HostDocument::Sparse
            ),
            "single 100x24 Group inside WebView2 Document must not suppress cold retry"
        );
        let nested_dup_groups = [
            doc,
            part(50_026, rect(100, 200, 200, 224), 2),
            part(50_026, rect(100, 200, 200, 224), 3),
            part(50_026, rect(100, 200, 200, 224), 4),
        ];
        assert!(
            matches!(
                host_document_state(window, &nested_dup_groups, &[]),
                HostDocument::Sparse
            ),
            "nested duplicate 100x24 Groups must not count as stacked rows"
        );
        let two_rows = [
            doc,
            part(50_026, rect(12, 120, 788, 156), 2),
            part(50_026, rect(12, 156, 788, 192), 2),
        ];
        assert!(
            matches!(
                host_document_state(window, &two_rows, &[]),
                HostDocument::Sparse
            ),
            "fewer than 3 generic Group rows must remain sparse"
        );
        // Widths 100/96/104 at lefts 100/101/102 are each within 4 px of the first row,
        // but span 8 px across the group (> GROUP_ROW_ALIGN_PX) and must remain sparse.
        let wide_spread_rows = [
            doc,
            part(50_026, rect(100, 120, 200, 156), 2),
            part(50_026, rect(101, 156, 197, 192), 2),
            part(50_026, rect(102, 192, 206, 228), 2),
        ];
        assert!(
            sparse(&ZoneTree::new(window, wide_spread_rows)),
            "Group rows whose widths span more than 4 px across the set must stay sparse"
        );
        assert!(
            matches!(
                host_document_state(window, &wide_spread_rows, &[]),
                HostDocument::Sparse
            ),
            "Group rows with an 8 px width spread inside Document must stay sparse"
        );
        // Widths 102/100/100 at lefts 100/101/102 span only 2 px across both left and width,
        // even though the leftmost row is wider than the others.
        let tight_spread_rows = [
            doc,
            part(50_026, rect(100, 120, 202, 156), 2),
            part(50_026, rect(101, 156, 201, 192), 2),
            part(50_026, rect(102, 192, 202, 228), 2),
        ];
        assert!(
            !sparse(&ZoneTree::new(window, tight_spread_rows)),
            "Group rows within a 4 px spread across all rows must count as non-sparse"
        );

        // Three stacked aligned generic Group rows (same x/width within a few px) count as
        // useful interior content both in sparse() and inside a WebView2 Document.
        let three_group_rows = [
            doc,
            part(50_026, rect(12, 120, 788, 156), 2),
            part(50_026, rect(13, 156, 789, 192), 2),
            part(50_026, rect(12, 192, 788, 228), 2),
        ];
        assert!(
            !sparse(&ZoneTree::new(window, three_group_rows)),
            "3+ stacked aligned generic Group rows must count as non-sparse"
        );
        assert!(
            matches!(
                host_document_state(window, &three_group_rows, &[]),
                HostDocument::Warm
            ),
            "3+ stacked aligned generic Group rows inside Document must mark it warm"
        );

        // Selectable item controls stay non-sparse even as a single row.
        for control in [50_007, 50_011, 50_024, 50_029] {
            let item = part(control, rect(100, 200, 200, 224), 2);
            assert!(
                !sparse(&ZoneTree::new(window, [item])),
                "control {control} row must stay non-sparse"
            );
            assert!(
                matches!(
                    host_document_state(window, &[doc, item], &[]),
                    HostDocument::Warm
                ),
                "control {control} row inside Document must mark it warm"
            );
        }
    }

    #[test]
    fn duplicate_same_window_hover_during_retry_gap_does_not_cancel_cold_retry() {
        let part = |control, r, depth| Zone {
            rect: r,
            kind: ZoneKind::Part,
            control,
            depth,
            raw_depth: 0,
        };
        let window = rect(0, 0, 1200, 800);
        let resized = rect(0, 0, 1000, 700);
        let sidebar_btn = rect(20, 140, 220, 210);
        let inset_area = rect(260, 60, 1200, 800);
        let resized_inset = rect(260, 60, 1000, 700);
        let webview_card = rect(320, 140, 900, 340);

        let app_id = 90u64;
        let rend_id = 91u64;
        let app2_id = 92u64;
        let rend2_id = 93u64;

        let (tx, rx) = channel();
        let (done_tx, done_rx) = channel();
        let session = AtomicU64::new(0);

        // Cold prefetch for app_id starts.
        tx.send(test_parts_job(app_id, window, true)).unwrap();

        let mut tx_from_worker = Some(tx.clone());
        let (rend2_third_tx, rend2_third_rx) = channel();
        let (
            prefetch_out,
            hover_initial,
            hover_retry,
            resized_first,
            resized_second,
            resized_extra,
            rend_calls,
            rend2_calls,
        ) = std::thread::scope(|scope| {
            let session_ref = &session;
            let worker = scope.spawn(move || {
                let mut rend_calls = 0usize;
                let mut rend2_calls = 0usize;
                let mut env = FakePartsEnv {
                    now: Instant::now(),
                    retry_gap: Duration::ZERO,
                    retry_gaps: 0,
                    renderers: HashMap::from([
                        (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                        (app2_id, vec![(hwnd_of(rend2_id), resized_inset)]),
                    ]),
                    on_snapshot: |clock: &mut Instant,
                                  hwnd: HWND,
                                  _area: Rect,
                                  _deadline: Instant| {
                        *clock += Duration::from_millis(5);
                        let id = hwnd.0 as usize as u64;
                        if id == app_id || id == app2_id {
                            Some(vec![part(50_000, sidebar_btn, 1)])
                        } else if id == rend_id {
                            rend_calls += 1;
                            match rend_calls {
                                // Call 1 (cold prefetch's last renderer call): real hover arrives.
                                1 => {
                                    if let Some(sender) = tx_from_worker.as_ref() {
                                        sender.send(test_parts_job(app_id, window, false)).unwrap();
                                    }
                                    Some(vec![part(50_030, inset_area, 1)])
                                }
                                // Call 2 (first hover's renderer call): overlay reacted to prefetch's
                                // Later and queued a duplicate same-window hover that lands in the retry gap.
                                2 => {
                                    if let Some(sender) = tx_from_worker.as_ref() {
                                        sender.send(test_parts_job(app_id, window, false)).unwrap();
                                    }
                                    Some(vec![part(50_030, inset_area, 1)])
                                }
                                // Call 3 (retry after coalescing duplicate): renderer is now warm.
                                _ => Some(vec![
                                    part(50_030, inset_area, 1),
                                    part(50_026, webview_card, 2),
                                ]),
                            }
                        } else if id == rend2_id {
                            rend2_calls += 1;
                            // Same window id with a DIFFERENT rect must still interrupt the retry gap.
                            if rend2_calls == 1
                                && let Some(sender) = tx_from_worker.take()
                            {
                                sender
                                    .send(test_parts_job(app2_id, resized, false))
                                    .unwrap();
                            } else if rend2_calls == 3 {
                                let _ = rend2_third_tx.send(());
                            }
                            Some(vec![part(50_030, resized_inset, 1)])
                        } else {
                            None
                        }
                    },
                };
                parts_worker_with(&mut env, &rx, &done_tx, session_ref);
                (rend_calls, rend2_calls)
            });

            let prefetch_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let hover_initial = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let hover_retry = done_rx.recv_timeout(Duration::from_secs(1)).ok();

            // Verify a different rect for the same window id still cancels the old retry.
            tx.send(test_parts_job(app2_id, window, false)).unwrap();
            let resized_first = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let resized_second = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            rend2_third_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("resized window must run its own retry before disconnect");

            drop(tx);
            let (rend_calls, rend2_calls) = worker.join().unwrap();
            let resized_extra = done_rx.try_recv().ok();
            (
                prefetch_out,
                hover_initial,
                hover_retry,
                resized_first,
                resized_second,
                resized_extra,
                rend_calls,
                rend2_calls,
            )
        });

        assert_eq!(prefetch_out.id, app_id);
        assert!(matches!(prefetch_out.outcome, Outcome::Later));
        assert_eq!(hover_initial.id, app_id);
        assert!(matches!(hover_initial.outcome, Outcome::Tree(_)));
        let hover_retry = hover_retry.expect("duplicate hover must not cancel its own cold retry");
        let Outcome::Tree(retry_tree) = hover_retry.outcome else {
            panic!("expected warm retry tree");
        };
        assert_eq!(
            retry_tree
                .chain(Point { x: 500, y: 200 })
                .last()
                .map(|z| z.rect),
            Some(webview_card)
        );
        assert_eq!(rend_calls, 3, "prefetch + first hover + coalesced retry");

        assert_eq!(resized_first.id, app2_id);
        assert_eq!(resized_first.window, window);
        assert_eq!(resized_second.id, app2_id);
        assert_eq!(resized_second.window, resized);
        assert!(
            resized_extra.is_none(),
            "still-bare resized retry must not emit an unimproved tree"
        );
        // 1 initial for `window` (retry cancelled by `resized`), then 1 initial + 1 retry for `resized`.
        assert_eq!(rend2_calls, 3);
    }

    #[test]
    fn page_bounds_match_the_full_tree_even_with_fractional_client_rounding() {
        let frame = rect(129, 120, 2031, 1641);
        let client = Zone {
            rect: rect(131, 120, 2029, 1639),
            kind: ZoneKind::Child,
            control: 0,
            depth: 1,
            raw_depth: 0,
        };
        let renderer = rect(137, 240, 2024, 1634);
        let pane = rect(131, 240, 2030, 1640);
        assert_eq!(page_bounds(renderer, frame, &[client], 150), pane);
        let sidebar = Rect {
            left: 320,
            ..renderer
        };
        assert_eq!(page_bounds(sidebar, frame, &[client], 150), sidebar);
    }

    #[test]
    fn prefetched_browser_includes_the_favourites_row_up_to_the_delivered_page() {
        let window = rect(0, 0, 2000, 1300);
        let part = |control, rect| Zone {
            kind: ZoneKind::Part,
            control,
            rect,
            depth: 1,
            raw_depth: 0,
        };
        let bounds = rect(0, 117, 2000, 1300);
        let page = BrowserPage {
            bounds,
            zones: vec![part(50_030, bounds)],
            native_count: 0,
            scale: 100,
        };
        let tree = page
            .with_controls(
                window,
                vec![
                    part(50_018, rect(4, 0, 1862, 42)),
                    part(50_021, rect(0, 42, 2000, 82)),
                    part(50_000, rect(66, 85, 147, 114)),
                ],
            )
            .unwrap();
        let chain = tree.chain(Point { x: 90, y: 98 });
        assert_eq!(chain[1].rect, rect(0, 0, 2000, 117));
        assert_eq!(chain[2].rect, rect(0, 82, 2000, 117));
        assert_eq!(chain[3].control, 50_000);
        assert_eq!(tree.chain(Point { x: 90, y: 117 })[1].rect, bounds);
    }

    #[test]
    fn browser_controls_leave_every_chain_inside_the_page_as_it_was() {
        // Edge at 150 %: the client child window, the page area around the renderer,
        // the document collapsing into it, a card with a button.
        let window = rect(129, 120, 2031, 1641);
        let part = |rect, control| Zone {
            rect,
            kind: ZoneKind::Part,
            control,
            depth: 1,
            raw_depth: 0,
        };
        let page = BrowserPage {
            bounds: rect(131, 240, 2030, 1640),
            zones: vec![
                Zone {
                    rect: rect(131, 120, 2029, 1639),
                    kind: ZoneKind::Child,
                    control: 0,
                    depth: 1,
                    raw_depth: 0,
                },
                part(rect(131, 240, 2030, 1640), 50_033),
                part(rect(137, 240, 2024, 1634), 50_030),
                part(rect(423, 312, 850, 501), 50_026),
                part(rect(447, 409, 560, 450), 50_000),
            ],
            native_count: 1,
            scale: 150,
        };
        let early = ZoneTree::at_scale(window, page.zones.iter().copied(), ZoneScale::new(150));
        let controls = vec![
            // The browser's root pane holds the page: left out.
            part(rect(131, 120, 2030, 1640), 50_033),
            part(rect(131, 120, 2030, 240), 50_033),
            part(rect(131, 180, 2030, 240), 50_021),
            part(rect(143, 186, 197, 234), 50_000),
            part(rect(179, 120, 563, 182), 50_019),
            // A second read of the page, scrolled: left out.
            part(rect(423, 300, 850, 489), 50_026),
        ];
        let late = page.with_controls(window, controls).unwrap();
        // A tab item and a toolbar are enough to recover the missing strip.
        assert_eq!(late.chain(Point { x: 900, y: 145 })[2].control, 50_018);
        assert_eq!(late.len(), early.len() + 5);
        for y in (240..1640).step_by(7) {
            for x in (131..2030).step_by(7) {
                let p = Point { x, y };
                assert_eq!(late.chain(p), early.chain(p), "at {p:?}");
            }
        }
        let back = late.chain(Point { x: 160, y: 205 });
        assert_eq!(back.last().unwrap().control, 50_000);
    }

    #[test]
    fn browser_controls_are_read_after_hovers_and_before_other_windows() {
        let (tx, jobs) = channel();
        let (done, _results) = channel();
        let job = |id, ahead| Job {
            stage: Stage::Parts,
            pointer: None,
            session: 0,
            id,
            window: rect(0, 0, 800, 600),
            wake: None,
            picture: None,
            ahead,
        };
        let mut queued = None;
        let mut ahead = VecDeque::from([job(2, true)]);
        queue_browser(&mut ahead, &job(1, false));
        tx.send(job(3, false)).unwrap();
        let mut order = Vec::new();
        for _ in 0..3 {
            let next = next_parts_job(&jobs, &done, &mut queued, &mut ahead).unwrap();
            order.push((next.id, next.stage));
        }
        assert_eq!(
            order,
            [(3, Stage::Parts), (1, Stage::Browser), (2, Stage::Parts)]
        );
    }

    #[test]
    fn a_prefetched_page_stays_available_while_browser_controls_load() {
        let (children, native) = channel();
        let (parts, requests) = channel();
        let (done_tx, done) = channel();
        let mut source = ZoneSource {
            children,
            parts,
            done,
            session: Arc::new(AtomicU64::new(0)),
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        };
        source.begin_session(Arc::new(|| {}));
        let window = rect(0, 0, 1200, 900);
        let interior = rect(64, 144, 1136, 836);
        let card = Zone {
            rect: rect(160, 190, 450, 320),
            kind: ZoneKind::Part,
            control: 50_026,
            depth: 1,
            raw_depth: 0,
        };
        source.prefetch(77, window);
        let ahead = requests.try_recv().unwrap();
        let body = Point { x: 200, y: 210 };
        source.request_at(77, window, body);
        assert_eq!(requests.try_recv().unwrap().stage, Stage::Parts);
        finish(
            &done_tx,
            &ahead,
            Stage::Parts,
            Outcome::Page(ZoneTree::new(window, [card]), interior),
        );
        assert!(source.poll());
        assert_eq!(source.request_at(77, window, body), Some(interior));
        assert!(requests.try_recv().is_err());
        for _ in 0..2 {
            assert_eq!(
                source.request_at(77, window, Point { x: 200, y: 130 }),
                None
            );
        }
        assert!(requests.try_recv().is_err(), "already loading the browser");
        finish(
            &done_tx,
            &native.try_recv().unwrap(),
            Stage::Children,
            Outcome::Tree(ZoneTree::new(window, [])),
        );
        source.poll();
        assert_eq!(
            source.get(77).unwrap().chain(body).last().unwrap().rect,
            card.rect
        );
        let tab = Zone {
            rect: rect(0, 0, 150, 40),
            control: 50_019,
            ..card
        };
        // The 64 DIP approach is still a fallback if the first fetch fails.
        finish(&done_tx, &ahead, Stage::Browser, Outcome::Later);
        source.poll();
        source.request_at(77, window, Point { x: 200, y: 130 });
        let browser = requests.try_recv().unwrap();
        assert_eq!(browser.stage, Stage::Browser);
        let page = BrowserPage {
            bounds: rect(0, 80, 1200, 900),
            zones: vec![card],
            native_count: 0,
            scale: 100,
        };
        let moved = Zone {
            rect: rect(180, 195, 470, 325),
            ..card
        };
        let tree = page.with_controls(window, vec![tab, moved]).unwrap();
        assert_eq!(tree.chain(body).last().unwrap().rect, card.rect);
        finish(&done_tx, &browser, Stage::Browser, Outcome::Tree(tree));
        assert!(source.poll());
        assert_eq!(source.get(77).unwrap().len(), 3);
        assert_eq!(
            source
                .get(77)
                .unwrap()
                .chain(Point { x: 70, y: 20 })
                .last()
                .unwrap()
                .rect,
            tab.rect
        );
        assert_eq!(source.request_at(77, window, body), None);
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn a_full_browser_toolbar_does_not_count_as_page_content() {
        let w = rect(0, 0, 1800, 1200);
        let mut parts: Vec<_> = (0..30)
            .map(|i| Zone {
                rect: rect(i * 50, 40, i * 50 + 48, 88),
                kind: ZoneKind::Part,
                control: 50_000,
                depth: 2,
                raw_depth: 0,
            })
            .collect();
        parts.push(Zone {
            rect: rect(0, 110, 1800, 1200),
            kind: ZoneKind::Child,
            control: 0,
            depth: 1,
            raw_depth: 0,
        });
        assert!(sparse(&ZoneTree::new(w, parts.iter().copied())));
        parts.push(Zone {
            rect: rect(40, 200, 800, 400),
            kind: ZoneKind::Part,
            control: 50_007,
            depth: 3,
            raw_depth: 0,
        });
        assert!(!sparse(&ZoneTree::new(w, parts)));
    }

    #[test]
    fn a_short_browser_with_only_chrome_and_a_document_still_needs_page_parts() {
        // A 120 px header in a 720 px window exceeds the top eighth.
        // Neither the header nor the empty page is evidence of page content.
        let w = rect(-1200, 0, 0, 720);
        let page = rect(-1200, 120, 0, 720);
        let part = |rect, control| Zone {
            rect,
            control,
            depth: 1,
            raw_depth: 0,
            kind: ZoneKind::Part,
        };
        let mut native = vec![
            part(rect(-1200, 0, 0, 120), 50_040),
            part(rect(-1200, 60, 0, 120), 50_021),
            part(rect(-1190, 66, -1142, 114), 50_000),
            part(page, 50_030),
        ];
        assert!(sparse(&ZoneTree::new(w, native.iter().copied())));
        let job = PanelJob {
            grid: Arc::new(LumaGrid {
                size: w.size(),
                luma: (0..1200 * 720)
                    .map(|p| if p % 1200 < 300 { 24 } else { 28 })
                    .collect(),
            }),
            bounds: w,
            above: vec![],
            native: Arc::from(native.as_slice()),
            cards: Vec::new(),
        };
        let Outcome::Tree(tree) = job.detect(w, 100) else {
            panic!("no panels")
        };
        let inside = tree.chain(Point { x: -1100, y: 300 });
        assert_eq!(inside[1].rect, page);
        assert_eq!(inside[2].rect, rect(-1200, 120, -900, 720));
        native.push(part(rect(-1160, 150, -850, 330), 50_026));
        assert!(!sparse(&ZoneTree::new(w, native)));
    }

    #[test]
    fn a_late_panel_pass_cannot_replace_the_loaded_chromium_controls() {
        let (children, _jobs) = channel();
        let (parts, requests) = channel();
        let (done_tx, done) = channel();
        let mut source = ZoneSource {
            children,
            parts,
            done,
            session: Arc::new(AtomicU64::new(0)),
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        };
        source.begin_session(Arc::new(|| {}));
        let bounds = rect(0, 0, 800, 600);
        source.request(77, bounds, true);
        let job = requests.recv().unwrap();
        let editor = Zone {
            rect: rect(160, 60, 780, 550),
            kind: ZoneKind::Part,
            control: 50_004,
            depth: 1,
            raw_depth: 0,
        };
        let inferred = Zone {
            rect: rect(180, 0, 800, 600),
            control: 50_033,
            ..editor
        };
        finish(
            &done_tx,
            &job,
            Stage::Parts,
            Outcome::Tree(ZoneTree::new(bounds, [editor])),
        );
        finish(
            &done_tx,
            &job,
            Stage::Panels,
            Outcome::Tree(ZoneTree::new(bounds, [inferred])),
        );
        source.poll();
        assert_eq!(source.get(77).unwrap().zones().nth(1), Some(editor));
    }

    #[test]
    fn client_surface_cannot_hide_its_inferred_panes() {
        let window = rect(0, 0, 800, 600);
        let surface = rect(0, 40, 800, 600);
        let job = PanelJob {
            grid: Arc::new(LumaGrid {
                size: window.size(),
                luma: (0..800 * 600)
                    .map(|p| if p % 800 < 200 { 24 } else { 28 })
                    .collect(),
            }),
            bounds: window,
            above: vec![],
            native: Arc::from([Zone {
                rect: surface,
                kind: ZoneKind::Child,
                depth: 1,
                raw_depth: 0,
                control: 0,
            }]),
            cards: Vec::new(),
        };
        let Outcome::Tree(tree) = job.detect(window, 100) else {
            panic!("no panels")
        };
        let chain = tree.chain(Point { x: 25, y: 200 });
        assert_eq!(chain[1].rect, surface);
        assert_eq!(chain[2].rect, rect(0, 40, 200, 600));
    }

    #[test]
    fn sparse_window_gets_one_panel_pass_after_both_native_sources_finish() {
        let (children, jobs) = channel();
        let (parts, requests) = channel();
        let (done_tx, done) = channel();
        let mut source = ZoneSource {
            children,
            parts,
            done,
            session: Arc::new(AtomicU64::new(0)),
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        };
        source.begin_session(Arc::new(|| {}));
        let bounds = rect(0, 0, 800, 600);
        source.request(77, bounds, true);
        let job = jobs.recv().unwrap();
        let part = requests.recv().unwrap();
        let button = Zone {
            rect: rect(700, 0, 800, 36),
            kind: ZoneKind::Part,
            control: 50_000,
            depth: 1,
            raw_depth: 0,
        };
        finish(
            &done_tx,
            &part,
            Stage::Parts,
            Outcome::Tree(ZoneTree::new(bounds, [button])),
        );
        source.poll();
        assert!(!source.needs_panels(77));
        finish(
            &done_tx,
            &job,
            Stage::Children,
            Outcome::Tree(ZoneTree::new(bounds, [])),
        );
        source.poll();
        assert!(source.needs_panels(77));
        let grid = Arc::new(LumaGrid {
            size: bounds.size(),
            luma: (0..800 * 600)
                .map(|p| if p % 800 < 200 { 24 } else { 28 })
                .collect(),
        });
        for _ in 0..2 {
            source.request_panels(77, bounds, &grid, &[]);
        }
        assert!(!source.needs_panels(77));
        let job = jobs.recv().unwrap();
        assert!(jobs.try_recv().is_err());
        let outcome = job.picture.as_ref().unwrap().detect(bounds, 100);
        finish(&done_tx, &job, Stage::Panels, outcome);
        assert!(source.poll());
        let tree = source.get(77).unwrap();
        assert_eq!(
            tree.chain(Point { x: 25, y: 200 })[1].rect,
            rect(0, 0, 200, 600)
        );
        assert_eq!(
            tree.chain(Point { x: 750, y: 20 }).last().unwrap().rect,
            button.rect
        );
        assert!(!source.needs_panels(77));
        assert!(!source.pending(77));
        assert!(!sparse(tree));
    }

    const X: i32 = 120;
    const Y: i32 = 140;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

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

    fn expected_children() -> Vec<Rect> {
        let mut want = vec![
            at(10, 10, 100, 30),
            at(10, 50, 200, 24),
            at(380, 280, 20, 20),
            at(220, 100, 150, 100),
            at(230, 110, 60, 40),
            at(340, 180, 30, 20),
        ];
        want.sort_by_key(|r| (r.left, r.top));
        want
    }

    /// Answers this thread's window messages until `f` has a value.
    fn pump_until<T>(mut f: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut msg = MSG::default();
            // SAFETY: this thread's own message queue.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < deadline, "no answer");
            // SAFETY: waits for this thread's next message, at most 5 ms (a sleep would hold
            // every message a UI Automation proxy sends for a timer tick).
            unsafe { MsgWaitForMultipleObjects(None, false, 5, QS_ALLINPUT) };
        }
    }

    #[test]
    fn zones_child_windows_and_ui_automation_parts_of_a_test_window() {
        snip_win::set_dpi_awareness().unwrap();
        let window = TestWindow::new();
        let bounds = at(0, 0, 400, 300);
        assert_eq!(top_level_bounds(window.hwnd), Some(bounds));

        let start = Instant::now();
        let children = child_zones(window.hwnd);
        let first = start.elapsed();
        let start = Instant::now();
        for _ in 0..10 {
            child_zones(window.hwnd);
        }
        let warm = start.elapsed() / 10;
        let mut got: Vec<Rect> = children.iter().map(|z| z.rect).collect();
        got.sort_by_key(|r| (r.left, r.top));
        assert_eq!(got, expected_children());
        assert!(children.iter().all(|z| z.kind == ZoneKind::Child));

        // One UI Automation snapshot from a thread of its own, while this thread answers the
        // controls' messages. The first one loads Windows' proxies and may miss the deadline.
        let id = window.hwnd.0 as usize;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            snip_win::with_mta(|| {
                let client = crate::uia::Client::new().unwrap();
                let hwnd = HWND(id as *mut core::ffi::c_void);
                let mut runs = Vec::new();
                for _ in 0..3 {
                    let start = Instant::now();
                    let parts = client.snapshot(
                        hwnd,
                        bounds,
                        &[],
                        100,
                        View::Controls,
                        start + crate::uia::DEADLINE,
                    );
                    runs.push((start.elapsed(), parts));
                }
                let _ = tx.send(runs);
            });
        });
        let runs = pump_until(|| rx.try_recv().ok());
        let times: Vec<Duration> = runs.iter().map(|r| r.0).collect();
        let parts = runs
            .into_iter()
            .rev()
            .find_map(|r| r.1)
            .expect("a snapshot within the deadline");
        let rects: Vec<Rect> = parts.iter().map(|z| z.rect).collect();
        for want in [
            at(10, 10, 100, 30),
            at(10, 50, 200, 24),
            at(230, 110, 60, 40),
            at(340, 180, 30, 20),
        ] {
            assert!(rects.contains(&want), "{want:?} not in {rects:?}");
        }
        assert!(
            !rects.contains(&at(340, 180, 60, 40)),
            "button overflowing its parent panel must be clipped to the panel"
        );
        assert!(rects.iter().all(|r| r.intersect(&bounds) == Some(*r)));

        let many: Vec<Zone> = (0..4000)
            .map(|i| Zone {
                rect: at((i % 80) * 5, (i / 80) * 6, 4 + i % 3, 5),
                kind: ZoneKind::Part,
                depth: 2,
                raw_depth: 0,
                control: 0,
            })
            .collect();
        let start = Instant::now();
        let tree = ZoneTree::new(bounds, many);
        let build = start.elapsed();
        println!(
            "child_zones: first {first:?}, warm {warm:?} ({} zones); UIA snapshots {times:?} \
             ({} parts); ZoneTree of 4000 parts {build:?} ({} nodes)",
            children.len(),
            parts.len(),
            tree.len()
        );
    }

    #[test]
    fn zone_parts_put_off_for_a_newer_request_wake_the_overlay_and_are_asked_again() {
        // A source with no workers: the test plays the parts worker.
        let (children, _children_jobs) = channel();
        let (parts, parts_jobs) = channel();
        let (done_tx, done) = channel();
        let mut source = ZoneSource {
            children,
            parts,
            done,
            session: Arc::new(AtomicU64::new(0)),
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        };
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        source.begin_session(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        let (a, b) = (rect(0, 0, 400, 300), rect(500, 0, 900, 300));
        // The pointer crosses window 1 to window 2: the worker puts 1 off for 2, and 2 has
        // no parts.
        source.request(1, a, true);
        source.request(2, b, true);
        let job_a = parts_jobs.try_recv().unwrap();
        let job_b = parts_jobs.try_recv().unwrap();
        assert!(finish(&done_tx, &job_a, Stage::Parts, Outcome::Later));
        assert!(finish(&done_tx, &job_b, Stage::Parts, Outcome::Nothing));
        assert_eq!(
            wakes.load(Ordering::Relaxed),
            2,
            "every outcome wakes the overlay"
        );
        assert!(source.poll(), "the overlay hit tests again");
        // Back on window 1 (or still there): it is asked again.
        source.request(1, a, true);
        assert_eq!(parts_jobs.try_recv().map(|j| j.id).ok(), Some(1));
        source.request(2, b, true);
        assert!(parts_jobs.try_recv().is_err(), "window 2 is done");
    }

    #[test]
    fn a_superseded_hover_cannot_undo_a_completed_prefetch() {
        let (mut source, children, done) = source_without_workers();
        let (parts, jobs) = channel();
        source.parts = parts;
        source.begin_session(Arc::new(|| {}));
        let w = rect(0, 0, 800, 600);
        source.prefetch(1, w);
        let prefetch = jobs.try_recv().unwrap();
        // The pointer crosses this window while its prefetch is in progress.
        source.request(1, w, true);
        source.request(2, w, true);
        let child = children.try_recv().unwrap();
        finish(
            &done,
            &child,
            Stage::Children,
            Outcome::Tree(ZoneTree::new(w, [])),
        );
        finish(
            &done,
            &prefetch,
            Stage::Parts,
            Outcome::Tree(ZoneTree::new(w, [])),
        );
        let next = next_parts_job(&jobs, &done, &mut None, &mut VecDeque::new()).unwrap();
        assert_eq!(next.id, 2);
        source.poll();
        source.request(1, w, true);
        // The worker has marked 1 taken. It will never answer a duplicate request.
        assert!(jobs.try_recv().is_err());
        assert!(!source.pending(1));
        assert!(source.needs_panels(1));
    }

    #[test]
    fn windows_asked_for_ahead_wait_behind_every_request_and_a_request_takes_one_at_once() {
        // A source with no workers: the test takes the parts worker's jobs.
        let (children, _children_jobs) = channel();
        let (parts, parts_jobs) = channel();
        let (done_tx, done) = channel();
        let mut source = ZoneSource {
            children,
            parts,
            done,
            session: Arc::new(AtomicU64::new(0)),
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        };
        source.begin_session(Arc::new(|| {}));
        let (a, b, c) = (
            rect(0, 0, 400, 300),
            rect(500, 0, 900, 300),
            rect(0, 400, 400, 700),
        );
        source.prefetch(1, a);
        source.prefetch(2, b);
        source.prefetch(2, b);
        // The pointer reaches window 2 while it waits ahead: asked again, as a request (once),
        // then crosses on to window 3.
        source.request(2, b, true);
        source.request(2, b, true);
        source.request(3, c, true);
        source.prefetch(3, c);
        let (mut queued, mut ahead) = (None, VecDeque::new());
        let mut next = || {
            next_parts_job(&parts_jobs, &done_tx, &mut queued, &mut ahead).map(|j| (j.id, j.ahead))
        };
        // Of the requests only the newest, 2's put off for it; then the windows ahead in order.
        assert_eq!(next(), Some((3, false)));
        assert!(matches!(
            source.done.try_recv(),
            Ok(Done {
                id: 2,
                outcome: Outcome::Later,
                ..
            })
        ));
        assert_eq!(next(), Some((1, true)));
        assert_eq!(next(), Some((2, true)));
        assert!(parts_jobs.try_recv().is_err(), "nothing more was asked");
    }

    /// The session's trees stay when it ends and go when the next begins.
    #[test]
    fn zone_trees_go_when_the_next_session_begins_not_when_one_ends() {
        let (children, children_jobs) = channel();
        let (parts, _parts_jobs) = channel();
        let (_done_tx, done) = channel();
        let mut source = ZoneSource {
            children,
            parts,
            done,
            session: Arc::new(AtomicU64::new(0)),
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        };
        source.begin_session(Arc::new(|| {}));
        let a = rect(0, 0, 400, 300);
        // The window's own zone at once; its child windows asked for.
        source.request(1, a, false);
        assert!(source.get(1).is_some());
        assert_eq!(children_jobs.try_recv().map(|j| j.id).ok(), Some(1));
        source.end_session();
        assert!(source.get(1).is_some(), "freed only when the next begins");
        source.begin_session(Arc::new(|| {}));
        assert!(source.get(1).is_none(), "nothing of the last session");
        // Asked again in the new session.
        source.request(1, a, false);
        assert_eq!(children_jobs.try_recv().map(|j| j.id).ok(), Some(1));
    }

    /// A source with no workers: the test takes the jobs and sends what they came to.
    fn source_without_workers() -> (ZoneSource, Receiver<Job>, Sender<Done>) {
        let (children, children_jobs) = channel();
        let (parts, _parts_jobs) = channel();
        let (done_tx, done) = channel();
        let source = ZoneSource {
            children,
            parts,
            done,
            session: Arc::new(AtomicU64::new(0)),
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        };
        (source, children_jobs, done_tx)
    }

    /// The window list a worker made for `job`: one window, `id`.
    fn listed(job: &Job, id: u64) -> Done {
        Done {
            session: job.session,
            id: 0,
            window: Rect::default(),
            stage: Stage::Windows,
            outcome: Outcome::Windows(
                vec![WindowInfo {
                    id,
                    bounds: rect(0, 0, 400, 300),
                    title: String::new(),
                }],
                Vec::new(),
            ),
            panel_native: None,
        }
    }

    fn listed_ids(source: &ZoneSource) -> Option<Vec<u64>> {
        source
            .windows()
            .map(|list| list.iter().map(|w| w.id).collect())
    }

    /// Asked at the key press, the window list is the session's from its start: a menu
    /// open then is in it, though it closes as the overlay takes the foreground.
    #[test]
    fn windows_listed_at_the_key_press_are_the_session_s_from_its_start() {
        let (mut source, jobs, done) = source_without_workers();
        // An earlier session's list is not this one's.
        source.begin_session(Arc::new(|| {}));
        source.request_windows();
        done.send(listed(&jobs.try_recv().unwrap(), 1)).unwrap();
        assert!(source.poll());
        source.end_session();

        source.windows_ahead();
        assert_eq!(listed_ids(&source), None, "the last session's list is gone");
        let job = jobs.try_recv().expect("asked at the key press");
        assert_eq!(job.stage, Stage::Windows);
        // The worker lists (window 7, a menu) while the screen is frozen, before the
        // overlay shows.
        done.send(listed(&job, 7)).unwrap();
        source.begin_session(Arc::new(|| {}));
        assert_eq!(listed_ids(&source), Some(vec![7]), "there with no poll");
        // Not listed again once the overlay is up, when the menu has closed.
        source.request_windows();
        assert!(jobs.try_recv().is_err());
        // A request works in that session: its job is the session's.
        source.request(7, rect(0, 0, 400, 300), false);
        assert_eq!(jobs.try_recv().unwrap().session, job.session);
    }

    #[test]
    fn a_late_window_list_needs_only_a_wake_after_the_worker_sends_it() {
        let (mut source, jobs, done) = source_without_workers();
        source.windows_ahead();
        let early = jobs.try_recv().unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&wakes);
        source.begin_session(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }));
        source.request_windows();
        source.request_windows();
        let follow = jobs.try_recv().unwrap();
        assert_eq!(follow.stage, Stage::Wake);
        assert!(jobs.try_recv().is_err());
        done.send(listed(&early, 7)).unwrap();
        let (tx, rx) = channel();
        tx.send(follow).unwrap();
        drop(tx);
        children_worker(&rx, &done, &source.session);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(source.poll());
        assert_eq!(listed_ids(&source), Some(vec![7]));
    }

    #[test]
    fn polling_before_the_first_frame_keeps_the_key_press_list() {
        let (mut source, jobs, done) = source_without_workers();
        source.windows_ahead();
        let early = jobs.try_recv().unwrap();
        done.send(listed(&early, 7)).unwrap();
        // A wake left in the message queue can drain the result before begin_session.
        assert!(source.poll());
        source.begin_session(Arc::new(|| {}));
        source.request_windows();
        assert_eq!(listed_ids(&source), Some(vec![7]));
        assert!(jobs.try_recv().is_err());
    }

    /// Even a duplicate delivery cannot replace the list made at the key press.
    #[test]
    fn a_window_list_of_the_key_press_that_comes_late_stands_over_a_later_one() {
        let (mut source, jobs, done) = source_without_workers();
        source.windows_ahead();
        let early = jobs.try_recv().unwrap();
        source.begin_session(Arc::new(|| {}));
        assert_eq!(listed_ids(&source), None);
        source.request_windows();
        let late = jobs.try_recv().expect("asked for a wake");
        assert!(late.wake.is_some());
        assert_eq!(late.session, early.session);
        // Simulate a later list which has lost the menu.
        done.send(listed(&early, 7)).unwrap();
        done.send(listed(&late, 8)).unwrap();
        assert!(source.poll());
        assert_eq!(listed_ids(&source), Some(vec![7]));
    }

    /// A key press whose capture never opens an overlay (an instant game recording, a
    /// failed freeze) leaves its list to no later session, even one that asks for none.
    #[test]
    fn a_window_list_asked_ahead_and_dropped_reaches_no_later_session() {
        let (mut source, jobs, done) = source_without_workers();
        source.windows_ahead();
        let stale = jobs.try_recv().unwrap();
        source.drop_ahead();
        done.send(listed(&stale, 1)).unwrap();
        source.begin_session(Arc::new(|| {}));
        assert_eq!(
            listed_ids(&source),
            None,
            "the dropped list is not this session's"
        );
        source.request_windows();
        let job = jobs
            .try_recv()
            .expect("the session lists the windows itself");
        assert_eq!(job.stage, Stage::Windows);
        assert_ne!(job.session, stale.session);
    }

    /// A key press that opens no overlay leaves nothing behind, and one during an open
    /// session changes nothing.
    #[test]
    fn a_window_list_asked_ahead_never_reaches_another_session() {
        let (mut source, jobs, done) = source_without_workers();
        // Asked, then no overlay; asked again for the capture that does open.
        source.windows_ahead();
        let stale = jobs.try_recv().unwrap();
        source.windows_ahead();
        let fresh = jobs.try_recv().unwrap();
        assert_ne!(stale.session, fresh.session);
        done.send(listed(&stale, 1)).unwrap();
        done.send(listed(&fresh, 2)).unwrap();
        source.begin_session(Arc::new(|| {}));
        assert_eq!(listed_ids(&source), Some(vec![2]));
        // During the session: nothing is asked, and its jobs stay valid.
        source.windows_ahead();
        assert!(jobs.try_recv().is_err());
        source.request(2, rect(0, 0, 400, 300), false);
        assert_eq!(jobs.try_recv().unwrap().session, fresh.session);
        // The next session without a key press's list starts empty and asks as before.
        source.end_session();
        source.begin_session(Arc::new(|| {}));
        assert_eq!(listed_ids(&source), None);
        source.request_windows();
        let job = jobs.try_recv().unwrap();
        assert_ne!(job.session, fresh.session);
        done.send(listed(&job, 3)).unwrap();
        assert!(source.poll());
        assert_eq!(listed_ids(&source), Some(vec![3]));
    }

    /// Start's host spans the work area with no UI Automation parts: out of reach until
    /// the cards it shows are found in the frozen picture. Start and its phone panel are
    /// then one zone, each card a zone in it. With no card found it stays out of reach,
    /// and the window behind is hit as without it. Until the cards are looked for, nothing
    /// may light in its box; once they are, either way, the overlay hit tests again.
    #[test]
    fn a_spanning_band_window_is_its_cards_or_out_of_reach() {
        let screen = rect(0, 0, 1600, 1000);
        let card = rect(600, 400, 1000, 980);
        let phone = rect(1006, 400, 1200, 980);
        let hit = |source: &ZoneSource, x, y| {
            let list = source.windows().unwrap();
            list.iter()
                .find(|w| w.bounds.contains(Point { x, y }))
                .map(|w| w.id)
        };
        for (shown, want) in [(true, 5), (false, 7)] {
            let (mut source, jobs, done) = source_without_workers();
            source.windows_ahead();
            let job = jobs.try_recv().unwrap();
            let list = vec![
                WindowInfo {
                    id: 5,
                    bounds: rect(0, 0, 0, 0),
                    title: "Start".into(),
                },
                WindowInfo {
                    id: 7,
                    bounds: screen,
                    title: String::new(),
                },
            ];
            done.send(Done {
                session: job.session,
                id: 0,
                window: Rect::default(),
                stage: Stage::Windows,
                outcome: Outcome::Windows(list, vec![(5, screen)]),
                panel_native: None,
            })
            .unwrap();
            source.begin_session(Arc::new(|| {}));
            assert_eq!(
                hit(&source, 800, 700),
                Some(7),
                "out of reach before its card"
            );
            assert!(source.needs_cards());
            assert!(source.card_pending_at(Point { x: 800, y: 700 }));
            let luma = (0..1600 * 1000)
                .map(|i| {
                    let p = Point {
                        x: i % 1600,
                        y: i / 1600,
                    };
                    // Rounded as the shell's cards are, so the gap between them is clear.
                    let rounded = |c: Rect| {
                        let dx = p.x - p.x.clamp(c.left + 10, c.right - 11);
                        let dy = p.y - p.y.clamp(c.top + 10, c.bottom - 11);
                        c.contains(p) && dx * dx + dy * dy <= 100
                    };
                    if shown && (rounded(card) || rounded(phone)) {
                        45
                    } else {
                        30
                    }
                })
                .collect();
            let grid = Arc::new(LumaGrid {
                size: screen.size(),
                luma,
            });
            source.request_cards(screen, &grid);
            assert!(!source.needs_cards(), "asked once");
            let (tx, rx) = channel();
            tx.send(jobs.try_recv().unwrap()).unwrap();
            drop(tx);
            children_worker(&rx, &done, &source.session);
            assert!(source.card_pending_at(Point { x: 800, y: 700 }));
            assert!(source.poll());
            assert!(!source.card_pending_at(Point { x: 800, y: 700 }));
            assert_eq!(hit(&source, 800, 700), Some(want));
            assert_eq!(hit(&source, 100, 100), Some(7));
            assert!(!source.needs_panels(5));
            if shown {
                let pair = card.union(&phone);
                let start = source.windows().unwrap()[0].bounds;
                assert_eq!(start, pair);
                // Asked for, it is the pair with its two cards, and nothing is queued.
                source.request(5, pair, true);
                assert!(jobs.try_recv().is_err());
                let tree = source.get(5).unwrap();
                let zones: Vec<Rect> = tree.zones().map(|z| z.rect).collect();
                assert_eq!(zones, [pair, card, phone]);
            }
        }
    }

    /// The idle trim frees the last session's trees, and leaves an open session's alone.
    #[test]
    fn zone_trees_go_on_the_idle_trim_but_not_during_a_session() {
        let (children, _children_jobs) = channel();
        let (parts, _parts_jobs) = channel();
        let (_done_tx, done) = channel();
        let mut source = ZoneSource {
            children,
            parts,
            done,
            session: Arc::new(AtomicU64::new(0)),
            wake: None,
            cache: IdMap::default(),
            windows: None,
            windows_asked: false,
            desktop: RefCell::default(),
            ahead: None,
            cards: Vec::new(),
            cards_state: State::NotAsked,
        };
        source.begin_session(Arc::new(|| {}));
        let a = rect(0, 0, 400, 300);
        source.request(1, a, false);
        source.trim_idle();
        assert!(source.get(1).is_some(), "kept while the session is open");
        source.end_session();
        source.trim_idle();
        assert!(source.get(1).is_none(), "freed by the idle trim");
        assert_eq!(source.cache.capacity(), 0, "its memory given back");
    }

    #[test]
    fn zone_source_gives_the_window_at_once_then_its_child_windows_and_no_parts_of_its_own() {
        snip_win::set_dpi_awareness().unwrap();
        let window = TestWindow::new();
        let bounds = at(0, 0, 400, 300);
        let id = window.hwnd.0 as usize as u64;
        let mut source = ZoneSource::start().unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        source.begin_session(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        assert!(source.get(id).is_none());
        source.request(id, bounds, true);
        assert_eq!(
            source.get(id).map(ZoneTree::len),
            Some(1),
            "the window at once"
        );
        pump_until(|| {
            source.poll();
            (!source.pending(id)).then_some(())
        });
        let tree = source.get(id).unwrap();
        let chain = tree.chain(Point {
            x: X + 240,
            y: Y + 115,
        });
        let rects: Vec<Rect> = chain.iter().map(|z| z.rect).collect();
        assert_eq!(
            rects,
            vec![bounds, at(220, 100, 150, 100), at(230, 110, 60, 40)]
        );
        // Facet's own windows get no UI Automation parts.
        assert!(chain.iter().all(|z| z.kind != ZoneKind::Part));
        assert!(wakes.load(Ordering::Relaxed) >= 1);

        // The top-level windows, listed on the worker, once a session.
        source.request_windows();
        pump_until(|| {
            source.poll();
            source.windows().map(<[WindowInfo]>::len)
        });

        // Gone by the next session.
        source.end_session();
        source.begin_session(Arc::new(|| {}));
        assert!(source.get(id).is_none());
        assert!(source.windows().is_none());
    }
}
