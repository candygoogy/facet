//! Zones for Rectangle mode: the child windows and the UI Automation parts of a top-level
//! window, gathered off the overlay's thread.
//!
//! [`ZoneSource`] is what the overlay calls on every hover frame: [`ZoneSource::request`]
//! only queues work, [`ZoneSource::poll`] takes in what the workers finished and
//! [`ZoneSource::get`] returns the best tree so far. Top-level enumeration and popup narrowing have separate queues. One worker
//! lists child windows (well under a millisecond), another owns COM and one UI Automation
//! client and takes one snapshot of the window at a time, so a slow application never holds
//! up child windows of the next one. Windows asked for ahead ([`ZoneSource::prefetch`])
//! wait behind every hover's request.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect, WindowInfo, Zone, ZoneKind, ZoneScale, ZoneTree};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, FindWindowExW, GWL_STYLE, GetClassNameW, GetParent, GetSystemMetrics,
    GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, SM_CMONITORS,
    WS_VISIBLE,
};
use windows::core::{BOOL, w};

use crate::LumaGrid;
use crate::uia::{ReadError, Snapshot, View};
use crate::windows::{
    WindowFrame, WindowFrames, frame_bounds, is_cloaked, is_shell_desktop, virtual_screen_bounds,
};
use crate::zone_progress::{Progress, Reads, ZoneReport};

/// The smallest child window offered, in pixels on each side.
const MIN_CHILD_PX: u32 = 8;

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

/// Skip closed windows and Facet's own windows.
fn skip_window(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out pointer.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    thread == 0 || pid == std::process::id()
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

fn same_frame(expected: WindowFrame, current: Option<WindowFrame>) -> bool {
    expected.thread != 0 && current == Some(expected)
}

fn still_at(id: u64, expected: WindowFrame) -> bool {
    let h = hwnd_of(id);
    same_frame(
        expected,
        window_rect(h).map(|raw| WindowFrame::read(h, raw)),
    )
}

struct Job {
    frame: Option<WindowFrame>,
    reads: Arc<Reads>,
    stage: Stage,
    /// Where this hover needs parts. Prefetch has no pointer yet.
    pointer: Option<Point>,
    session: u64,
    id: u64,
    window: Rect,
    wake: Option<Wake>,
    picture: Option<PanelJob>,
    recompose: Option<Box<PanelLayout>>,
    /// Asked for ahead ([`ZoneSource::prefetch`]): taken only while no other request waits.
    ahead: bool,
}

impl Job {
    fn current(&self) -> bool {
        if let Some(frame) = self.frame {
            return still_at(self.id, frame);
        }
        // A caller can supply its own list (e.g. Window mode). Without
        // an original owner, require the visible frame to match, allowing
        // only the clear margin of an already narrowed popup.
        let hwnd = hwnd_of(self.id);
        let Some(raw) = window_rect(hwnd) else {
            return false;
        };
        let visible = frame_bounds(hwnd, raw);
        visible == self.window
            || (visible.intersect(&self.window) == Some(self.window)
                && crate::windows::may_be_clear_margin(hwnd, raw, visible))
    }
}

// Keep the worker's decision with the snapshot, including across late
// replies. Windows already eligible for picture detection keep the same
// placement and label merging as before.
#[derive(Clone, Default)]
struct PanelNative {
    zones: Arc<[Zone]>,
    original: Option<Arc<ZoneTree>>,
}

impl PanelNative {
    fn from_tree(tree: &ZoneTree) -> Option<Self> {
        let window = tree.window();
        let original = if sparse_interior(tree, true) {
            // A picture or text box as large as the window, merged into its zone, is what
            // the window shows: nothing to cut up. A page that size with nothing in it yet
            // is a web view still bringing up its accessibility, which the picture covers.
            if window.shows_content() && window.control != 50_030 {
                return None;
            }
            None
        } else {
            native_targets(window.rect, window.shows_content(), tree.zones().skip(1))?;
            // Keep the worker's immutable tree only for the new fallback.
            // A flat list cannot encode every native parent and stacking rule.
            Some(Arc::new(tree.clone()))
        };
        Some(Self {
            zones: tree.zones().skip(1).collect(),
            original,
        })
    }
}

struct PanelJob {
    grid: Arc<LumaGrid>,
    bounds: Rect,
    above: Vec<Rect>,
    native: PanelNative,
    /// For [`Stage::Cards`]: the shell band windows, each by id with its box.
    cards: Vec<(u64, Rect)>,
}

// A cut extending outside an inset document becomes its sibling and
// loses hit tests to it. Use the same limits for initial and late controls.
fn panel_client(window: Rect, native: impl Iterator<Item = Zone>) -> Rect {
    native
        .filter(|z| fills_client(window, z.rect) || page_surface(window, z))
        .fold(window, |r, z| r.intersect(&z.rect).unwrap_or(r))
}

impl PanelJob {
    fn detect(&self, window: Rect, placement: impl Into<Placement>) -> Outcome {
        let placement = placement.into();
        let scale = placement.scale;
        let client = panel_client(window, self.native.zones.iter().copied());
        let panes = crate::panels::panels(&self.grid, self.bounds, client, scale, &self.above);
        if panes.is_empty() {
            return Outcome::Nothing;
        }
        Box::new(PanelLayout {
            panes,
            native: self.native.clone(),
            placement,
        })
        .place(window)
    }
}

/// Keep only geometry after the one pixel pass. A late toolbar can change
/// placement, but does not require the grid or a second detection pass.
struct PanelLayout {
    panes: Vec<Zone>,
    native: PanelNative,
    placement: Placement,
}

impl PanelLayout {
    fn place(self: Box<Self>, window: Rect) -> Outcome {
        // Keep the original cuts for late replies. Discard button interiors
        // from the snap targets as well as deferring to native hits on hover.
        let client = panel_client(window, self.native.zones.iter().copied());
        let panes: Vec<_> = self
            .panes
            .iter()
            .filter_map(|&pane| {
                let rect = pane.rect.intersect(&client)?;
                if self.native.original.is_some()
                    && self.native.zones.iter().any(|z| {
                        !z.wheel_only()
                            && z.rect.intersect(&client) != Some(client)
                            && z.rect.intersect(&rect) == Some(rect)
                    })
                {
                    return None;
                }
                Some(Zone { rect, ..pane })
            })
            .collect();
        // Placement can merge levels, change depths or retain a native
        // control over a matching cut. Count only surviving picture zones,
        // giving a native pane with the very same bounds precedence.
        let key = |z: &Zone| (z.rect, z.control);
        let mut inferred: HashSet<_> = panes.iter().map(key).collect();
        for z in self.native.zones.iter() {
            inferred.remove(&key(z));
        }
        let zones = panes.iter().chain(self.native.zones.iter()).copied();
        let tree = self.placement.tree(window, zones);
        let surviving = |z: &Zone| inferred.contains(&key(z));
        let (tree, count) = if let Some(native) = &self.native.original {
            let cuts: Vec<_> = tree.zones().filter(surviving).map(|z| z.rect).collect();
            let count = cuts.len();
            (tree.with_native_hits(native.clone(), client, cuts), count)
        } else {
            let count = tree.zones().filter(surviving).count();
            (tree, count)
        };
        Outcome::Panels(tree, count, self)
    }
}

enum Outcome {
    /// The top-level windows, front to back, and the shell band windows among them, each
    /// by id with its box, to narrow to their cards ([`ZoneSource::request_cards`]).
    Windows(Vec<WindowInfo>, Vec<(u64, Rect)>, Vec<(u64, Rect)>),
    Popups(crate::Hugged),
    /// The shell windows whose cards were found, each by id with its cards, the first one
    /// first ([`crate::windows::find_cards`]).
    Cards(Vec<(u64, Vec<Rect>)>),
    /// The tree with this stage's zones.
    Tree(ZoneTree),
    /// Usable embedded controls while a failed host awaits demand.
    Partial(ZoneTree),
    /// A demand read has already scheduled the follow-up. A prefetch
    /// yielding just before this reply must not release the picture pass.
    Retrying(ZoneTree),
    /// Combined tree and the number of pixel-inferred zones that survived placement.
    Panels(ZoneTree, usize, Box<PanelLayout>),
    /// A page and the area where the browser's own controls are still far away.
    Page(ZoneTree, Rect),
    /// The window moved or was replaced during the read.
    Stale,
    /// A retry follows either a missing read or a successful root-only
    /// snapshot. Only the latter can replace earlier child bounds.
    AwaitingClient(Option<ZoneTree>),
    /// No new parts. Keep the existing native and picture fallbacks.
    Nothing,
    /// Another hover took the idle slot. Keep the first result and allow
    /// one demand read when the pointer comes back.
    RetryOnHover,
    /// Not done yet: a newer request came first, or parts could not be
    /// read in the background. Ask again when the pointer is back (or nears the controls).
    Later,
}

struct Done {
    session: u64,
    id: u64,
    window: Rect,
    stage: Stage,
    outcome: Outcome,
    /// Native input for the picture fallback and whether it includes real controls.
    panel_native: Option<(PanelNative, bool)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    NotAsked,
    AwaitingClient,
    /// The parts snapshot superseded earlier children. Keep their toolbar
    /// available until the pending retry has a chance to supply the client.
    ReplacingChildren,
    Waiting,
    Done,
}

struct Entry {
    hovered: bool,
    reads: Arc<Reads>,
    window: Rect,
    tree: ZoneTree,
    children: State,
    parts: State,
    /// The parts wait as asked for ahead: a hover's request asks again, at the front.
    parts_ahead: bool,
    retry_on_hover: bool,
    page: Option<Rect>,
    panels: State,
    /// Present while `tree` holds the result of [`Stage::Panels`].
    inferred_panels: Option<usize>,
    layout: Option<Box<PanelLayout>>,
    /// Prepared on the worker for sparse or edge-only controls.
    panel_native: Option<PanelNative>,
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
    snip_geometry::is_group(z.control) && r.width() >= 96 && r.height() >= 20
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
    tree.zones()
        .skip(1)
        .any(|z| real_part(tree.window().rect, &z))
}

fn real_part(area: Rect, zone: &Zone) -> bool {
    matches!(zone.kind, ZoneKind::Part | ZoneKind::Layer)
        && zone.control != 50_030
        && !fills_client(area, zone.rect)
}

/// Ignore title-bar controls and near-full client surfaces when deciding
/// whether an app exposes its layout. Chromium can have dozens of toolbar
/// buttons before it exposes the first page control. Worker threads only.
fn sparse(tree: &ZoneTree) -> bool {
    sparse_interior(tree, false)
}

// A toolbar or sidebar can be the only native part of a drawn workspace.
// Require separate targets spanning at least a third of one edge, all
// inside its outer quarter. This never triggers another provider read.
fn edge_controls(window: Rect, zones: impl Iterator<Item = Zone>) -> Option<Rect> {
    let vertical = |r: Rect| {
        r.right
            .abs_diff(window.left)
            .min(r.left.abs_diff(window.right))
            <= window.width() / 4
    };
    let horizontal = |r: Rect| {
        r.bottom
            .abs_diff(window.top)
            .min(r.top.abs_diff(window.bottom))
            <= window.height() / 4
    };
    let mut bounds: Option<Rect> = None;
    // Keep the common x and y intervals independently. An empty interval
    // means two targets are separate, even with a wrapper around both.
    let mut common = window;
    for z in zones {
        let r = z.rect;
        if z.wheel_only()
            || fills_client(window, r)
            || page_surface(window, &z)
            || r.bottom.abs_diff(window.top) <= window.height() / 8
            || r.top.abs_diff(window.bottom) <= window.height() / 8
        {
            continue;
        }
        let span = bounds.map_or(r, |b| b.union(&r));
        if !vertical(span) && !horizontal(span) {
            return None;
        }
        common.left = common.left.max(r.left);
        common.top = common.top.max(r.top);
        common.right = common.right.min(r.right);
        common.bottom = common.bottom.min(r.bottom);
        bounds = Some(span);
    }
    bounds.filter(|&b| {
        (vertical(b) && common.bottom <= common.top && b.height() >= window.height().div_ceil(3))
            || (horizontal(b)
                && common.right <= common.left
                && b.width() >= window.width().div_ceil(3))
    })
}

/// Which parts a whole-window read takes: the web properties only for Chromium, the
/// Groups of the taskbar's app strip without them.
fn view_of(kind: WindowKind) -> View {
    match kind {
        WindowKind::Chromium => View::Pages,
        WindowKind::Taskbar => View::Groups,
        WindowKind::Other => View::Controls,
    }
}

// Native toolbars, sidebars or panels can be the only native parts of a drawn workspace,
// wherever they sit: along one edge as before, or anywhere when they leave at least a third
// of the window free in one piece for the drawing. A client-sized Image, Edit or Document
// (a picture viewer, an editor, a page) holds the window's own content, so it opens no pass
// for targets away from the edges, also once merged into the window's own zone
// (`shows_content`). This never triggers another provider read.
fn native_targets(
    window: Rect,
    shows_content: bool,
    zones: impl Iterator<Item = Zone> + Clone,
) -> Option<Rect> {
    edge_controls(window, zones.clone()).or_else(|| {
        let content = shows_content
            || zones.clone().any(|z| {
                matches!(z.control, 50_004 | 50_006 | 50_030)
                    && (fills_client(window, z.rect) || page_surface(window, &z))
            });
        if content {
            None
        } else {
            separate_targets(window, zones)
        }
    })
}

// Separate targets anywhere that leave a free third of the window in one piece.
fn separate_targets(window: Rect, zones: impl Iterator<Item = Zone>) -> Option<Rect> {
    let mut targets: Vec<Rect> = Vec::new();
    // Keep the common x and y intervals independently. An empty interval
    // means two targets are separate, even with a wrapper around both.
    let mut common = window;
    for z in zones {
        let r = z.rect;
        if z.wheel_only()
            || fills_client(window, r)
            || page_surface(window, &z)
            || r.bottom.abs_diff(window.top) <= window.height() / 8
            || r.top.abs_diff(window.bottom) <= window.height() / 8
        {
            continue;
        }
        common.left = common.left.max(r.left);
        common.top = common.top.max(r.top);
        common.right = common.right.min(r.right);
        common.bottom = common.bottom.min(r.bottom);
        targets.push(r);
    }
    if common.right > common.left && common.bottom > common.top {
        return None;
    }
    let mut free = Vec::new();
    let fits = snip_geometry::occlude_rects(
        window,
        &targets,
        false,
        &mut snip_geometry::OccludeScratch::default(),
        &mut free,
    );
    (fits && !free.is_empty()).then(|| targets.iter().fold(targets[0], |b, r| b.union(r)))
}

// Wheel-only controls still prove that a provider answered. Ignore them
// only for the picture decision, without causing a cold-provider retry.
fn sparse_interior(tree: &ZoneTree, for_panels: bool) -> bool {
    let candidate = |z: &Zone| !for_panels || !z.wheel_only();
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
        return !has_useful_interior(tree.zones().filter(candidate).filter_map(|z| {
            let r = z.rect.intersect(&page.rect)?;
            (!fills_client(page.rect, r)).then_some((z, r))
        }));
    }
    !has_useful_interior(tree.zones().skip(1).filter(candidate).filter_map(|z| {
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
    /// A reply looked at by the settle timer still belongs at the front
    /// of the queue until the next ordinary poll.
    next_reply: Option<Done>,
    /// The current session; the workers skip jobs of an older one.
    session: Arc<AtomicU64>,
    wake: Option<Wake>,
    cache: IdMap<u64, Entry>,
    /// The top-level windows of this session, once listed.
    windows: Option<Vec<WindowInfo>>,
    frames: Arc<OnceLock<WindowFrames>>,
    windows_asked: bool,
    lists: Sender<ListRequest>,
    progress: Arc<Progress>,
    popups: Vec<(u64, Rect)>,
    waiting_cards: Option<Vec<(u64, Vec<Rect>)>>,
    last_hover: Option<u64>,
    popup_busy: Arc<std::sync::atomic::AtomicBool>,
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
    /// Starts the worker threads. The UI Automation worker joins COM's multithreaded
    /// apartment and makes its client right away.
    pub fn start() -> std::io::Result<ZoneSource> {
        let session = Arc::new(AtomicU64::new(0));
        let (done_tx, done) = channel();
        let (children_tx, children_rx) = channel::<Job>();
        let (parts_tx, parts_rx) = channel::<Job>();
        let (lists, requests) = channel();
        let (popup_tx, popups) = channel();
        let popup_busy = Arc::default();
        {
            let (done, session) = (done_tx.clone(), session.clone());
            std::thread::Builder::new()
                .name("zones-list".into())
                .spawn(move || {
                    list_worker(requests, &done, &session, &popup_tx, || {
                        crate::windows::enumerate_windows(true)
                    });
                })?;
        }
        {
            let (done, session, busy) = (done_tx.clone(), session.clone(), Arc::clone(&popup_busy));
            std::thread::Builder::new()
                .name("zones-popups".into())
                .spawn(move || {
                    snip_win::with_mta(|| {
                        let mut client = None;
                        popup_worker(popups, &done, &session, &busy, |hug, req| {
                            hug.run_on(
                                &mut client,
                                || req.session == session.load(Ordering::Relaxed),
                                &req.progress.popup,
                            )
                        });
                    });
                })?;
        }
        {
            let (done, session) = (done_tx.clone(), session.clone());
            std::thread::Builder::new()
                .name("zones-children".into())
                .spawn(move || {
                    children_worker(&children_rx, &done, &session);
                })?;
        }
        {
            let session = Arc::clone(&session);
            std::thread::Builder::new()
                .name("zones-uia".into())
                .spawn(move || {
                    snip_win::with_mta(|| {
                        let client = crate::uia::Client::new().ok();
                        let mut env = LivePartsEnv { client };
                        parts_worker_with(&mut env, &parts_rx, &done_tx, &session);
                    });
                })?;
        }
        Ok(ZoneSource {
            children: children_tx,
            parts: parts_tx,
            done,
            next_reply: None,
            session,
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
            popup_busy,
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
        self.windows_asked = ahead;
        self.desktop.get_mut().clear();
        // Install before draining. An answer racing this handover is either
        // drained here or posts a wake itself, including the second answer.
        let _ = self.progress.wake.set(wake.clone());
        self.wake = Some(wake);
        self.poll();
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
        self.next_reply = None;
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
        self.last_hover = Some(id);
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
        entry.hovered = true;
        let job = |stage: Stage, wake: &Option<Wake>| Job {
            frame: self
                .frames
                .get()
                .and_then(|frames| frames.get(&id))
                .copied(),
            reads: entry.reads.clone(),
            stage,
            pointer: p,
            session,
            id,
            window,
            wake: wake.clone(),
            recompose: None,
            picture: None,
            ahead: false,
        };
        if entry.children == State::NotAsked {
            entry.children = State::Waiting;
            if self
                .children
                .send(job(Stage::Children, &self.wake))
                .is_err()
            {
                self.progress.worker_lost.store(true, Ordering::Relaxed);
            }
        }
        let ahead = entry.parts == State::Waiting && entry.parts_ahead;
        if parts && let Some(page) = entry.page {
            if p.is_some_and(|p| page.contains(p)) {
                return Some(page);
            }
            if entry.parts != State::Waiting {
                entry.parts = State::Waiting;
                if self.parts.send(job(Stage::Browser, &self.wake)).is_err() {
                    self.progress.worker_lost.store(true, Ordering::Relaxed);
                }
            }
        } else if parts && (entry.parts == State::NotAsked || ahead || entry.retry_on_hover) {
            entry.parts = State::Waiting;
            entry.parts_ahead = false;
            entry.retry_on_hover = false;
            if self.parts.send(job(Stage::Parts, &self.wake)).is_err() {
                self.progress.worker_lost.store(true, Ordering::Relaxed);
            }
        }
        None
    }

    /// Asks ahead for the UI Automation parts (with the child windows) of top-level window
    /// `id` whose visible frame is `window`, before the pointer gets there: the worker takes
    /// it only while no [`ZoneSource::request`] waits, and a request for it then is taken at
    /// once. Does nothing for a window already asked for. Never waits.
    pub fn prefetch(&mut self, id: u64, window: Rect) {
        // A speculative tree built against the clear margin would be
        // discarded on narrowing and could occupy the parts worker meanwhile.
        if self.popups.iter().any(|(popup, _)| *popup == id) {
            return;
        }
        let entry = self.cache.entry(id).or_insert_with(|| Entry::new(window));
        if entry.window != window || entry.parts != State::NotAsked {
            return;
        }
        entry.parts = State::Waiting;
        entry.parts_ahead = true;
        if self
            .parts
            .send(Job {
                frame: self
                    .frames
                    .get()
                    .and_then(|frames| frames.get(&id))
                    .copied(),
                reads: entry.reads.clone(),
                stage: Stage::Parts,
                pointer: None,
                session: self.session.load(Ordering::Relaxed),
                id,
                window,
                wake: self.wake.clone(),
                recompose: None,
                picture: None,
                ahead: true,
            })
            .is_err()
        {
            self.progress.worker_lost.store(true, Ordering::Relaxed);
        }
    }

    /// Only after both native results, once per window in this session.
    /// Never for a shell band window: its zone is the whole card it shows.
    pub fn needs_panels(&self, id: u64) -> bool {
        let Some(entry) = self.cache.get(&id) else {
            return false;
        };
        if self.is_band(id) || entry.panel_input().is_none() {
            return false;
        }
        // A provisional box can hide every vote for a divider. Wait only
        // for popups overlapping this window from above in the quick list.
        self.popups.is_empty()
            || !self.windows().is_some_and(|list| {
                list.iter().take_while(|w| w.id != id).any(|w| {
                    w.bounds.intersect(&entry.window).is_some()
                        && self.popups.iter().any(|&(popup, _)| popup == w.id)
                })
            })
    }

    /// Shares the session's frozen pixels with the child-window worker. Called
    /// on readback completion, never from a mouse move.
    pub fn request_panels(&mut self, id: u64, bounds: Rect, grid: &Arc<LumaGrid>, above: &[Rect]) {
        if !self.needs_panels(id) {
            return;
        }
        // A settled hover may skip the hit test on delivery. Do not spend
        // the one pass on stale occluders before the next hit refreshes them.
        // The overlay omits desktop and own windows, preserving list order.
        if !above.is_empty()
            && let Some(list) = self.windows()
        {
            let mut front = list.iter().take_while(|w| w.id != id);
            if !above.iter().all(|&rect| front.any(|w| w.bounds == rect)) {
                return;
            }
        }
        let Some(entry) = self.cache.get_mut(&id) else {
            return;
        };
        let Some(native) = entry.panel_input() else {
            return;
        };
        // A settled child can stay lit when the pointer leaves and comes
        // back during a blocked read. The panel request may be the first
        // demand since that retry yielded to the other window.
        if entry.retry_on_hover && native.original.is_some() {
            let window = entry.window;
            self.request(id, window, true);
            return;
        }
        let job = Job {
            frame: None,
            reads: Arc::default(),
            stage: Stage::Panels,
            pointer: None,
            session: self.session.load(Ordering::Relaxed),
            id,
            window: entry.window,
            wake: self.wake.clone(),
            recompose: None,
            picture: Some(PanelJob {
                grid: Arc::clone(grid),
                bounds,
                above: above.to_vec(),
                native: native.clone(),
                cards: Vec::new(),
            }),
            ahead: false,
        };
        entry.panels = if self.children.send(job).is_ok() {
            State::Waiting
        } else {
            self.progress.worker_lost.store(true, Ordering::Relaxed);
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
        self.list(session, true);
    }

    fn list(&mut self, session: u64, ahead: bool) {
        let progress = Arc::new(Progress {
            ahead,
            old_active: self.popup_busy.load(Ordering::Relaxed),
            ..Default::default()
        });
        let _ = progress.requested.set(Instant::now());
        if let Some(wake) = &self.wake {
            let _ = progress.wake.set(wake.clone());
        }
        self.progress = progress.clone();
        if self
            .lists
            .send(ListRequest {
                session,
                progress,
                frames: self.frames.clone(),
            })
            .is_err()
        {
            self.progress.failed.store(true, Ordering::Relaxed);
        }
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
        self.frames = Arc::default();
        self.progress = Arc::default();
        self.last_hover = None;
        self.popups.clear();
        self.waiting_cards = None;
        self.cards.clear();
        self.cards_state = State::NotAsked;
    }

    /// True for a shell band window of this session's list ([`ZoneSource::request_cards`]).
    fn is_band(&self, id: u64) -> bool {
        self.cards.iter().any(|&(c, _)| c == id)
    }

    /// A pending shell card or clear-margin popup blocks the entire box,
    /// including the background behind it, until its geometry is known.
    pub fn card_pending_at(&self, p: Point) -> bool {
        self.popup_pending_at(p)
            || (self.cards_state != State::Done && self.cards.iter().any(|(_, b)| b.contains(p)))
    }

    /// True until the clear-margin popup covering this point has been examined.
    pub fn popup_pending_at(&self, p: Point) -> bool {
        self.popups.iter().any(|(_, b)| b.contains(p))
    }

    /// The frozen picture cannot be read back for the cards: the shell band windows keep
    /// what they were listed with (a panel its box, Start's host out of reach).
    pub fn give_up_cards(&mut self) {
        self.progress.readback_failed.store(true, Ordering::Relaxed);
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
            frame: None,
            reads: Arc::default(),
            stage: Stage::Cards,
            pointer: None,
            session: self.session.load(Ordering::Relaxed),
            id: 0,
            window: Rect::default(),
            wake: self.wake.clone(),
            recompose: None,
            picture: Some(PanelJob {
                grid: Arc::clone(grid),
                bounds,
                above: Vec::new(),
                native: PanelNative::default(),
                cards: self.cards.clone(),
            }),
            ahead: false,
        };
        self.cards_state = if self.children.send(job).is_ok() {
            State::Waiting
        } else {
            self.progress.worker_lost.store(true, Ordering::Relaxed);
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
        self.list(self.session.load(Ordering::Relaxed), false);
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

    /// A complete controls tree can already be waiting when the settle
    /// timer is about to light the window. Poll early only if that reply is first.
    /// A native pane still being refined keeps its normal delivery and grace time.
    pub fn poll_before_window(&mut self, id: u64, p: Point) -> bool {
        if !self.pending(id) {
            return false;
        }
        if self.next_reply.is_none() {
            self.next_reply = self.done.try_recv().ok();
        }
        self.next_reply.as_ref().is_some_and(|reply| {
            let tree = match &reply.outcome {
                Outcome::Tree(tree) => tree,
                // The toolbar read never touches the page. Only the current
                // pointer inside its safe interior can use that answer early.
                Outcome::Page(tree, page) if page.contains(p) => tree,
                _ => return false,
            };
            reply.id == id
                && reply.session == self.session.load(Ordering::Relaxed)
                && self
                    .cache
                    .get(&id)
                    .is_some_and(|e| e.window == reply.window)
                && matches!(reply.stage, Stage::Parts | Stage::Browser)
                && tree.len() > tree.child_count() + 1
        }) && self.poll()
    }

    /// Takes in what the workers finished. True when a tree or the window list changed, or
    /// a window's parts were put off for a newer request, so the overlay hit tests again
    /// (and asks again for the window still under the pointer).
    pub fn poll(&mut self) -> bool {
        let session = self.session.load(Ordering::Relaxed);
        let mut changed = false;
        while let Some(mut done) = self.next_reply.take().or_else(|| self.done.try_recv().ok()) {
            if done.session != session {
                continue;
            }
            if let Outcome::Windows(list, cards, popups) = done.outcome {
                // A session's first list stands.
                if self.windows.is_none() {
                    self.windows = Some(list);
                    let _ = self.progress.accepted.set(Instant::now());
                    self.popups = popups;
                    self.cards = cards;
                    changed = true;
                }
                continue;
            }
            if let Outcome::Popups(narrowed) = done.outcome {
                if self.popups.is_empty() {
                    continue;
                }
                self.popups.clear();
                changed = true;
                if !narrowed.0.is_empty()
                    && let Some(list) = &self.windows
                {
                    let mut list = list.clone();
                    narrowed.apply(&mut list);
                    self.windows = Some(list);
                }
                let Some(cards) = self.waiting_cards.take() else {
                    continue;
                };
                done.outcome = Outcome::Cards(cards);
            }
            if let Outcome::Cards(mut found) = done.outcome {
                // A ShellHost box can have both a popup look and a picture.
                // Validate against the look regardless of completion order.
                if found
                    .iter()
                    .any(|(id, _)| self.popups.iter().any(|(p, _)| p == id))
                {
                    self.waiting_cards = Some(found);
                    continue;
                }
                let count = found.len();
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
                let _ = self
                    .progress
                    .card_rects
                    .set(found.iter().map(|(_, cards)| cards.len()).sum());
                let _ = self
                    .progress
                    .cards
                    .set((Instant::now(), found.len(), count - found.len()));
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
            // The pointer can reach a prefetched WebView during its last
            // renderer read. The demand job is then already in flight.
            let host_pending = matches!(done.outcome, Outcome::Retrying(_))
                || (matches!(done.outcome, Outcome::Partial(_))
                    && entry.parts == State::Waiting
                    && !entry.parts_ahead);
            if matches!(done.stage, Stage::Parts | Stage::Browser) {
                // An empty successful first snapshot supersedes older children
                // even if its follow-up yields no tree. A missing read never does.
                if entry.parts == State::ReplacingChildren
                    && matches!(
                        done.outcome,
                        Outcome::Nothing | Outcome::Stale | Outcome::RetryOnHover
                    )
                {
                    entry.tree = ZoneTree::new(entry.window, []);
                    entry.panel_native = Some(PanelNative::default());
                    changed = true;
                }
                if !matches!(done.outcome, Outcome::Later) {
                    entry.retry_on_hover =
                        !host_pending && matches!(done.outcome, Outcome::Partial(_));
                }
                entry.page = match &done.outcome {
                    Outcome::Page(_, page) => Some(*page),
                    Outcome::Later => entry.page,
                    _ => None,
                };
            }
            let mut recompose = None;
            match (done.stage, done.outcome) {
                (Stage::Children, Outcome::Tree(tree)) => {
                    entry.children = State::Done;
                    // Even a partial parts tree includes native children. A host retry
                    // changes the request state, but the cached controls are still valid.
                    if entry.page.is_none()
                        && entry.inferred_panels.is_none()
                        && entry.tree.len() == 1
                    {
                        entry.panel_native = done.panel_native.map(|(zones, _)| zones);
                        entry.tree = tree;
                        changed = true;
                    }
                }
                (Stage::Children, _) => entry.children = State::Done,
                (Stage::Parts | Stage::Browser, Outcome::Stale) => {
                    // Preserve previously accepted levels. Wake the panel check
                    // even if this was the last pending native source.
                    entry.parts = State::Done;
                    entry.parts_ahead = false;
                    changed = true;
                }
                (Stage::Windows | Stage::Cards, _) => continue,
                (
                    Stage::Parts | Stage::Browser,
                    Outcome::Tree(tree)
                    | Outcome::Partial(tree)
                    | Outcome::Retrying(tree)
                    | Outcome::Page(tree, _),
                ) => {
                    // A prefetched page already contains the native children.
                    if entry.page.is_some() && entry.children == State::NotAsked {
                        entry.children = State::Done;
                    }
                    // A page's browser controls are already on their way: the worker queues
                    // them right after the page.
                    entry.parts = if entry.page.is_some() || host_pending {
                        State::Waiting
                    } else {
                        State::Done
                    };
                    entry.parts_ahead = false;
                    if let Some((native, controls)) = &done.panel_native
                        && (entry.inferred_panels.is_some() || entry.panels == State::Waiting)
                    {
                        // Only two sparse replies can ignore a bare document.
                        // A late document can itself be a target inside a child,
                        // or turn a mixed window into a sparse page below a toolbar.
                        let was_mixed = entry
                            .panel_native
                            .as_ref()
                            .is_some_and(|prev| prev.original.is_some());
                        if *controls || was_mixed || native.original.is_some() {
                            entry.panel_native = Some(native.clone());
                            recompose = entry.layout.take();
                            if entry.inferred_panels.is_none() {
                                entry.tree = tree;
                                changed = true;
                            }
                        }
                    } else {
                        entry.inferred_panels = None;
                        entry.layout = None;
                        entry.panel_native = done.panel_native.map(|(zones, _)| zones);
                        entry.tree = tree;
                        changed = true;
                    }
                }
                (Stage::Parts | Stage::Browser, Outcome::AwaitingClient(root)) => {
                    entry.parts = State::AwaitingClient;
                    if let Some(tree) = root
                        && entry.inferred_panels.is_none()
                        && entry.panels == State::NotAsked
                    {
                        if entry
                            .panel_native
                            .as_ref()
                            .is_some_and(|n| n.original.is_some())
                        {
                            entry.parts = State::ReplacingChildren;
                        } else {
                            entry.tree = tree;
                            entry.panel_native = Some(PanelNative::default());
                            changed = true;
                        }
                    }
                    entry.parts_ahead = false;
                    changed |= entry.panel_input().is_some();
                }
                (
                    Stage::Parts | Stage::Browser,
                    Outcome::Nothing
                    | Outcome::Panels(..)
                    | Outcome::Windows(..)
                    | Outcome::Popups(_)
                    | Outcome::Cards(_),
                ) => {
                    entry.parts = State::Done;
                    entry.parts_ahead = false;
                    changed |= entry.panel_input().is_some_and(|native| {
                        done.stage == Stage::Browser || native.original.is_some()
                    });
                }
                (Stage::Parts | Stage::Browser, Outcome::RetryOnHover) => {
                    // A page timeout can yield before publishing a first tree.
                    // Release the native fallback until the pointer returns.
                    entry.parts = State::Done;
                    entry.parts_ahead = false;
                    entry.retry_on_hover = true;
                    changed = true;
                }
                (Stage::Parts | Stage::Browser, Outcome::Later) => {
                    // A queued hover can lose to a newer one after its prefetch
                    // already delivered. The worker won't take those parts again.
                    if done.stage == Stage::Parts
                        && (matches!(
                            entry.parts,
                            State::Done | State::AwaitingClient | State::ReplacingChildren
                        ) || entry.page.is_some())
                    {
                        continue;
                    }
                    entry.parts = State::NotAsked;
                    entry.parts_ahead = false;
                    changed = true;
                }
                (Stage::Panels, outcome) => {
                    entry.panels = State::Done;
                    if let Outcome::Panels(tree, count, layout) = outcome
                        && let Some(native) = &entry.panel_native
                    {
                        if Arc::ptr_eq(&native.zones, &layout.native.zones) {
                            entry.tree = tree;
                            entry.inferred_panels = Some(count);
                            entry.layout = Some(layout);
                            changed = true;
                        } else {
                            // The scan started before the host supplied its controls.
                            recompose = Some(layout);
                        }
                    }
                }
            }
            if let Some(mut layout) = recompose
                && let Some(native) = &entry.panel_native
            {
                layout.native = native.clone();
                let job = Job {
                    frame: None,
                    reads: entry.reads.clone(),
                    stage: Stage::Panels,
                    pointer: None,
                    session: done.session,
                    id: done.id,
                    window: done.window,
                    wake: self.wake.clone(),
                    picture: None,
                    recompose: Some(layout),
                    ahead: false,
                };
                if self.children.send(job).is_ok() {
                    entry.panels = State::Waiting;
                } else {
                    self.progress.worker_lost.store(true, Ordering::Relaxed);
                }
            }
        }
        changed
    }

    /// Snapshot before end_session. Only the hovered window's own worker
    /// record explains its parts. Speculative reads stay separate.
    pub fn report(&self, trigger: Instant, now: Instant) -> ZoneReport {
        if self.wake.is_none() && self.ahead != Some(self.session.load(Ordering::Relaxed)) {
            return Progress::default().summary(trigger, now);
        }
        let mut report = self.progress.summary(trigger, now);
        if self.wake.is_none() {
            return report;
        }
        // The last parts request can belong to the app behind a shell panel.
        // Keep only the category. Never record the window identity or bounds.
        if !self.cards.is_empty() {
            report.hover_band = self.last_hover.map(|id| self.is_band(id));
        }
        if let Some(e) = self.last_hover.and_then(|id| self.cache.get(&id)) {
            let mut hover = e.reads.snapshot();
            if e.parts == State::Waiting && hover.status == "none" {
                hover.status = "queued";
            }
            report.hover = Some(hover);
            report.children = e.tree.child_count();
            report.panels = e.inferred_panels.unwrap_or_default();
            report.parts = e.tree.len() - 1 - report.children - report.panels;
        }
        report.prefetch = self
            .cache
            .values()
            .filter(|e| !e.hovered)
            .map(|e| e.reads.snapshot())
            .reduce(crate::zone_progress::ReadSummary::combine);
        report
    }

    /// The best tree of window `id` so far: the window alone at once, then with its child
    /// windows, then with its parts. `None` for a window never requested this session.
    pub fn get(&self, id: u64) -> Option<&ZoneTree> {
        self.cache.get(&id).map(|e| &e.tree)
    }

    /// The one native pane is provisional only while a UI Automation read
    /// is running. A request still in the queue, a page already received or
    /// an outstanding panel pass gives no reason to delay a native choice.
    pub fn refining_child(&self, id: u64) -> bool {
        self.cache.get(&id).is_some_and(|e| {
            e.parts == State::Waiting
                && e.page.is_none()
                && e.tree.len() == 2
                && e.tree.child_count() == 1
                && e.reads.started.load(Ordering::Relaxed)
                    > e.reads.finished.load(Ordering::Relaxed)
        })
    }

    /// True while a worker still owes window `id` something.
    pub fn pending(&self, id: u64) -> bool {
        self.cache.get(&id).is_some_and(|e| {
            matches!(e.parts, State::AwaitingClient | State::ReplacingChildren)
                || [e.children, e.parts, e.panels].contains(&State::Waiting)
        })
    }
}

impl Entry {
    fn panel_input(&self) -> Option<&PanelNative> {
        let native = self.panel_native.as_ref()?;
        (self.children == State::Done
            && (self.parts == State::Done
                || (self.parts == State::AwaitingClient && native.original.is_none())
                || (self.page.is_some() && self.parts == State::NotAsked))
            && self.panels == State::NotAsked
            && self.window.width() >= 200
            && self.window.height() >= 120)
            .then_some(native)
    }

    fn new(window: Rect) -> Entry {
        Entry {
            hovered: false,
            reads: Arc::default(),
            window,
            tree: ZoneTree::new(window, []),
            children: State::NotAsked,
            parts: State::NotAsked,
            parts_ahead: false,
            retry_on_hover: false,
            page: None,
            panels: State::NotAsked,
            inferred_panels: None,
            layout: None,
            panel_native: None,
        }
    }
}

/// Keep the majority scale for provider coordinate correction and pixel
/// detection. Only placement and hit testing need the other displays.
struct Placement {
    scale: u32,
    layout: Option<snip_geometry::Layout>,
}

impl From<u32> for Placement {
    fn from(scale: u32) -> Self {
        Self {
            scale,
            layout: None,
        }
    }
}

impl Placement {
    fn live(window: Rect) -> Self {
        let scale = snip_win::scale_percent_of(window);
        // SAFETY: a read-only system metric. Keep the normal single-screen
        // path free of monitor layout queries and allocations.
        let layout = if unsafe { GetSystemMetrics(SM_CMONITORS) } > 1
            && snip_win::monitor_bounds_of(window)
                .is_none_or(|m| m.intersect(&window) != Some(window))
        {
            snip_win::monitors().ok()
        } else {
            None
        };
        Self { scale, layout }
    }

    fn tree(&self, window: Rect, zones: impl IntoIterator<Item = Zone> + Clone) -> ZoneTree {
        let scale = ZoneScale::new(self.scale);
        match &self.layout {
            Some(layout) => ZoneTree::across_monitors(window, zones, layout.monitors(), scale),
            None => ZoneTree::at_scale(window, zones, scale),
        }
    }
}

fn hwnd_of(id: u64) -> HWND {
    HWND(id as usize as *mut core::ffi::c_void)
}

/// Sends what a job came to and wakes the overlay, whatever it is: each outcome changes or
/// releases the window's state, which only [`ZoneSource::poll`] takes in (a job put off
/// for a newer one must be asked again if the pointer is still on its window).
fn finish(done: &Sender<Done>, job: &Job, stage: Stage, outcome: Outcome) -> bool {
    let panel_native = match &outcome {
        Outcome::Tree(tree)
        | Outcome::Partial(tree)
        | Outcome::Retrying(tree)
        | Outcome::Page(tree, _)
            if stage != Stage::Panels =>
        {
            PanelNative::from_tree(tree)
                .map(|native| (native, stage != Stage::Children && has_real_parts(tree)))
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

struct ListRequest {
    frames: Arc<OnceLock<WindowFrames>>,
    session: u64,
    progress: Arc<Progress>,
}

impl ListRequest {
    fn publish(&self, done: &Sender<Done>, outcome: Outcome) -> bool {
        let list = matches!(outcome, Outcome::Windows(..));
        if done
            .send(Done {
                session: self.session,
                id: 0,
                window: Rect::default(),
                stage: Stage::Windows,
                outcome,
                panel_native: None,
            })
            .is_err()
        {
            self.progress.failed.store(true, Ordering::Relaxed);
            return false;
        }
        if list {
            let _ = self.progress.sent.set(Instant::now());
        }
        if let Some(wake) = self.progress.wake.get() {
            wake();
        }
        true
    }
}

fn list_worker(
    requests: Receiver<ListRequest>,
    done: &Sender<Done>,
    session: &AtomicU64,
    popups: &Sender<(ListRequest, crate::Hug)>,
    mut enumerate: impl FnMut() -> (Vec<WindowInfo>, Option<crate::Hug>, bool, WindowFrames),
) {
    for req in requests {
        if req.session != session.load(Ordering::Relaxed) {
            continue;
        }
        let _ = req.progress.started.set(Instant::now());
        let (list, mut hug, ok, frames) = enumerate();
        if req.session != session.load(Ordering::Relaxed) {
            continue;
        }
        let _ = req.frames.set(frames);
        let cards = hug.as_mut().map(crate::Hug::take_cards).unwrap_or_default();
        let pending = hug.as_ref().map(|h| h.asked.clone()).unwrap_or_default();
        let _ =
            req.progress
                .ready
                .set((Instant::now(), list.len(), ok, pending.len(), cards.len()));
        if !req.publish(done, Outcome::Windows(list, cards, pending)) {
            return;
        }
        if let Some(hug) = hug
            && !hug.asked.is_empty()
            && let Err(err) = popups.send((req, hug))
        {
            let (req, _) = err.0;
            req.progress.popup_failed.store(true, Ordering::Relaxed);
            req.publish(done, Outcome::Popups(crate::Hugged::default()));
        }
    }
}

fn popup_worker(
    requests: Receiver<(ListRequest, crate::Hug)>,
    done: &Sender<Done>,
    session: &AtomicU64,
    busy: &std::sync::atomic::AtomicBool,
    mut read: impl FnMut(crate::Hug, &ListRequest) -> crate::Hugged,
) {
    for (req, hug) in requests {
        if req.session != session.load(Ordering::Relaxed) {
            continue;
        }
        busy.store(true, Ordering::Relaxed);
        let _ = req.progress.popup_start.set(Instant::now());
        let mut narrowed = read(hug, &req);
        if let Some(frames) = req.frames.get() {
            narrowed
                .0
                .retain(|&(id, _)| frames.get(&id).is_none_or(|&frame| still_at(id, frame)));
        }
        busy.store(false, Ordering::Relaxed);
        let _ = req
            .progress
            .popup_end
            .set((Instant::now(), narrowed.0.len()));
        if req.session == session.load(Ordering::Relaxed)
            && !req.publish(done, Outcome::Popups(narrowed))
        {
            return;
        }
    }
}

fn children_worker(jobs: &Receiver<Job>, done: &Sender<Done>, session: &AtomicU64) {
    while let Ok(mut job) = jobs.recv() {
        if job.session != session.load(Ordering::Relaxed) {
            continue;
        }
        if let Some(layout) = job.recompose.take() {
            let outcome = layout.place(job.window);
            if !finish(done, &job, Stage::Panels, outcome) {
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
                picture.detect(job.window, Placement::live(job.window))
            };
            if job.session == session.load(Ordering::Relaxed)
                && !finish(done, &job, job.stage, outcome)
            {
                return;
            }
            continue;
        }
        let mut zones = child_zones_in(hwnd_of(job.id), job.window);
        if !job.current() {
            // A bare child tree still enables the frozen picture fallback.
            zones.clear();
        }
        let tree = Placement::live(job.window).tree(job.window, zones.iter().copied());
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
    placement: Placement,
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
        crate::bands::top(
            window,
            &mut controls,
            self.placement.scale,
            Some(self.bounds.top),
        );
        // As in a whole-window tree: child windows, then the controls above them.
        let (native, page) = self.zones.split_at(self.native_count);
        let zones = native
            .iter()
            .copied()
            .chain(controls.iter().copied())
            .chain(page.iter().copied());
        Some(self.placement.tree(window, zones))
    }
}

/// Reads the browser's controls of a delivered page next: after every waiting hover, before
/// the other windows asked for ahead.
fn queue_browser(ahead: &mut VecDeque<Job>, page: &Job) {
    ahead.push_front(Job {
        frame: page.frame,
        reads: page.reads.clone(),
        stage: Stage::Browser,
        pointer: None,
        session: page.session,
        id: page.id,
        window: page.window,
        wake: page.wake.clone(),
        recompose: None,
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
) -> Result<(ZoneTree, Rect, BrowserPage), ReadError> {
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
            return Err(ReadError::Unavailable);
        }
    }
    let renderer = renderer.ok_or(ReadError::Unavailable)?;
    let placement = Placement::live(window);
    let scale = placement.scale;
    let area = window_rect(renderer)
        .and_then(|r| r.intersect(&window))
        .ok_or(ReadError::Unavailable)?;
    let inset = (64 * scale / 100) as i32;
    if area.width() < window.width() * 7 / 8
        || area.height() < window.height() * 3 / 4
        || area.top - window.top < inset / 2
    {
        return Err(ReadError::Unavailable);
    }
    // A hover outside the page (near the browser's controls) reads the whole window at once.
    let page = Rect {
        left: area.left + inset,
        top: area.top + inset,
        right: area.right - inset,
        bottom: area.bottom - inset,
    };
    if page.is_empty() || !(job.ahead || job.pointer.is_some_and(|p| page.contains(p))) {
        return Err(ReadError::Unavailable);
    }
    let zones = child_zones_in(hwnd, window);
    let parts = client
        .snapshot(
            renderer,
            clip.intersect(&area).ok_or(ReadError::Unavailable)?,
            &zones,
            scale,
            View::Pages,
            deadline,
        )?
        .parts;
    let (tree, inputs) = page_tree(window, area, clip, zones, parts, placement)?;
    Ok((tree, page, inputs))
}

/// The page's tree from the renderer's `parts` and the browser's child windows `zones`, or
/// `Unavailable` when the renderer gave no page or only a sparse one.
fn page_tree(
    window: Rect,
    area: Rect,
    clip: Rect,
    mut zones: Vec<Zone>,
    parts: Vec<Zone>,
    placement: Placement,
) -> Result<(ZoneTree, BrowserPage), ReadError> {
    let scale = placement.scale;
    if !parts
        .iter()
        .any(|z| z.control == 50_030 && fills_client(area, z.rect))
        || !parts.iter().any(|z| !fills_client(area, z.rect))
    {
        return Err(ReadError::Unavailable);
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
    let tree = placement.tree(window, zones.iter().copied());
    (!sparse(&tree))
        .then_some((
            tree,
            BrowserPage {
                bounds,
                zones,
                native_count,
                placement,
            },
        ))
        .ok_or(ReadError::Unavailable)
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

/// Sparse WebView replies can add small controls in stages. Compare
/// selectable levels in the containing window, using the same display
/// floor and nesting rules as the tree that will be delivered.
fn adds_levels(
    window: Rect,
    native: &[Zone],
    placement: &Placement,
    previous: &[Zone],
    next: &[Zone],
) -> bool {
    if next.is_empty() {
        return false;
    }
    let Some(layout) = &placement.layout else {
        return level_change(
            window,
            native,
            ZoneScale::new(placement.scale),
            |_| true,
            previous,
            next,
        ) == Some(true);
    };
    // A gain on either display counts, but neither can lose a target.
    let mut improved = false;
    for monitor in layout
        .monitors()
        .iter()
        .filter(|m| m.bounds.intersect(&window).is_some())
    {
        let visible = |r: Rect| r.intersect(&monitor.bounds).is_some();
        let Some(gain) = level_change(
            window,
            native,
            ZoneScale::new(monitor.scale_percent),
            visible,
            previous,
            next,
        ) else {
            return false;
        };
        improved |= gain;
    }
    improved
}

// None means an existing target would be lost.
fn level_change(
    window: Rect,
    native: &[Zone],
    scale: ZoneScale,
    visible: impl Fn(Rect) -> bool,
    previous: &[Zone],
    next: &[Zone],
) -> Option<bool> {
    // Sparsity decides whether to retry, not which levels can be picked.
    // Even a bare Document can narrow the client for the only pane scan.
    let levels = |parts: &[Zone]| {
        let zones = native.iter().chain(parts).copied();
        let tree = ZoneTree::at_scale(window, zones, scale);
        let client = panel_client(window, tree.zones().skip(1));
        let bounds = tree
            .zones()
            .skip(1)
            .filter(|z| visible(z.rect))
            .map(|z| (z.rect, scale.worth_default(&z)))
            .collect::<HashMap<_, _>>();
        (bounds, client)
    };
    let (mut next, client) = levels(next);
    let (previous, old_client) = levels(previous);
    if next.len() < previous.len() {
        return None;
    }
    let mut improved = next.len() > previous.len()
        || (client != old_client && client.intersect(&old_client) == Some(client));
    // A small button can merge into its wrapper. The same rectangle
    // becomes a normal click target instead of a wheel-only level.
    // Reserve exact matches before pairing controls whose padding changed.
    let mut missing = Vec::new();
    for (rect, was_default) in previous {
        match next.remove(&rect) {
            Some(false) if was_default => return None,
            Some(now_default) => improved |= now_default && !was_default,
            None => missing.push((rect, was_default)),
        }
    }
    let order = |r: &Rect| (r.left, r.top, r.right, r.bottom);
    missing.sort_unstable_by_key(|(r, _)| order(r));
    for (old, was_default) in missing {
        // Wrapper padding can move from one axis to the other.
        let best = next
            .iter()
            .filter(|&(&new, &now_default)| {
                (!was_default || now_default)
                    && old.intersect(&new).is_some_and(|common| {
                        scale.near(&old, &common) && scale.near(&new, &common)
                    })
            })
            .min_by_key(|(r, _)| {
                (
                    old.left
                        .abs_diff(r.left)
                        .max(old.top.abs_diff(r.top))
                        .max(old.right.abs_diff(r.right))
                        .max(old.bottom.abs_diff(r.bottom)),
                    order(r),
                )
            });
        let (&matched, &now_default) = best?;
        improved |= now_default && !was_default;
        next.remove(&matched);
    }
    Some(improved)
}

/// Original inputs for a WebView that answered before its host did.
/// Keep the native, host, renderer order when rebuilding on demand.
struct HostRetry {
    native: Vec<Zone>,
    renderers: Vec<Vec<Zone>>,
    cold: Vec<ColdRenderer>,
}

/// A separate cold provider needs its own chance on demand. Keep its
/// original place amongst the renderer layers and clip to the same peers.
struct ColdRenderer {
    hwnd: HWND,
    area: Rect,
    above: Vec<Rect>,
    layer: usize,
}

enum WindowSnapshot {
    Done {
        tree: ZoneTree,
        host_retry: Option<HostRetry>,
        host_truncated: bool,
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
    placement: impl Into<Placement>,
    zones: &mut Vec<Zone>,
    renderers: &[(HWND, Rect)],
    start: Instant,
    deadline: Instant,
    mut should_yield: Yield,
    mut snapshot_one: F,
) -> WindowSnapshot
where
    Yield: FnMut() -> bool,
    F: FnMut(
        Option<HWND>,
        Rect,
        &[Zone],
        View,
        Instant,
    ) -> (Result<Snapshot<Zone>, ReadError>, Instant),
{
    let placement = placement.into();
    let scale = placement.scale;
    let view = view_of(kind);
    let mut now = start;
    let mut host_failed = false;
    let top_parts = if now < deadline {
        let (res, after) = snapshot_one(None, clip, zones, view, deadline);
        now = after;
        host_failed = matches!(res, Err(ReadError::Unavailable | ReadError::TimedOut));
        res.ok().filter(|_| now <= deadline)
    } else {
        None
    };
    let mut got_snapshot = top_parts.is_some();
    let host_truncated = top_parts.as_ref().is_some_and(|s| s.truncated);
    let host_parts = top_parts.map(|s| s.parts).unwrap_or_default();
    let mut renderer_parts: Vec<Vec<Zone>> = Vec::new();
    let mut cold = Vec::new();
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
                    if can_have_controls && !host_truncated {
                        embedded_incomplete = true;
                    }
                    continue;
                }
                HostDocument::Missing => {}
            }
            if should_yield() {
                return WindowSnapshot::Yielded;
            }
            attempted += 1;
            let res = if now < deadline {
                let (res, after) =
                    snapshot_one(Some(renderer), area, zones, View::Controls, deadline);
                now = after;
                if now <= deadline || matches!(res, Err(ReadError::Inaccessible)) {
                    res
                } else {
                    Err(ReadError::TimedOut)
                }
            } else {
                Err(ReadError::TimedOut)
            };
            let mut retain_cold = || {
                embedded_incomplete = true;
                if host_failed {
                    cold.push(ColdRenderer {
                        hwnd: renderer,
                        area,
                        above: occluders.to_vec(),
                        layer: renderer_parts.len(),
                    });
                }
            };
            match res {
                Ok(Snapshot {
                    parts: mut sub,
                    truncated,
                }) => {
                    let occluders = &above[..above_len];
                    if !occluders.is_empty() {
                        sub.retain(|z| occluders.iter().all(|c| z.rect.intersect(c).is_none()));
                    }
                    if can_have_controls {
                        if renderer_sparse(area, &sub, &[]) {
                            // A cap explains only this provider's sparse prefix.
                            if !truncated {
                                retain_cold();
                            }
                        } else {
                            useful_renderers += 1;
                        }
                    }
                    renderer_parts.push(sub);
                    got_snapshot = true;
                }
                Err(ReadError::Inaccessible) => {}
                Err(_) if can_have_controls => {
                    retain_cold();
                    renderer_parts.push(Vec::new());
                }
                Err(_) => {}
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
    let native = host_failed.then(|| zones.clone());
    for sub in renderer_parts.iter().rev() {
        zones.extend_from_slice(sub);
    }
    let host_retry = native.map(|native| HostRetry {
        native,
        renderers: renderer_parts,
        cold,
    });
    if kind == WindowKind::Taskbar {
        crate::bands::taskbar(window, zones);
    } else {
        crate::bands::top(window, zones, scale, None);
    }
    WindowSnapshot::Done {
        tree: placement.tree(window, zones.iter().copied()),
        host_retry,
        host_truncated,
        embedded_incomplete,
        useful_renderers,
    }
}

trait PartsEnv {
    fn current(&self, job: &Job) -> bool {
        job.current()
    }
    fn track(&mut self, _reads: &Arc<Reads>) {}
    fn has_client(&self) -> bool;
    fn remake_client(&mut self);
    fn skip_window(&mut self, hwnd: HWND) -> bool;
    fn clip(&mut self, window: Rect) -> Rect;
    fn window_kind(&mut self, hwnd: HWND) -> WindowKind;
    fn placement(&mut self, window: Rect) -> Placement;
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
    ) -> Result<Snapshot<Zone>, ReadError>;
    fn browser_page(
        &mut self,
        hwnd: HWND,
        job: &Job,
        clip: Rect,
        deadline: Instant,
    ) -> Result<(ZoneTree, Rect, BrowserPage), ReadError>;
}

struct LivePartsEnv {
    client: Option<crate::uia::Client>,
}

impl PartsEnv for LivePartsEnv {
    fn track(&mut self, reads: &Arc<Reads>) {
        if let Some(client) = &mut self.client {
            client.reads = Some(reads.clone());
        }
    }
    fn has_client(&self) -> bool {
        self.client.is_some()
    }

    fn remake_client(&mut self) {
        self.client = crate::uia::Client::new().ok();
    }

    fn skip_window(&mut self, hwnd: HWND) -> bool {
        skip_window(hwnd)
    }

    fn clip(&mut self, window: Rect) -> Rect {
        virtual_screen_bounds()
            .and_then(|vs| window.intersect(&vs))
            .unwrap_or(window)
    }

    fn window_kind(&mut self, hwnd: HWND) -> WindowKind {
        window_kind(hwnd)
    }

    fn placement(&mut self, window: Rect) -> Placement {
        Placement::live(window)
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
    ) -> Result<Snapshot<Zone>, ReadError> {
        self.client
            .as_ref()
            .ok_or(ReadError::Unavailable)?
            .snapshot(hwnd, area, children, scale, view, deadline)
    }

    fn browser_page(
        &mut self,
        hwnd: HWND,
        job: &Job,
        clip: Rect,
        deadline: Instant,
    ) -> Result<(ZoneTree, Rect, BrowserPage), ReadError> {
        browser_page(
            self.client.as_ref().ok_or(ReadError::Unavailable)?,
            hwnd,
            job,
            clip,
            deadline,
        )
    }
}

fn retry_incomplete(
    host_truncated: bool,
    chromium: bool,
    tree: Option<&ZoneTree>,
    embedded_incomplete: bool,
) -> bool {
    embedded_incomplete || (chromium && !host_truncated && tree.is_some_and(sparse))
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
    let mut taken: (Option<u64>, HashSet<(u64, Rect)>) = (None, HashSet::new());
    // A hover after a failed prefetch is itself the one retry for this window.
    let mut read_retries = HashSet::new();
    // A transient failure in one provider must not reissue a denied read
    // to its host or a sibling. Handles are remembered for this session only.
    let mut inaccessible = HashSet::new();
    // A denied or timed-out page is a child renderer. Reserve any
    // remaining attempt for the whole browser, including its toolbar.
    let mut skip_pages = HashSet::new();
    let mut hosts: HashMap<(u64, Rect), HostRetry> = HashMap::new();
    // The pages delivered this session whose browser controls are still to be read.
    let mut pages: HashMap<(u64, Rect), BrowserPage> = HashMap::new();
    while let Some(mut job) = next_parts_job(jobs, done, &mut queued, &mut ahead) {
        let now = session.load(Ordering::Relaxed);
        if job.session != now {
            continue;
        }
        if taken.0 != Some(now) {
            taken = (Some(now), HashSet::new());
            read_retries.clear();
            inaccessible.clear();
            skip_pages.clear();
            hosts.clear();
            pages.clear();
            if !env.has_client() {
                env.remake_client();
            }
        }
        // A hover may have overtaken its own queued prefetch. That stale
        // prefetch must never consume the retry released for demand.
        if job.stage == Stage::Parts && job.ahead && read_retries.contains(&job.id) {
            continue;
        }
        if job.stage != Stage::Browser && !taken.1.insert((job.id, job.window)) {
            continue;
        }
        env.track(&job.reads);
        if !env.has_client() {
            job.reads.no_client.store(true, Ordering::Relaxed);
        }
        if read_retries.contains(&job.id) && job.stage == Stage::Parts {
            job.reads.retries.fetch_add(1, Ordering::Relaxed);
        }
        let hwnd = hwnd_of(job.id);
        let clip = env.clip(job.window);
        if job.stage == Stage::Browser {
            let key = (job.id, job.window);
            let mut denied = false;
            let tree = pages.get(&key).and_then(|page| {
                if !env.has_client() || env.skip_window(hwnd) {
                    denied = true;
                    return None;
                }
                let deadline = env.now() + crate::uia::DEADLINE;
                let parts = env
                    .snapshot_one(
                        hwnd,
                        clip,
                        page.native(),
                        page.placement.scale,
                        View::Browser(page.bounds),
                        deadline,
                    )
                    .inspect_err(|err| denied = *err == ReadError::Inaccessible)
                    .ok()?;
                page.with_controls(job.window, parts.parts)
            });
            if job.session != session.load(Ordering::Relaxed) {
                continue;
            }
            // A transient background failure is retried when the pointer nears the
            // controls; a failed one then leaves the page as it is.
            let outcome = match tree {
                _ if !env.current(&job) => Outcome::Stale,
                Some(tree) => Outcome::Tree(tree),
                None if job.ahead && !denied && pages.contains_key(&key) => Outcome::Later,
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
        if let Some(mut saved) = hosts.remove(&(job.id, job.window)) {
            let mut outcome = Outcome::Nothing;
            if env.has_client() && !env.skip_window(hwnd) {
                let deadline = env.now() + crate::uia::DEADLINE;
                let placement = env.placement(job.window);
                let scale = placement.scale;
                let host = env
                    .snapshot_one(hwnd, clip, &saved.native, scale, View::Controls, deadline)
                    .ok()
                    .filter(|_| env.now() <= deadline);
                let mut improved = host.as_ref().is_some_and(|s| !s.parts.is_empty());
                for cold in saved.cold {
                    if env.now() >= deadline || job.session != session.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Ok(mut sub) = env.snapshot_one(
                        cold.hwnd,
                        cold.area,
                        &saved.native,
                        scale,
                        View::Controls,
                        deadline,
                    ) && env.now() <= deadline
                    {
                        sub.parts
                            .retain(|z| cold.above.iter().all(|c| z.rect.intersect(c).is_none()));
                        let previous = &mut saved.renderers[cold.layer];
                        if !renderer_sparse(cold.area, &sub.parts, &[])
                            || adds_levels(
                                job.window,
                                &saved.native,
                                &placement,
                                previous,
                                &sub.parts,
                            )
                        {
                            *previous = sub.parts;
                            improved = true;
                        }
                    }
                }
                if !env.current(&job) {
                    outcome = Outcome::Stale;
                } else if improved {
                    let mut zones = saved.native;
                    if let Some(host) = host {
                        zones.extend(host.parts);
                    }
                    zones.extend(saved.renderers.into_iter().rev().flatten());
                    crate::bands::top(job.window, &mut zones, scale, None);
                    outcome = Outcome::Tree(placement.tree(job.window, zones.iter().copied()));
                }
            }
            if job.session == session.load(Ordering::Relaxed)
                && !finish(done, &job, Stage::Parts, outcome)
            {
                return;
            }
            continue;
        }
        let speculative = job.ahead;
        let kind = env.window_kind(hwnd);
        let is_chromium = kind == WindowKind::Chromium;
        let mut page_timeout = false;
        if is_chromium
            && !skip_pages.contains(&job.id)
            && env.has_client()
            && !env.skip_window(hwnd)
        {
            let start = env.now();
            let deadline = start + crate::uia::DEADLINE;
            let page = env.browser_page(hwnd, &job, clip, deadline);
            if job.session != session.load(Ordering::Relaxed) {
                continue;
            }
            if let Ok((tree, page, inputs)) = page {
                if !env.current(&job) {
                    if !finish(done, &job, Stage::Parts, Outcome::Stale) {
                        return;
                    }
                    continue;
                }
                if !finish(done, &job, Stage::Parts, Outcome::Page(tree, page)) {
                    return;
                }
                pages.insert((job.id, job.window), inputs);
                queue_browser(&mut ahead, &job);
                continue;
            }
            page_timeout = matches!(page, Err(ReadError::TimedOut));
            if page_timeout || matches!(page, Err(ReadError::Inaccessible)) {
                skip_pages.insert(job.id);
            }
        }
        let mut run_snapshot = |env: &mut E,
                                job: &mut Job,
                                queued: &mut Option<Job>,
                                ahead: &mut VecDeque<Job>|
         -> Option<(WindowSnapshot, bool)> {
            if !env.has_client() || env.skip_window(hwnd) {
                return Some((
                    WindowSnapshot::None {
                        embedded_incomplete: false,
                    },
                    false,
                ));
            }
            let start = env.now();
            let deadline = start + crate::uia::DEADLINE;
            let placement = env.placement(job.window);
            let scale = placement.scale;
            let (mut zones, renderers) = env.children_and_renderers(hwnd, job.window, kind);
            let mut disconnected = false;
            let mut promoted = false;
            let mut timed_out = false;
            let mut transient_host = false;
            let snap = snapshot_window_parts(
                kind,
                job.window,
                clip,
                placement,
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
                    let host = target.is_none();
                    let target = target.unwrap_or(hwnd);
                    let handle = target.0 as usize;
                    if inaccessible.contains(&handle) {
                        return (Err(ReadError::Inaccessible), env.now());
                    }
                    let res = env.snapshot_one(target, area, children, scale, view, deadline);
                    if matches!(res, Err(ReadError::Inaccessible)) {
                        inaccessible.insert(handle);
                    }
                    let now = env.now();
                    transient_host |= host && matches!(res, Err(ReadError::Unavailable));
                    timed_out |=
                        matches!(res, Err(ReadError::TimedOut)) || (res.is_ok() && now > deadline);
                    (res, now)
                },
            );
            if disconnected {
                return None;
            }
            if promoted {
                job.ahead = false;
            }
            // A failed speculative host read can be the only source of
            // controls. Release it once for demand. Embedded cold starts
            // with their own retry policy continue through that path.
            let failed_prefetch = speculative
                && transient_host
                && matches!(
                    snap,
                    WindowSnapshot::None {
                        embedded_incomplete: false
                    }
                );
            Some((snap, timed_out || failed_prefetch))
        };
        let (first, retry_read) = if page_timeout {
            (
                WindowSnapshot::None {
                    embedded_incomplete: false,
                },
                true,
            )
        } else if let Some(first) = run_snapshot(env, &mut job, &mut queued, &mut ahead) {
            first
        } else {
            return;
        };
        if job.session != session.load(Ordering::Relaxed) {
            continue;
        }
        if !env.current(&job) {
            if !finish(done, &job, Stage::Parts, Outcome::Stale) {
                return;
            }
            continue;
        }
        // Demand gets the same saved renderer layers as a promoted prefetch,
        // but must still yield its retry to a competing hover during the idle gap.
        let mut retry_read = retry_read;
        let (tree, host_truncated, embedded_incomplete, useful_renderers) = match first {
            WindowSnapshot::Done {
                tree,
                host_retry: Some(saved),
                ..
            } if speculative => {
                // A successful WebView must remain available even if the
                // single demand read of the host fails again.
                hosts.insert((job.id, job.window), saved);
                read_retries.insert(job.id);
                taken.1.remove(&(job.id, job.window));
                let outcome = if job.ahead {
                    Outcome::Partial(tree)
                } else {
                    Outcome::Retrying(tree)
                };
                if !finish(done, &job, Stage::Parts, outcome) {
                    return;
                }
                if !job.ahead {
                    // The hover was already consumed as a promotion.
                    queued = Some(job);
                }
                continue;
            }
            WindowSnapshot::Done {
                tree,
                host_retry,
                host_truncated,
                embedded_incomplete,
                useful_renderers,
            } => {
                if let Some(saved) = host_retry
                    && !read_retries.contains(&job.id)
                {
                    hosts.insert((job.id, job.window), saved);
                    retry_read = true;
                }
                (
                    Some(tree),
                    host_truncated,
                    embedded_incomplete,
                    useful_renderers,
                )
            }
            WindowSnapshot::Yielded => {
                taken.1.remove(&(job.id, job.window));
                if !finish(done, &job, Stage::Parts, Outcome::Later) {
                    return;
                }
                continue;
            }
            WindowSnapshot::None {
                embedded_incomplete,
            } => (None, false, embedded_incomplete, 0),
        };
        // Keep useful prefixes and the ordinary picture fallback, but reading the
        // same bounded prefix again cannot establish that the provider was cold.
        let retry = (retry_read
            || retry_incomplete(
                host_truncated,
                is_chromium,
                tree.as_ref(),
                embedded_incomplete,
            ))
            && !read_retries.contains(&job.id);
        if retry_read && retry {
            read_retries.insert(job.id);
        }
        // A successful host may still be waiting for an embedded page.
        // Publish its buttons now, but don't commit the picture scan to
        // full-window bounds before the scheduled retry has settled.
        let mixed_retry = retry
            && !job.ahead
            && tree.as_ref().is_some_and(|tree| {
                !sparse_interior(tree, true)
                    && native_targets(
                        job.window,
                        tree.window().shows_content(),
                        tree.zones().skip(1),
                    )
                    .is_some()
            });
        // A root-only reply may still be followed by toolbar children.
        // Leave the decision to the cache that sees both workers.
        let awaiting_client = tree.as_ref().is_none_or(|tree| tree.len() == 1);
        let tree_missing = tree.is_none();
        let first_sparse = retry && !job.ahead && !is_chromium && tree.as_ref().is_none_or(sparse);
        let first_had_real_parts = tree.as_ref().is_some_and(has_real_parts);
        // A Chromium window or embedded renderer asked for ahead that is still bringing up
        // its accessibility is asked again when the pointer gets there, with the retry below.
        let outcome = if retry && job.ahead {
            taken.1.remove(&(job.id, job.window));
            Outcome::Later
        } else {
            match tree {
                Some(tree)
                    if mixed_retry || (retry && hosts.contains_key(&(job.id, job.window))) =>
                {
                    Outcome::Retrying(tree)
                }
                root if retry && awaiting_client => Outcome::AwaitingClient(root),
                Some(tree) => Outcome::Tree(tree),
                None => Outcome::Nothing,
            }
        };
        // A timed-out browser page needs its document bounds even for
        // sparse layouts. Other missing trees can release sparse
        // fallbacks according to the actual children in the cache.
        let waiting_for_host = page_timeout && retry && !job.ahead;
        if !waiting_for_host && !finish(done, &job, Stage::Parts, outcome) {
            return;
        }
        if !retry || job.ahead {
            continue;
        }
        // Allow one follow-up only in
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
        if job.session != session.load(Ordering::Relaxed) {
            continue;
        }
        if !idle
            && (awaiting_client || mixed_retry)
            && !retry_read
            && !finish(done, &job, Stage::Parts, Outcome::Nothing)
        {
            return;
        }
        if !idle && retry_read {
            taken.1.remove(&(job.id, job.window));
            if !finish(done, &job, Stage::Parts, Outcome::RetryOnHover) {
                return;
            }
        }
        if idle {
            if hosts.contains_key(&(job.id, job.window)) {
                taken.1.remove(&(job.id, job.window));
                queued = Some(job);
                continue;
            }
            job.reads.retries.fetch_add(1, Ordering::Relaxed);
            let Some((second, _)) = run_snapshot(env, &mut job, &mut queued, &mut ahead) else {
                return;
            };
            if !env.current(&job) {
                if !finish(done, &job, Stage::Parts, Outcome::Stale) {
                    return;
                }
                continue;
            }
            if waiting_for_host {
                let outcome = match second {
                    WindowSnapshot::Done { tree, .. } => Outcome::Tree(tree),
                    _ => Outcome::Nothing,
                };
                if job.session == session.load(Ordering::Relaxed)
                    && !finish(done, &job, Stage::Parts, outcome)
                {
                    return;
                }
                continue;
            }
            if let WindowSnapshot::Done {
                tree,
                embedded_incomplete: retry_incomplete,
                useful_renderers: retry_useful,
                ..
            } = second
            {
                let improved = if retry_read && tree_missing {
                    true
                } else if is_chromium {
                    !sparse(&tree)
                } else {
                    retry_useful > useful_renderers
                        || (embedded_incomplete
                            && !retry_incomplete
                            && (!sparse(&tree) || retry_useful > 0))
                        || (first_sparse && !sparse(&tree))
                        || (!first_had_real_parts && has_real_parts(&tree))
                };
                if improved {
                    if job.session == session.load(Ordering::Relaxed)
                        && !finish(done, &job, Stage::Parts, Outcome::Tree(tree))
                    {
                        return;
                    }
                    continue;
                }
            }
            // No improvement or no second tree. Release the first
            // hierarchy for the picture fallback without another read.
            if (awaiting_client || mixed_retry)
                && job.session == session.load(Ordering::Relaxed)
                && !finish(done, &job, Stage::Parts, Outcome::Nothing)
            {
                return;
            }
        }
    }
}

#[cfg(test)]
#[path = "zones_probe.rs"]
mod probe;

#[cfg(test)]
#[path = "zones_scorecard.rs"]
mod scorecard;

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
    use crate::fixtures::rect;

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

    // These synthetic providers return complete parts or fail immediately. Neither
    // the host nor the embedded renderers consume any of the shared time budget.
    fn embedded_parts(
        window: Rect,
        clip: Rect,
        scale: u32,
        mut zones: Vec<Zone>,
        renderers: &[(HWND, Rect)],
        mut read: impl FnMut(Option<HWND>, Rect, View) -> Option<Vec<Zone>>,
    ) -> WindowSnapshot {
        let start = Instant::now();
        snapshot_window_parts(
            WindowKind::Other,
            window,
            clip,
            scale,
            &mut zones,
            renderers,
            start,
            start + crate::uia::DEADLINE,
            || false,
            |target, area, _, view, _| {
                let parts = read(target, area, view)
                    .map(complete)
                    .ok_or(ReadError::Unavailable);
                (parts, start)
            },
        )
    }

    #[test]
    fn embedded_webview_host_snapshots_renderer_when_host_uia_stops_at_wrapper() {
        // Raycast at 150 %: WPF HwndHost -> Static stops top-level UIA before the nested
        // WebView2 Chrome_RenderWidgetHostHWND; its list items are 57 px (38 DIP) ControlView
        // Groups and its action bar is 64 px (43 DIP).
        let window = rect(1358, 391, 2483, 1104);
        let renderer = HWND(0x3BC0AEEusize as *mut core::ffi::c_void);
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
        let mut renderer_views = Vec::new();
        let WindowSnapshot::Done {
            tree,
            embedded_incomplete,
            useful_renderers,
            ..
        } = embedded_parts(
            window,
            window,
            150,
            vec![child_zone(window)],
            &[(renderer, window)],
            |target, _, view| {
                if target == Some(renderer) {
                    renderer_views.push(matches!(view, View::Controls));
                    Some(webview_parts.clone())
                } else {
                    Some(host_only.clone())
                }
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
        assert!(matches!(
            embedded_parts(
                window,
                window,
                150,
                Vec::new(),
                &[(renderer, window)],
                |target, _, _| {
                    if target.is_some() {
                        renderer_calls += 1;
                    }
                    Some(webview_parts.clone())
                },
            ),
            WindowSnapshot::Done { .. }
        ));
        assert_eq!(renderer_calls, 0);

        // 3. Host top-level UIA fails fast while embedded renderer still answers: succeed.
        let WindowSnapshot::Done { tree: fallback, .. } = embedded_parts(
            window,
            window,
            150,
            Vec::new(),
            &[(renderer, window)],
            |target, _, _| (target == Some(renderer)).then(|| webview_parts.clone()),
        ) else {
            panic!("embedded renderer rescues failed host snapshot");
        };
        assert!(!sparse(&fallback));
    }

    #[test]
    fn embedded_renderer_cap_counts_only_eligible_attempts() {
        let h = |id: usize| HWND(id as *mut core::ffi::c_void);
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
        let WindowSnapshot::Done { tree, .. } =
            embedded_parts(window, clip, 100, Vec::new(), &renderers, |target, _, _| {
                if let Some(t) = target {
                    attempted.push(t);
                    Some(vec![
                        part(50_030, fifth_area, 1),
                        part(50_000, fifth_btn, 2),
                    ])
                } else {
                    Some(host_parts.clone())
                }
            })
        else {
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
        assert!(matches!(
            embedded_parts(
                window,
                clip,
                100,
                Vec::new(),
                &eligible,
                |target, area, _| {
                    if let Some(t) = target {
                        attempted.push(t);
                        Some(vec![part(50_030, area, 1)])
                    } else {
                        Some(Vec::new())
                    }
                },
            ),
            WindowSnapshot::Done { .. }
        ));
        assert_eq!(attempted.len(), MAX_EMBEDDED_RENDERERS);
    }

    #[test]
    fn foreground_embedded_renderer_beats_overlapping_background_renderer() {
        let h = |id: usize| HWND(id as *mut core::ffi::c_void);
        let window = rect(0, 0, 1000, 800);
        let top_host = h(1);
        let top_area = rect(400, 0, 1000, 800);
        let bot_area = window;
        let top_rend = h(2);
        let bot_rend = h(3);

        let children = |ordered: [(HWND, Rect); 2]| {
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
            for (child, r) in ordered {
                state.visit(
                    child,
                    || top_host,
                    || true,
                    || WS_VISIBLE.0,
                    || Some(r),
                    || true,
                );
            }
            state.finish()
        };

        // 1. Partial overlap: EnumChildWindows visits topmost (foreground) first.
        let (zones, renderers) = children([(top_rend, top_area), (bot_rend, bot_area)]);

        let top_btn = rect(500, 100, 700, 180);
        let bot_visible_btn = rect(50, 100, 250, 180);
        let bot_obscured_btn = rect(750, 350, 900, 450);
        let bot_straddling_card = rect(300, 500, 600, 620);

        let mut attempted = Vec::new();
        let WindowSnapshot::Done { tree, .. } = embedded_parts(
            window,
            window,
            100,
            zones,
            &renderers,
            |target, _, _| match target {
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
        let (zones, renderers) = children([(top_full, window), (bot_full, window)]);
        let top_only_btn = rect(100, 100, 300, 180);
        let bot_hidden_btn = rect(500, 300, 700, 380);
        let mut attempted = Vec::new();
        let WindowSnapshot::Done { tree, .. } = embedded_parts(
            window,
            window,
            100,
            zones,
            &renderers,
            |target, _, _| match target {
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
            frame: None,
            reads: Arc::default(),
            stage: Stage::Parts,
            pointer: None,
            session: 0,
            id,
            window,
            wake: None,
            recompose: None,
            picture: None,
            ahead,
        }
    }

    #[test]
    fn late_parts_require_the_original_owner_and_raw_frame_even_after_narrowing() {
        let raw = rect(100, 10, 900, 610);
        let frozen = WindowFrame {
            raw,
            thread: 5,
            process: 7,
        };
        let w = rect(120, 30, 880, 590);
        let native = Zone {
            kind: ZoneKind::Child,
            ..part(0, rect(200, 200, 300, 235), 1)
        };
        let delayed = part(50_000, rect(280, 200, 380, 235), 1);
        for current in [
            Some(frozen),
            Some(WindowFrame {
                raw: rect(180, 10, 980, 610),
                ..frozen
            }),
            Some(WindowFrame {
                raw: rect(100, 10, 980, 610),
                ..frozen
            }),
            Some(WindowFrame {
                process: 8,
                ..frozen
            }),
            Some(WindowFrame {
                thread: 6,
                ..frozen
            }),
            None,
        ] {
            let (mut source, children, done, jobs) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            assert!(source.frames.set(WindowFrames::from([(1, frozen)])).is_ok());
            source.request_at(1, w, Point { x: 290, y: 210 });
            let child = children.try_recv().unwrap();
            assert!(child.frame == Some(frozen));
            finish(
                &done,
                &child,
                Stage::Children,
                Outcome::Tree(ZoneTree::new(w, [native])),
            );
            assert!(source.poll());
            let session = source.session.clone();
            let mut env = FakePartsEnv {
                frame: current,
                ..FakePartsEnv::new(|_: &mut Instant, _, _, _| {
                    source.parts = channel().0;
                    Some(vec![delayed])
                })
            };
            parts_worker_with(&mut env, &jobs, &done, &session);
            assert!(source.poll());
            let expected = if current == Some(frozen) {
                delayed
            } else {
                native
            };
            assert_eq!(source.get(1).unwrap().zones().nth(1), Some(expected));
            assert!(source.needs_panels(1));
            assert!(!source.pending(1));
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
            layout: Some(
                Layout::new(vec![screen(0, -1200, 0, 100), screen(1, 0, 1200, 150)]).unwrap(),
            ),
        }
    }

    #[test]
    fn mixed_dpi_card_keeps_the_button_bounds_on_the_higher_scale_screen() {
        let w = rect(-940, 0, 260, 900);
        let p = Point { x: 130, y: 220 };
        let screen = rect(0, 0, 1200, 900);
        for (x, edge) in [(18, 10), (8, -40)] {
            let placement = mixed_dpi_placement(100);
            let button = part(50_000, rect(x, 108, 242, 332), 1);
            let controls = [button, part(50_000, rect(30, 500, 210, 600), 1)];
            let native = placement.tree(w, controls);
            assert_eq!(native.chain(p).last().unwrap().rect, button.rect);
            let mut layout = picture_layout(&native, &[rect(edge, 100, 250, 340)]);
            layout.placement = placement;
            let Outcome::Panels(tree, _, _) = layout.place(w) else {
                unreachable!()
            };
            let mut chain = tree.chain(p);
            for z in chain.iter_mut().skip(1) {
                z.rect = z.rect.intersect(&screen).unwrap();
            }
            let hit = snip_geometry::ZoneLevel::default()
                .build(&mut chain, ZoneScale::new(150))
                .unwrap();
            assert_eq!(hit.rect, button.rect);
        }
    }

    #[test]
    fn mixed_dpi_placement_matches_each_monitor_for_wheel_gaps_and_nesting() {
        use snip_geometry::ZoneLevel;
        let placement = mixed_dpi_placement(150);
        let w = rect(-400, 0, 1000, 800);
        let mut parts = Vec::new();
        for x in [-350, 50] {
            parts.extend([
                part(50_000, rect(x, 100, x + 80, 116), 1),
                part(50_000, rect(x, 200, x + 80, 250), 1),
                part(50_033, rect(x, 350, x + 240, 590), 1),
                part(50_000, rect(x + 8, 358, x + 232, 582), 2),
            ]);
        }
        let tree = placement.tree(w, parts.iter().copied());
        assert!(adds_levels(w, &[], &placement, &[], &parts[..1]));
        assert!(!adds_levels(w, &[], &placement, &parts[..1], &parts[1..]));
        for (x, scale) in [(-350, 100), (50, 150)] {
            let rules = ZoneScale::new(scale);
            let reference = ZoneTree::at_scale(w, parts.iter().copied(), rules);
            for (dx, y) in [(12, 105), (94, 210), (20, 380)] {
                let p = Point { x: x + dx, y };
                assert_eq!(tree.chain(p), reference.chain(p));
            }
            let mut chain = tree.chain(Point { x: x + 12, y: 105 });
            let mut level = ZoneLevel::default();
            assert_eq!(level.build(&mut chain, rules).unwrap().rect, w);
            let picked = level.wheel(&chain, -1).unwrap();
            assert_eq!(
                picked.rect,
                if scale == 100 {
                    rect(x, 100, x + 80, 116)
                } else {
                    w
                }
            );
            assert_eq!(
                tree.chain(Point { x: x + 94, y: 210 }).len(),
                if scale == 100 { 1 } else { 2 }
            );
        }
    }

    #[test]
    fn a_missing_client_is_retried_only_on_the_first_job_each_session() {
        let window = rect(0, 0, 1000, 800);
        let session = AtomicU64::new(1);
        let (tx, rx) = channel();
        let (done, results) = channel();
        let session_ref = &session;
        std::thread::scope(move |scope| {
            let worker = scope.spawn(move || {
                let mut env = FakePartsEnv {
                    client_failures: Some(1),
                    ..FakePartsEnv::new(|_: &mut Instant, _, _, _| Some(Vec::new()))
                };
                parts_worker_with(&mut env, &rx, &done, session_ref);
            });
            for (id, current) in [(1, 1), (2, 1), (3, 2)] {
                session_ref.store(current, Ordering::Relaxed);
                let mut job = test_parts_job(id, window, false);
                job.session = current;
                tx.send(job).unwrap();
                let result = results.recv_timeout(Duration::from_secs(2)).unwrap();
                assert_eq!(matches!(result.outcome, Outcome::Tree(_)), current == 2);
            }
            drop(tx);
            worker.join().unwrap();
        });
    }

    #[test]
    fn bounded_prefix_is_not_a_cold_provider() {
        let tree = ZoneTree::new(rect(0, 0, 800, 600), []);
        assert!(retry_incomplete(false, true, Some(&tree), false));
        assert!(!retry_incomplete(true, true, Some(&tree), false));
        assert!(retry_incomplete(true, false, Some(&tree), true));
    }

    #[test]
    fn chromium_page_timeout_keeps_the_host_fallback_for_the_toolbar() {
        let w = rect(0, 0, 1000, 800);
        let page = Point { x: 400, y: 220 };
        let toolbar = Point { x: 150, y: 50 };
        let button = |rect| Zone {
            rect,
            kind: ZoneKind::Part,
            control: 50_000,
            depth: 1,
            raw_depth: 0,
        };
        let top = button(rect(100, 30, 220, 80));
        let inner = button(rect(300, 180, 680, 260));
        for exhausted in [false, true] {
            for prefetch in [true, false] {
                let (mut source, children, done, rx) = source_with_parts();
                source.begin_session(Arc::new(|| {}));
                let session = source.session.clone();
                if prefetch {
                    source.prefetch(1, w);
                    source.prefetch(3, w);
                } else {
                    source.request_at(1, w, page);
                }
                source.prefetch(4, w);
                let mut calls = Vec::new();
                let mut env = FakePartsEnv {
                    chromium: Some(1),
                    failure: ReadError::TimedOut,
                    renderers: HashMap::from([(1, vec![(hwnd_of(2), rect(0, 100, 1000, 800))])]),
                    ..FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, deadline| {
                        match hwnd.0 as usize {
                            2 => {
                                calls.push(2);
                                if exhausted {
                                    *clock = deadline;
                                }
                                None
                            }
                            1 => {
                                assert!(*clock < deadline);
                                calls.push(1);
                                Some(vec![top, inner])
                            }
                            3 => {
                                source.poll();
                                source.request_at(1, w, page);
                                Some(Vec::new())
                            }
                            4 => {
                                source.parts = channel().0;
                                Some(Vec::new())
                            }
                            _ => unreachable!(),
                        }
                    })
                };
                parts_worker_with(&mut env, &rx, &done, &session);
                assert_eq!(calls, [2, 1], "prefetch={prefetch}, exhausted={exhausted}");
                let child = children.try_recv().unwrap();
                finish(
                    &done,
                    &child,
                    Stage::Children,
                    Outcome::Tree(ZoneTree::new(w, [])),
                );
                source.poll();
                for (p, expected) in [(page, inner), (toolbar, top)] {
                    source.request_at(1, w, p);
                    assert_eq!(
                        source.get(1).unwrap().chain(p).last().unwrap().rect,
                        expected.rect
                    );
                    assert!(!source.pending(1));
                }
            }
        }
    }

    #[test]
    fn embedded_partial_waits_for_a_queued_host_before_inferring_panes() {
        let w = rect(0, 0, 1000, 800);
        let child = Zone {
            kind: ZoneKind::Child,
            ..part(0, rect(0, 100, 1000, 800), 1)
        };
        let doc = part(50_030, rect(16, 110, 984, 792), 1);
        let top = part(50_000, rect(100, 30, 220, 80), 1);
        let p = Point { x: 400, y: 450 };
        let grid = short_divider(w);
        for native_first in [true, false] {
            let (mut source, children, done, rx) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            source.prefetch(1, w);
            let initial = rx.try_recv().unwrap();
            source.request_at(1, w, p);
            let demand = rx.try_recv().unwrap();
            let native = children.try_recv().unwrap();
            let deliver = || {
                finish(
                    &done,
                    &native,
                    Stage::Children,
                    Outcome::Tree(ZoneTree::new(w, [child])),
                )
            };
            if native_first {
                deliver();
                source.poll();
            }
            finish(
                &done,
                &initial,
                Stage::Parts,
                Outcome::Partial(ZoneTree::new(w, [child])),
            );
            source.poll();
            if !native_first {
                deliver();
                source.poll();
            }
            assert_eq!(
                source.get(1).unwrap().chain(p).last().unwrap().rect,
                child.rect
            );
            assert!(!source.needs_panels(1));
            source.request_at(1, w, p);
            assert!(rx.try_recv().is_err());
            finish(
                &done,
                &demand,
                Stage::Parts,
                Outcome::Tree(ZoneTree::new(w, [child, top, doc])),
            );
            source.poll();
            source.request_panels(1, w, &grid, &[]);
            let job = children.try_recv().unwrap();
            finish(
                &done,
                &job,
                Stage::Panels,
                job.picture.as_ref().unwrap().detect(w, 100),
            );
            source.poll();
            let tree = source.get(1).unwrap();
            for (p, expected) in [
                (p, rect(250, 110, 984, 792)),
                (Point { x: 100, y: 450 }, rect(16, 110, 250, 792)),
                (Point { x: 150, y: 50 }, top.rect),
            ] {
                assert_eq!(tree.chain(p).last().unwrap().rect, expected);
            }
            assert!(!source.needs_panels(1));
            assert!(!source.pending(1));
            assert!(children.try_recv().is_err());
        }
    }

    fn short_divider(w: Rect) -> Arc<LumaGrid> {
        // Only 22 of 32 renderer samples cross this divider. Inside the
        // document 23 cross it, just enough to infer both panes.
        Arc::new(LumaGrid {
            size: w.size(),
            luma: (0..1000 * 800)
                .map(|p| {
                    if p < 310_000 {
                        26
                    } else if p % 1000 < 250 {
                        24
                    } else {
                        28
                    }
                })
                .collect(),
        })
    }

    #[test]
    fn empty_webview_retry_keeps_the_full_picture_after_children_change() {
        let w = rect(0, 0, 800, 600);
        let card = rect(300, 50, 700, 300);
        let point = Point { x: 500, y: 180 };
        let grid = Arc::new(LumaGrid {
            size: w.size(),
            luma: (0..800 * 600)
                .map(|i| {
                    if card.contains(Point {
                        x: i % 800,
                        y: i / 800,
                    }) {
                        80
                    } else {
                        40
                    }
                })
                .collect(),
        });
        let button = child_zone(rect(60, 80, 220, 140));
        let client = child_zone(rect(0, 75, 800, 600));
        for previous in [
            vec![button],
            vec![client],
            vec![client, button, child_zone(rect(420, 80, 580, 140))],
        ] {
            let (mut source, children, done, rx) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            let session = source.session.clone();
            source.request_at(1, w, point);
            let native = children.try_recv().unwrap();
            finish(
                &done,
                &native,
                Stage::Children,
                Outcome::Tree(ZoneTree::new(w, previous)),
            );
            let mut reads = 0;
            let mut env = FakePartsEnv {
                renderers: HashMap::from([(1, vec![(hwnd_of(2), w)])]),
                ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| {
                    if hwnd.0 as usize == 1 {
                        reads += 1;
                        if reads == 2 {
                            source.poll();
                            source.request_panels(1, w, &grid, &[]);
                            source.parts = channel().0;
                        }
                    }
                    Some(vec![])
                })
            };
            parts_worker_with(&mut env, &rx, &done, &session);
            assert_eq!(reads, 2);
            source.poll();
            source.request_panels(1, w, &grid, &[]);
            let job = children.try_recv().expect("full picture scan");
            finish(
                &done,
                &job,
                Stage::Panels,
                job.picture.as_ref().unwrap().detect(w, 100),
            );
            source.poll();
            let tree = source.get(1).unwrap();
            assert_eq!(default_hit(tree, point.x, point.y), card);
            assert!(tree.snap_targets().any(|r| r == card));
            assert!(!source.pending(1));
            assert!(children.try_recv().is_err());
        }
    }

    #[test]
    fn native_toolbar_waits_for_the_document_before_sampling_short_dividers() {
        let w = rect(0, 0, 800, 600);
        let p = Point { x: 750, y: 350 };
        let toolbar = [
            child_zone(rect(60, 80, 220, 140)),
            child_zone(rect(420, 80, 580, 140)),
        ];
        let doc = part(50_030, rect(0, 150, 800, 600), 1);
        let card = rect(300, 240, 700, 480);
        let pane = rect(250, 150, 800, 600);
        let grid = Arc::new(LumaGrid {
            size: w.size(),
            luma: (0..800 * 600)
                .map(|i| {
                    let p = Point {
                        x: i % 800,
                        y: i / 800,
                    };
                    if card.contains(p) {
                        80
                    } else if p.x < 250 && p.y >= 200 {
                        24
                    } else {
                        40
                    }
                })
                .collect(),
        });
        for (embedded, prefetch, hidden) in [
            (false, false, false),
            (false, false, true),
            (true, false, false),
            (true, false, true),
            (true, true, false),
        ] {
            for (native_first, success, interrupt) in [
                (false, true, false),
                (true, true, false),
                (false, false, false),
                (true, false, false),
                (true, false, true),
                (true, true, true),
            ] {
                let returned = success && interrupt;
                if returned && embedded {
                    continue;
                }
                let (mut source, children, done, rx) = source_with_parts();
                source.begin_session(Arc::new(|| {}));
                let session = source.session.clone();
                if prefetch {
                    source.prefetch(1, w);
                } else {
                    source.request_at(1, w, p);
                }
                let deliver = || {
                    let native = children.try_recv().unwrap();
                    let tree = if embedded && !prefetch && !hidden {
                        ZoneTree::new(w, [child_zone(w)])
                    } else {
                        ZoneTree::new(w, toolbar)
                    };
                    finish(&done, &native, Stage::Children, Outcome::Tree(tree))
                };
                if native_first && !prefetch {
                    deliver();
                }
                source.prefetch(4, w);
                let mut reads = 0;
                let mut env = FakePartsEnv {
                    renderers: if embedded {
                        HashMap::from([(1, vec![(hwnd_of(2), w)])])
                    } else {
                        HashMap::new()
                    },
                    native_children: if hidden && !embedded {
                        vec![toolbar[0]]
                    } else if embedded && !prefetch {
                        vec![]
                    } else {
                        toolbar
                            .into_iter()
                            .chain([child_zone(rect(400, 300, 402, 302))])
                            .collect()
                    },
                    failure: ReadError::TimedOut,
                    ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| match hwnd.0 as usize {
                        1 if embedded => {
                            reads += 1;
                            if reads == 2 + usize::from(prefetch) {
                                source.poll();
                                if hidden && !native_first {
                                    deliver();
                                    source.poll();
                                }
                                assert_eq!(
                                    default_hit(source.get(1).unwrap(), 100, 100),
                                    toolbar[0].rect
                                );
                                assert!(!source.needs_panels(1), "waiting for the renderer");
                            }
                            if prefetch || hidden {
                                Some(vec![])
                            } else {
                                Some(toolbar.iter().map(|z| part(50_000, z.rect, 1)).collect())
                            }
                        }
                        1 | 2 => {
                            if !embedded {
                                reads += 1;
                            }
                            if prefetch && reads == 1 {
                                source.request_at(1, w, Point { x: 100, y: 100 });
                                if native_first {
                                    deliver();
                                }
                                return Some(vec![]);
                            }
                            if reads == 1 + usize::from(prefetch) {
                                if interrupt {
                                    source.request_at(3, w, p);
                                    if returned {
                                        assert_eq!(children.try_recv().unwrap().id, 3);
                                        source.request_at(1, w, Point { x: 100, y: 100 });
                                    }
                                }
                                return embedded.then(Vec::new);
                            }
                            source.poll();
                            if !embedded && hidden && !native_first {
                                deliver();
                                source.poll();
                            }
                            assert!(!source.needs_panels(1), "waiting for the retry");
                            if success {
                                Some(vec![doc])
                            } else {
                                embedded.then(Vec::new)
                            }
                        }
                        3 => {
                            if returned {
                                source.poll();
                                source.request_panels(1, w, &grid, &[]);
                                assert!(
                                    children.try_recv().is_err(),
                                    "deferred host still owes the client bounds"
                                );
                            }
                            Some(vec![])
                        }
                        4 => {
                            source.parts = channel().0;
                            Some(vec![])
                        }
                        _ => unreachable!(),
                    })
                };
                parts_worker_with(&mut env, &rx, &done, &session);
                if !native_first && !hidden {
                    deliver();
                }
                source.poll();
                assert_eq!(
                    reads,
                    usize::from(prefetch) + if interrupt && !returned { 1 } else { 2 }
                );
                if interrupt && !returned {
                    assert!(source.needs_panels(1));
                    continue;
                }
                source.request_panels(1, w, &grid, &[]);
                let job = children.try_recv().unwrap();
                finish(
                    &done,
                    &job,
                    Stage::Panels,
                    job.picture.as_ref().unwrap().detect(w, 100),
                );
                source.poll();
                let tree = source.get(1).unwrap();
                if success {
                    assert_eq!(default_hit(tree, p.x, p.y), pane);
                    assert!(tree.snap_targets().any(|r| r == pane));
                }
                assert_eq!(default_hit(tree, 500, 350), card);
                assert!(!source.pending(1));
                assert!(children.try_recv().is_err());
            }
        }
    }

    #[test]
    fn page_timeout_waits_for_document_bounds_before_the_only_pixel_pass() {
        let w = rect(0, 0, 1000, 800);
        let p = Point { x: 400, y: 450 };
        let child = Zone {
            kind: ZoneKind::Child,
            ..part(0, rect(0, 100, 1000, 800), 1)
        };
        let doc = part(50_030, rect(16, 110, 984, 792), 1);
        let top = part(50_000, rect(100, 30, 220, 80), 1);
        let grid = short_divider(w);
        for (native_first, success, interrupt) in [
            (true, true, false),
            (false, true, false),
            (true, false, false),
            (true, false, true),
        ] {
            let (mut source, children, done, rx) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            let session = source.session.clone();
            source.request_at(1, w, p);
            let native = children.try_recv().unwrap();
            let deliver = || {
                finish(
                    &done,
                    &native,
                    Stage::Children,
                    Outcome::Tree(ZoneTree::new(w, [child])),
                )
            };
            if native_first {
                deliver();
            }
            source.prefetch(4, w);
            let mut calls = Vec::new();
            let mut env = FakePartsEnv {
                chromium: Some(1),
                failure: ReadError::TimedOut,
                renderers: HashMap::from([(1, vec![(hwnd_of(2), child.rect)])]),
                ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| match hwnd.0 as usize {
                    2 => {
                        calls.push(2);
                        if interrupt {
                            source.request_at(3, w, p);
                        }
                        None
                    }
                    1 => {
                        calls.push(1);
                        source.poll();
                        assert!(!source.needs_panels(1), "host still resolving the document");
                        success.then(|| vec![top, doc])
                    }
                    3 => Some(Vec::new()),
                    4 => {
                        source.parts = channel().0;
                        Some(Vec::new())
                    }
                    _ => unreachable!(),
                })
            };
            parts_worker_with(&mut env, &rx, &done, &session);
            if !native_first {
                deliver();
            }
            source.poll();
            assert!(source.needs_panels(1), "host finished or yielded");
            if interrupt {
                assert_eq!(calls, [2]);
                continue;
            }
            assert_eq!(calls, [2, 1]);
            source.request_panels(1, w, &grid, &[]);
            let job = children.try_recv().unwrap();
            finish(
                &done,
                &job,
                Stage::Panels,
                job.picture.as_ref().unwrap().detect(w, 100),
            );
            source.poll();
            let tree = source.get(1).unwrap();
            if success {
                assert_eq!(tree.chain(p).last().unwrap().rect, rect(250, 110, 984, 792));
                assert_eq!(
                    tree.chain(Point { x: 150, y: 50 }).last().unwrap().rect,
                    top.rect
                );
            } else {
                assert_eq!(tree.chain(p).last().unwrap().rect, child.rect);
            }
            assert!(!source.needs_panels(1));
            assert!(!source.pending(1));
            assert!(children.try_recv().is_err());
        }
    }

    #[test]
    fn parts_timeouts_allow_one_demand_or_idle_retry() {
        let window = rect(0, 0, 1000, 800);
        for (ahead, recovers, timeout) in [
            (true, true, true),
            (true, false, true),
            (false, true, true),
            (false, false, true),
            (true, true, false),
            (true, false, false),
        ] {
            let (tx, rx) = channel();
            let (done, results) = channel();
            tx.send(test_parts_job(1, window, ahead)).unwrap();
            // End the worker after it drains demand work and reaches this prefetch.
            tx.send(test_parts_job(2, window, true)).unwrap();
            let mut calls = 0;
            let mut sender = Some(tx);
            let mut env = FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, deadline| {
                if hwnd == hwnd_of(2) {
                    sender.take();
                    return None;
                }
                calls += 1;
                if calls == 1 && ahead {
                    // The hover arrives while the prefetch is still running.
                    sender
                        .as_ref()
                        .unwrap()
                        .send(test_parts_job(1, window, false))
                        .unwrap();
                }
                if calls == 2 && recovers {
                    return Some(Vec::new());
                }
                if timeout {
                    *clock = deadline;
                }
                None
            });
            parts_worker_with(&mut env, &rx, &done, &AtomicU64::new(0));
            assert_eq!(env.retry_gaps, usize::from(!ahead));
            assert_eq!(calls, 2);
            let first = results.try_recv().unwrap();
            assert_eq!(matches!(first.outcome, Outcome::Later), ahead);
            if recovers {
                assert!(matches!(
                    results.try_recv().unwrap().outcome,
                    Outcome::Tree(_)
                ));
            }
        }
    }

    #[test]
    fn interrupted_timeout_retries_on_return_after_the_competing_hover() {
        let window = rect(0, 0, 800, 600);
        let (mut source, children, done, rx) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        let session = source.session.clone();
        let p = Point { x: 25, y: 200 };
        // The first demand overtakes this prefetch. It must not consume
        // the released retry after the competing hover leaves.
        source.prefetch(1, window);
        source.request_at(1, window, p);
        let child = children.try_recv().unwrap();
        finish(
            &done,
            &child,
            Stage::Children,
            Outcome::Tree(ZoneTree::new(window, [])),
        );
        source.prefetch(4, window);
        // A final speculative job disconnects the fake after demand work drains.
        source.prefetch(3, window);
        let mut calls = Vec::new();
        let mut env = FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, deadline| {
            let id = hwnd.0 as usize as u64;
            calls.push(id);
            match id {
                1 if calls.len() == 1 => {
                    source.request_at(2, window, p);
                    *clock = deadline;
                    None
                }
                2 => None,
                4 => {
                    source.poll();
                    assert!(source.needs_panels(1), "picture fallback while away");
                    source.request_at(1, window, p);
                    source.request_at(1, window, p);
                    None
                }
                1 => Some(vec![Zone {
                    rect: rect(10, 150, 280, 250),
                    kind: ZoneKind::Part,
                    control: 50_000,
                    depth: 1,
                    raw_depth: 0,
                }]),
                3 => {
                    source.parts = channel().0;
                    None
                }
                _ => unreachable!(),
            }
        });
        parts_worker_with(&mut env, &rx, &done, &session);
        assert_eq!(calls, [1, 2, 4, 1, 3]);
        source.poll();
        assert_eq!(
            source.get(1).unwrap().chain(p).last().unwrap().control,
            50_000
        );
        assert_eq!(
            source
                .report(Instant::now(), Instant::now())
                .hover
                .unwrap()
                .retries,
            1
        );
        assert!(!source.pending(1));
    }

    #[test]
    fn embedded_success_keeps_the_host_retry_before_and_after_promotion() {
        let window = rect(0, 0, 1000, 800);
        let part = |rect| Zone {
            rect,
            kind: ZoneKind::Part,
            control: 50_000,
            depth: 1,
            raw_depth: 0,
        };
        let sidebar = part(rect(20, 150, 220, 220));
        let web = part(rect(300, 180, 680, 260));
        for (failure, split) in [
            (ReadError::Unavailable, false),
            (ReadError::TimedOut, false),
            (ReadError::Unavailable, true),
        ] {
            let mut renderers = vec![(
                hwnd_of(2),
                rect(250, 0, 1000, if split { 400 } else { 800 }),
            )];
            if split {
                renderers.push((hwnd_of(4), rect(250, 400, 1000, 800)));
            }
            for demand_during in [0, 1, renderers.len() + 1] {
                let (tx, rx) = channel();
                let (done, results) = channel();
                let mut initial = test_parts_job(1, window, demand_during != 0);
                if demand_during == 0 {
                    initial.pointer = Some(Point { x: 100, y: 180 });
                }
                tx.send(initial).unwrap();
                tx.send(test_parts_job(3, window, true)).unwrap();
                let mut sender = Some(tx);
                let mut calls = Vec::new();
                let mut env = FakePartsEnv {
                    failure,
                    renderers: HashMap::from([(1, renderers.clone())]),
                    ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| {
                        let id = hwnd.0 as usize as u64;
                        calls.push(id);
                        if calls.len() == demand_during {
                            let mut hover = test_parts_job(1, window, false);
                            hover.pointer = Some(Point { x: 100, y: 180 });
                            sender.as_ref().unwrap().send(hover).unwrap();
                        }
                        match id {
                            1 if calls.len() == 1 => None,
                            1 => Some(vec![sidebar]),
                            2 if calls.len() == 2 => Some(vec![web]),
                            2 => None,
                            4 => Some(Vec::new()),
                            3 => {
                                sender.take();
                                None
                            }
                            _ => unreachable!(),
                        }
                    })
                };
                parts_worker_with(&mut env, &rx, &done, &AtomicU64::new(0));
                assert_eq!(
                    calls,
                    if split {
                        vec![1, 2, 4, 1, 4, 3]
                    } else {
                        vec![1, 2, 1, 3]
                    },
                    "{failure:?} hover during read {demand_during}"
                );
                let trees: Vec<_> = results
                    .try_iter()
                    .filter_map(|d| match d.outcome {
                        Outcome::Tree(tree) | Outcome::Partial(tree) | Outcome::Retrying(tree) => {
                            Some(tree)
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(trees.len(), 2);
                assert_eq!(
                    trees[1]
                        .chain(Point { x: 400, y: 220 })
                        .last()
                        .unwrap()
                        .rect,
                    web.rect
                );
                assert!(
                    trees
                        .iter()
                        .all(|tree| tree.zones().any(|z| z.rect == web.rect))
                );
                assert_eq!(
                    trees[1]
                        .chain(Point { x: 100, y: 180 })
                        .last()
                        .unwrap()
                        .rect,
                    sidebar.rect
                );
            }
        }
    }
    #[test]
    fn capped_host_does_not_cancel_a_separate_renderer_timeout_retry() {
        let window = rect(0, 0, 1000, 800);
        let area = rect(250, 0, 1000, 800);
        let part = |rect| Zone {
            rect,
            kind: ZoneKind::Part,
            control: 50_000,
            depth: 1,
            raw_depth: 0,
        };
        let button = part(rect(300, 180, 680, 260));
        for (capped, with_renderer, recovers) in [
            (1, false, false),
            (2, true, false),
            (1, true, true),
            (1, true, false),
        ] {
            let (tx, rx) = channel();
            let (done, results) = channel();
            tx.send(test_parts_job(1, window, true)).unwrap();
            tx.send(test_parts_job(3, window, true)).unwrap();
            let mut sender = Some(tx);
            let mut calls = Vec::new();
            let mut env = FakePartsEnv {
                capped: Some(capped),
                renderers: if with_renderer {
                    HashMap::from([(1, vec![(hwnd_of(2), area)])])
                } else {
                    HashMap::new()
                },
                ..FakePartsEnv::new(|clock: &mut Instant, hwnd: HWND, _, deadline| {
                    let id = hwnd.0 as usize as u64;
                    calls.push(id);
                    match id {
                        1 => Some(vec![part(rect(20, 150, 220, 220))]),
                        2 if capped == 2 => Some(Vec::new()),
                        2 if calls.len() == 2 => {
                            sender
                                .as_ref()
                                .unwrap()
                                .send(test_parts_job(1, window, false))
                                .unwrap();
                            *clock = deadline;
                            None
                        }
                        2 if recovers => Some(vec![button]),
                        2 => {
                            *clock = deadline;
                            None
                        }
                        3 => {
                            sender.take();
                            None
                        }
                        _ => unreachable!(),
                    }
                })
            };
            parts_worker_with(&mut env, &rx, &done, &AtomicU64::new(0));
            let first = results.try_recv().unwrap().outcome;
            if with_renderer && capped == 1 {
                assert_eq!(calls, [1, 2, 1, 2, 3]);
                assert!(matches!(first, Outcome::Later));
                let Outcome::Tree(tree) = results.try_recv().unwrap().outcome else {
                    panic!("no retry tree")
                };
                assert_eq!(tree.zones().any(|z| z.rect == button.rect), recovers);
            } else {
                assert_eq!(
                    calls,
                    if with_renderer {
                        vec![1, 2, 3]
                    } else {
                        vec![1, 3]
                    }
                );
                assert!(matches!(first, Outcome::Tree(_)));
            }
        }
    }

    #[test]
    fn shared_deadline_bounds_host_and_embedded_renderers_and_keeps_host_snapshot() {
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
                    renderers: HashMap::from([(
                        host_id,
                        vec![(hwnd_of(r1_id), r1_area), (hwnd_of(r2_id), r2_area)],
                    )]),
                    ..FakePartsEnv::new(
                        |clock: &mut Instant, hwnd: HWND, _area: Rect, deadline: Instant| {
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
                    )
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
                    renderers: HashMap::from([(webview_id, vec![(hwnd_of(renderer_id), window)])]),
                    ..FakePartsEnv::new(
                        |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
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
                    )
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
                    renderers: HashMap::from([
                        (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                        (app2_id, vec![(hwnd_of(rend2_id), inset_area)]),
                    ]),
                    ..FakePartsEnv::new(
                        |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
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
                    )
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
                    renderers: HashMap::from([
                        (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                        (warm_app_id, vec![(hwnd_of(warm_rend_id), inset_area)]),
                    ]),
                    ..FakePartsEnv::new(
                        |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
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
                    )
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
    fn inaccessible_host_and_renderer_do_not_retry_on_hover() {
        let window = rect(0, 0, 1000, 800);
        let (tx, rx) = channel();
        let (done_tx, done_rx) = channel();
        let mut calls = Vec::new();
        let mut env = FakePartsEnv {
            failure: ReadError::Inaccessible,
            renderers: HashMap::from([(80, vec![(hwnd_of(81), rect(200, 60, 1000, 800))])]),
            ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _: Rect, _: Instant| {
                calls.push(hwnd.0 as usize);
                None
            })
        };
        tx.send(test_parts_job(80, window, true)).unwrap();
        std::thread::scope(|scope| {
            let session = AtomicU64::new(0);
            let send = scope.spawn(move || {
                let first: Done = done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                tx.send(test_parts_job(80, window, false)).unwrap();
                // A separate prefetch acts as a barrier. Keep the queue live
                // until the worker has handled the intervening hover.
                tx.send(test_parts_job(90, window, true)).unwrap();
                let next = done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                assert_eq!(next.id, 90);
                first
            });
            parts_worker_with(&mut env, &rx, &done_tx, &session);
            let first = send.join().unwrap();
            assert!(matches!(first.outcome, Outcome::Nothing));
        });
        assert_eq!(env.retry_gaps, 0);
        assert_eq!(calls, [80, 81, 90]);
    }

    #[test]
    fn failed_host_and_renderer_snapshots_preserve_embedded_incompleteness() {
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
                    renderers: HashMap::from([(app_id, vec![(hwnd_of(rend_id), inset_area)])]),
                    ..FakePartsEnv::new(
                        |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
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
                    )
                };
                parts_worker_with(&mut env, &rx, &done_tx, session_ref);
                rend_calls
            });

            let prefetch_out = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();

            // 2. Both reads fail on hover, then the idle-gap retry recovers.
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
        assert!(matches!(
            hover_initial.outcome,
            Outcome::AwaitingClient(None)
        ));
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

    fn panel_retry(
        w: Rect,
        grid: &Arc<LumaGrid>,
        before: ZoneTree,
        after: ZoneTree,
        panels_first: bool,
        check: impl FnOnce(&mut ZoneSource),
    ) {
        let (mut source, children, done, jobs) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        source.request_at(1, w, Point { x: 400, y: 220 });
        let host = jobs.try_recv().unwrap();
        let native = children.try_recv().unwrap();
        finish(&done, &native, Stage::Children, Outcome::Tree(before));
        finish(&done, &host, Stage::Parts, Outcome::Nothing);
        source.poll();
        source.request_panels(1, w, grid, &[]);
        let scan = children.try_recv().unwrap();
        let panels = || {
            finish(
                &done,
                &scan,
                Stage::Panels,
                scan.picture.as_ref().unwrap().detect(w, 100),
            )
        };
        if panels_first {
            panels();
            source.poll();
        }
        finish(&done, &host, Stage::Parts, Outcome::Tree(after));
        source.poll();
        if !panels_first {
            panels();
            source.poll();
        }
        let mut job = children
            .try_recv()
            .expect("late controls must re-place the cuts");
        assert!(job.picture.is_none(), "must not scan the pixels twice");
        let combined = job.recompose.take().unwrap().place(w);
        finish(&done, &job, Stage::Panels, combined);
        source.poll();
        check(&mut source);
        assert!(!source.pending(1));
        assert!(jobs.try_recv().is_err());
        assert!(children.try_recv().is_err());
    }

    #[test]
    fn mixed_picture_keeps_late_documents_inside_and_below_children_in_either_order() {
        let w = rect(0, 0, 800, 600);
        let card = rect(300, 240, 700, 480);
        let grid = Arc::new(LumaGrid {
            size: w.size(),
            luma: (0..800 * 600)
                .map(|p| {
                    if card.contains(Point {
                        x: p % 800,
                        y: p / 800,
                    }) {
                        80
                    } else {
                        40
                    }
                })
                .collect(),
        });
        for (children, document, y, parent) in [
            (
                [rect(20, 100, 180, 260), rect(20, 340, 180, 420)],
                rect(30, 110, 170, 250),
                180,
                rect(20, 100, 180, 260),
            ),
            (
                [rect(60, 80, 220, 140), rect(420, 80, 580, 140)],
                rect(0, 150, 800, 600),
                350,
                w,
            ),
        ] {
            let children = children.map(child_zone);
            let doc = part(50_030, document, 2);
            for panels_first in [true, false] {
                let before = ZoneTree::new(w, children);
                let after = ZoneTree::new(w, [children[0], children[1], doc]);
                panel_retry(w, &grid, before, after, panels_first, |source| {
                    let tree = source.get(1).unwrap();
                    assert_eq!(default_hit(tree, 500, 300), card);
                    assert!(tree.snap_targets().any(|r| r == document));
                    let mut chain = tree.chain(Point { x: 80, y });
                    let mut level = snip_geometry::ZoneLevel::default();
                    assert_eq!(
                        level.build(&mut chain, ZoneScale::new(100)).unwrap().rect,
                        document
                    );
                    assert_eq!(level.wheel(&chain, 1).unwrap().rect, parent);
                });
            }
        }
    }

    #[test]
    fn sparse_toolbar_and_picture_panes_survive_either_reply_order() {
        let w = rect(0, 0, 1000, 800);
        let grid = Arc::new(LumaGrid {
            size: w.size(),
            luma: (0..1000 * 800)
                .map(|p| if p % 1000 < 250 { 24 } else { 28 })
                .collect(),
        });
        let child = Zone {
            rect: rect(0, 100, 1000, 800),
            kind: ZoneKind::Child,
            control: 0,
            depth: 1,
            raw_depth: 0,
        };
        let top = Zone {
            rect: rect(100, 30, 220, 80),
            kind: ZoneKind::Part,
            control: 50_000,
            ..child
        };
        for bounds in [
            None,
            Some(rect(0, 100, 984, 800)),
            Some(rect(16, 110, 984, 792)),
        ] {
            let client = bounds.unwrap_or(child.rect);
            let document = bounds.map(|rect| Zone {
                rect,
                control: 50_030,
                ..top
            });
            for panels_first in [true, false] {
                let before = ZoneTree::new(w, [child]);
                let after = ZoneTree::new(w, [child, top].into_iter().chain(document));
                panel_retry(w, &grid, before, after, panels_first, |source| {
                    let toolbar = Point { x: 150, y: 50 };
                    source.request_at(1, w, toolbar);
                    let tree = source.get(1).unwrap();
                    assert_eq!(
                        tree.chain(toolbar).last().unwrap().rect,
                        top.rect,
                        "panels first = {panels_first}"
                    );
                    assert_eq!(
                        tree.chain(Point { x: 100, y: 300 }).last().unwrap().rect,
                        rect(client.left, client.top, 250, client.bottom)
                    );
                    assert_eq!(
                        tree.chain(Point { x: 400, y: 220 }).last().unwrap().rect,
                        rect(250, client.top, client.right, client.bottom)
                    );
                    assert_eq!(source.cache[&1].inferred_panels, Some(2));
                });
            }
        }
    }

    #[test]
    fn still_sparse_retry_after_nothing_keeps_inferred_panels() {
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
                let (mut source, children_rx, done_tx, parts_rx) = source_with_parts();
                let session = source.session.clone();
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
                        renderers: HashMap::from([
                            (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                            (app2_id, vec![(hwnd_of(rend2_id), inset_area)]),
                        ]),
                        ..FakePartsEnv::new(
                            |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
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
                        )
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

    /// A host that already covers the renderer with a Document needs no second COM read.
    /// Return the retry flag and number of renderers with useful content.
    #[track_caller]
    fn document_coverage(
        window: Rect,
        renderer: (HWND, Rect),
        host: &[Zone],
        start: Instant,
    ) -> (bool, usize) {
        let WindowSnapshot::Done {
            embedded_incomplete,
            useful_renderers,
            ..
        } = snapshot_window_parts(
            WindowKind::Other,
            window,
            window,
            100,
            &mut Vec::new(),
            &[renderer],
            start,
            start + crate::uia::DEADLINE,
            || false,
            |target, _, _, _, _| {
                assert!(target.is_none(), "unexpected renderer snapshot");
                (Ok(complete(host.to_vec())), start)
            },
        )
        else {
            panic!("expected host snapshot");
        };
        (embedded_incomplete, useful_renderers)
    }

    #[test]
    fn overlapping_native_sibling_does_not_mark_bare_host_document_warm() {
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

        assert_eq!(
            document_coverage(
                window,
                (hwnd_of(99), inset_area),
                &cold_host,
                Instant::now()
            ),
            (true, 0),
            "overlapping siblings must not suppress a bare Document's cold retry"
        );

        // The worker retries and delivers the Document's own descendant once warm.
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
                    renderers: HashMap::from([(app_id, vec![(hwnd_of(rend_id), inset_area)])]),
                    ..FakePartsEnv::new(
                        |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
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
                    )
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
        let cold_host =
            snip_geometry::clip_parts_to_ancestors(window, &cold_raw, ZoneScale::new(100));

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
        let warm_host =
            snip_geometry::clip_parts_to_ancestors(window, &warm_raw, ZoneScale::new(100));

        let t0 = Instant::now();
        let renderer = (hwnd_of(98), inset_area);
        assert_eq!(
            document_coverage(window, renderer, &cold_host, t0),
            (true, 0),
            "a dropped native sibling's child does not belong to the Document"
        );
        assert_eq!(
            document_coverage(window, renderer, &warm_host, t0),
            (false, 1),
            "the Document's own descendant through an empty wrapper counts"
        );
    }

    #[test]
    fn sparse_layer_comparison_uses_the_display_floor_and_distinct_bounds() {
        let w = rect(0, 0, 800, 600);
        let narrow = part(50_014, rect(780, 100, 800, 500), 2);
        let edit = part(50_004, rect(12, 16, 788, 52), 2);
        let scale = &Placement::from(200);
        assert!(adds_levels(w, &[], scale, &[narrow], &[edit]));
        assert!(!adds_levels(
            w,
            &[],
            &Placement::from(100),
            &[narrow],
            &[edit]
        ));
        assert!(!adds_levels(w, &[], scale, &[edit], &[edit, edit]));
        assert!(!adds_levels(w, &[], scale, &[edit], &[]));
        let near = part(50_004, rect(13, 17, 787, 51), 3);
        assert!(!adds_levels(w, &[], scale, &[edit], &[edit, near]));
        let page = part(50_030, rect(0, 100, 800, 600), 1);
        let child = Zone {
            kind: ZoneKind::Child,
            control: 0,
            ..page
        };
        assert!(adds_levels(w, &[child], scale, &[], &[page]));
        assert!(!adds_levels(w, &[child], scale, &[page], &[child]));
        let separate = part(50_000, rect(40, 100, 260, 140), 2);
        let unrelated = part(50_004, rect(70, 18, 660, 50), 2);
        assert!(!adds_levels(w, &[], scale, &[edit], &[unrelated, separate]));
    }

    fn sparse_retry(
        w: Rect,
        area: Rect,
        point: Point,
        first: &[Zone],
        retry: &[Zone],
        prefetch: bool,
        child: Option<Zone>,
    ) -> (ZoneSource, Receiver<Job>, Sender<Done>) {
        let (mut source, children, done, rx) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        let session = source.session.clone();
        if prefetch {
            source.prefetch(1, w);
        } else {
            source.request_at(1, w, point);
        }
        source.prefetch(3, w);
        let mut calls = Vec::new();
        let mut env = FakePartsEnv {
            renderers: HashMap::from([(1, vec![(hwnd_of(2), area)])]),
            ..FakePartsEnv::new(|_: &mut Instant, hwnd: HWND, _, _| {
                let id = hwnd.0 as usize;
                calls.push(id);
                match id {
                    1 if calls.len() == 1 => None,
                    1 => Some(Vec::new()),
                    2 if calls.len() == 2 => {
                        if prefetch {
                            source.request_at(1, w, point);
                        }
                        Some(first.to_vec())
                    }
                    2 => Some(retry.to_vec()),
                    3 => {
                        source.parts = channel().0;
                        Some(Vec::new())
                    }
                    _ => unreachable!(),
                }
            })
        };
        parts_worker_with(&mut env, &rx, &done, &session);
        assert_eq!(calls, [1, 2, 1, 2, 3]);
        finish(
            &done,
            &children.try_recv().unwrap(),
            Stage::Children,
            Outcome::Tree(ZoneTree::new(w, child)),
        );
        source.poll();
        (source, children, done)
    }

    #[test]
    fn renderer_document_guides_the_single_pane_scan() {
        let w = rect(0, 0, 1000, 800);
        let child = Zone {
            kind: ZoneKind::Child,
            ..part(0, rect(0, 100, 1000, 800), 1)
        };
        let doc = part(50_030, rect(16, 110, 984, 792), 1);
        let point = Point { x: 400, y: 450 };
        let (mut source, children, done) =
            sparse_retry(w, child.rect, point, &[], &[doc], true, Some(child));
        source.request_panels(1, w, &short_divider(w), &[]);
        let job = children.try_recv().unwrap();
        finish(
            &done,
            &job,
            Stage::Panels,
            job.picture.as_ref().unwrap().detect(w, 100),
        );
        source.poll();
        assert_eq!(
            source.get(1).unwrap().chain(point).last().unwrap().rect,
            rect(250, 110, 984, 792)
        );
        assert!(!source.needs_panels(1));
        assert!(children.try_recv().is_err());
    }

    #[test]
    fn merged_button_becomes_and_stays_the_default_click_target() {
        let w = rect(0, 0, 800, 600);
        let point = Point { x: 400, y: 118 };
        let doc = part(50_030, w, 1);
        let pane = part(50_033, rect(382, 100, 418, 136), 2);
        let button = part(50_000, rect(383, 101, 417, 135), 3);
        let bare = &[doc, pane][..];
        let loaded = &[doc, pane, button][..];
        for (first, retry) in [(bare, loaded), (loaded, bare)] {
            let (source, _, _) = sparse_retry(w, w, point, first, retry, true, None);
            let mut chain = source.get(1).unwrap().chain(point);
            let pick = snip_geometry::ZoneLevel::default()
                .build(&mut chain, ZoneScale::new(100))
                .unwrap();
            assert_eq!(pick.rect, pane.rect);
            assert_eq!(pick.control, button.control);
        }
    }

    #[test]
    fn renderer_can_recover_an_edit_covering_most_of_the_window() {
        let w = rect(0, 0, 800, 600);
        let doc = part(50_030, w, 1);
        let edit = part(50_004, rect(16, 20, 784, 580), 2);
        let point = Point { x: 400, y: 300 };
        let (source, _, _) = sparse_retry(w, w, point, &[doc], &[doc, edit], true, None);
        assert_eq!(
            source.get(1).unwrap().chain(point).last().unwrap().rect,
            edit.rect
        );
    }

    #[test]
    fn webview_retry_keeps_old_and_new_controls_even_if_the_page_stays_sparse() {
        let w = rect(0, 0, 800, 600);
        let document = part(50_030, w, 1);
        let search = part(50_004, rect(12, 16, 788, 52), 2);
        let button = part(50_000, rect(12, 88, 148, 124), 2);
        let scrollbar = part(50_014, rect(792, 100, 800, 500), 2);
        let wrapper = part(50_033, rect(11, 87, 149, 125), 2);
        let wrapped = Zone { depth: 3, ..button };
        let horizontal = part(50_033, rect(11, 88, 149, 124), 2);
        let vertical = part(50_033, rect(12, 87, 148, 125), 2);
        let inset = rect(200, 0, 800, 600);
        let multiline = part(50_004, rect(216, 20, 784, 580), 2);
        for (area, first, retry, prefetch, target) in [
            (w, vec![], vec![document, search], false, search),
            (
                w,
                vec![document, horizontal, wrapped],
                vec![document, vertical, wrapped, search],
                true,
                search,
            ),
            (w, vec![document], vec![document, search], false, search),
            (
                w,
                vec![document, button],
                vec![document, wrapper, wrapped, search],
                true,
                search,
            ),
            (
                w,
                vec![document, wrapper, wrapped],
                vec![document, button, search],
                true,
                search,
            ),
            (
                w,
                vec![document, scrollbar],
                vec![document, search],
                false,
                search,
            ),
            (
                w,
                vec![document, button],
                vec![document, button, search],
                true,
                search,
            ),
            (
                w,
                vec![document, button, search],
                vec![document, button],
                true,
                search,
            ),
            (
                inset,
                vec![],
                vec![part(50_030, inset, 1), multiline],
                false,
                multiline,
            ),
        ] {
            let point = Point {
                x: 400,
                y: (target.rect.top + target.rect.bottom) / 2,
            };
            let (source, _, _) = sparse_retry(w, area, point, &first, &retry, prefetch, None);
            assert_eq!(source.needs_panels(1), area == w);
            let tree = source.get(1).unwrap();
            assert_eq!(
                tree.chain(point).last().unwrap().rect,
                target.rect,
                "{first:?}"
            );
            if prefetch {
                let p = Point { x: 60, y: 100 };
                let hit = *tree.chain(p).last().unwrap();
                assert_eq!(hit.control, button.control);
                assert_eq!(hit.rect.intersect(&button.rect), Some(button.rect));
            }
        }
    }

    #[test]
    fn full_window_webview_retry_accepts_36px_rows_and_fallback_parts_without_overwriting_panels() {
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
                let (mut source, children_rx, done_tx, parts_rx) = source_with_parts();
                let session = source.session.clone();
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
                        ..FakePartsEnv::new(
                            |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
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
                        )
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
        let window = rect(0, 0, 800, 600);
        let row = rect(100, 200, 200, 224);
        let group = |depth| part(50_026, row, depth);
        assert!(
            sparse(&ZoneTree::new(window, [group(1)])),
            "single 100x24 generic Group must not suppress panel inference"
        );

        let doc = part(50_030, window, 1);
        let two_rows = [
            doc,
            part(50_026, rect(12, 120, 788, 156), 2),
            part(50_026, rect(12, 156, 788, 192), 2),
        ];
        // Widths 100/96/104 are within 4 px of the first row, but span 8 px across the set.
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
        let cold: [(&str, &[Zone]); 4] = [
            ("single 100x24 Group", &[doc, group(2)]),
            ("nested duplicates", &[doc, group(2), group(3), group(4)]),
            ("only two rows", &two_rows),
            ("8 px width spread", &wide_spread_rows),
        ];
        for (name, parts) in cold {
            assert!(
                matches!(
                    host_document_state(window, parts, &[]),
                    HostDocument::Sparse
                ),
                "{name} inside a WebView2 Document must not suppress cold retry"
            );
        }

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
            let item = part(control, row, 2);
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
                    renderers: HashMap::from([
                        (app_id, vec![(hwnd_of(rend_id), inset_area)]),
                        (app2_id, vec![(hwnd_of(rend2_id), resized_inset)]),
                    ]),
                    ..FakePartsEnv::new(
                        |clock: &mut Instant, hwnd: HWND, _area: Rect, _deadline: Instant| {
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
                                            sender
                                                .send(test_parts_job(app_id, window, false))
                                                .unwrap();
                                        }
                                        Some(vec![part(50_030, inset_area, 1)])
                                    }
                                    // Call 2 (first hover's renderer call): overlay reacted to prefetch's
                                    // Later and queued a duplicate same-window hover that lands in the retry gap.
                                    2 => {
                                        if let Some(sender) = tx_from_worker.as_ref() {
                                            sender
                                                .send(test_parts_job(app_id, window, false))
                                                .unwrap();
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
                    )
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
        let client = child_zone(rect(131, 120, 2029, 1639));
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
        let bounds = rect(0, 117, 2000, 1300);
        let page = BrowserPage {
            bounds,
            zones: vec![part(50_030, bounds, 1)],
            native_count: 0,
            placement: 100.into(),
        };
        let tree = page
            .with_controls(
                window,
                vec![
                    part(50_018, rect(4, 0, 1862, 42), 1),
                    part(50_021, rect(0, 42, 2000, 82), 1),
                    part(50_000, rect(66, 85, 147, 114), 1),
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
        let page = BrowserPage {
            bounds: rect(131, 240, 2030, 1640),
            zones: vec![
                child_zone(rect(131, 120, 2029, 1639)),
                part(50_033, rect(131, 240, 2030, 1640), 1),
                part(50_030, rect(137, 240, 2024, 1634), 1),
                part(50_026, rect(423, 312, 850, 501), 1),
                part(50_000, rect(447, 409, 560, 450), 1),
            ],
            native_count: 1,
            placement: 150.into(),
        };
        let early = ZoneTree::at_scale(window, page.zones.iter().copied(), ZoneScale::new(150));
        let controls = vec![
            // The browser's root pane holds the page: left out.
            part(50_033, rect(131, 120, 2030, 1640), 1),
            part(50_033, rect(131, 120, 2030, 240), 1),
            part(50_021, rect(131, 180, 2030, 240), 1),
            part(50_000, rect(143, 186, 197, 234), 1),
            part(50_019, rect(179, 120, 563, 182), 1),
            // A second read of the page, scrolled: left out.
            part(50_026, rect(423, 300, 850, 489), 1),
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
            frame: None,
            reads: Arc::default(),
            stage: Stage::Parts,
            pointer: None,
            session: 0,
            id,
            window: rect(0, 0, 800, 600),
            wake: None,
            recompose: None,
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
        let (mut source, native, done_tx, requests) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        let window = rect(0, 0, 1200, 900);
        let interior = rect(64, 144, 1136, 836);
        let card = part(50_026, rect(160, 190, 450, 320), 1);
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
            placement: 100.into(),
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
            .map(|i| part(50_000, rect(i * 50, 40, i * 50 + 48, 88), 2))
            .collect();
        parts.push(child_zone(rect(0, 110, 1800, 1200)));
        assert!(sparse(&ZoneTree::new(w, parts.iter().copied())));
        parts.push(part(50_007, rect(40, 200, 800, 400), 3));
        assert!(!sparse(&ZoneTree::new(w, parts)));
    }

    #[test]
    fn a_short_browser_with_only_chrome_and_a_document_still_needs_page_parts() {
        // A 120 px header in a 720 px window exceeds the top eighth.
        // Neither the header nor the empty page is evidence of page content.
        let w = rect(-1200, 0, 0, 720);
        let page = rect(-1200, 120, 0, 720);
        let mut native = vec![
            part(50_040, rect(-1200, 0, 0, 120), 1),
            part(50_021, rect(-1200, 60, 0, 120), 1),
            part(50_000, rect(-1190, 66, -1142, 114), 1),
            part(50_030, page, 1),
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
            native: PanelNative {
                zones: Arc::from(native.as_slice()),
                original: None,
            },
            cards: Vec::new(),
        };
        let Outcome::Panels(tree, _, _) = job.detect(w, 100) else {
            panic!("no panels")
        };
        let inside = tree.chain(Point { x: -1100, y: 300 });
        assert_eq!(inside[1].rect, page);
        assert_eq!(inside[2].rect, rect(-1200, 120, -900, 720));
        native.push(part(50_026, rect(-1160, 150, -850, 330), 1));
        assert!(!sparse(&ZoneTree::new(w, native)));
    }

    #[test]
    fn a_late_panel_pass_cannot_replace_the_loaded_chromium_controls() {
        let (mut source, _jobs, done_tx, requests) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        let bounds = rect(0, 0, 800, 600);
        source.request(77, bounds, true);
        let job = requests.recv().unwrap();
        let editor = part(50_004, rect(160, 60, 780, 550), 1);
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
            Box::new(PanelLayout {
                panes: vec![inferred],
                native: PanelNative::default(),
                placement: 100.into(),
            })
            .place(bounds),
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
            native: PanelNative {
                zones: Arc::from([child_zone(surface)]),
                original: None,
            },
            cards: Vec::new(),
        };
        let Outcome::Panels(tree, _, _) = job.detect(window, 100) else {
            panic!("no panels")
        };
        let chain = tree.chain(Point { x: 25, y: 200 });
        assert_eq!(chain[1].rect, surface);
        assert_eq!(chain[2].rect, rect(0, 40, 200, 600));
    }

    #[test]
    fn pending_popup_defers_only_covered_panel_passes_until_the_final_bounds() {
        let window = rect(0, 0, 800, 600);
        let outer = rect(180, 0, 400, 600);
        let popup = rect(300, 0, 400, 600);
        let front = rect(380, 0, 640, 200);
        let other = rect(810, 0, 1200, 600);
        let grid = Arc::new(LumaGrid {
            size: window.size(),
            luma: (0..800 * 600)
                .map(|p| if p % 800 < 200 { 24 } else { 28 })
                .collect(),
        });
        for popup_first in [false, true] {
            let (mut source, jobs, tx, requests) = source_without_workers();
            source.windows_ahead();
            let req = requests.try_recv().unwrap();
            let list = [(1, front), (2, outer), (3, window), (4, other)]
                .into_iter()
                .map(|(id, bounds)| WindowInfo {
                    id,
                    bounds,
                    title: String::new(),
                })
                .collect();
            req.publish(&tx, Outcome::Windows(list, vec![], vec![(2, outer)]));
            source.begin_session(Arc::new(|| {}));
            let narrow = || req.publish(&tx, Outcome::Popups(crate::Hugged(vec![(2, popup)])));
            if popup_first {
                narrow();
                source.poll();
            }
            for (id, bounds) in [(1, front), (3, window), (4, other)] {
                let mut entry = Entry::new(bounds);
                entry.children = State::Done;
                entry.parts = State::Done;
                entry.panel_native = Some(PanelNative::default());
                source.cache.insert(id, entry);
            }
            assert!(source.needs_panels(1), "in front of popup");
            assert!(source.needs_panels(4), "outside popup");
            if !popup_first {
                assert!(!source.needs_panels(3));
                source.request_panels(3, window, &grid, &[front, outer]);
                assert!(jobs.try_recv().is_err());
                narrow();
                assert!(source.poll());
            }
            assert!(source.needs_panels(3));
            // A settled hover may still have the previous list until the next hit test.
            source.request_panels(3, window, &grid, &[front, outer]);
            source.request_panels(3, window, &grid, &[front, popup]);
            let job = jobs.try_recv().unwrap();
            assert!(jobs.try_recv().is_err());
            let picture = job.picture.as_ref().unwrap();
            assert_eq!(picture.above, [front, popup]);
            let mut old = test_parts_job(3, window, false);
            old.session = job.session.wrapping_sub(1);
            finish(&tx, &old, Stage::Panels, Outcome::Nothing);
            source.poll();
            assert!(source.pending(3));
            finish(&tx, &job, Stage::Panels, picture.detect(window, 100));
            assert!(source.poll());
            assert_eq!(
                source.get(3).unwrap().chain(Point { x: 25, y: 200 })[1].rect,
                rect(0, 0, 200, 600)
            );
            assert!(!source.needs_panels(3));
        }
    }

    #[test]
    fn sidebar_buttons_and_drawn_workspace_cards_are_selectable_together() {
        let w = rect(0, 0, 800, 600);
        let card = rect(300, 150, 700, 450);
        let button = part(50_000, rect(20, 100, 160, 180), 1);
        let next = child_zone(rect(20, 320, 160, 400));
        let tree = ZoneTree::new(w, [button, next]);
        assert!(!sparse(&tree), "no provider retry");
        let (tx, rx) = channel();
        finish(
            &tx,
            &test_parts_job(42, w, false),
            Stage::Parts,
            Outcome::Tree(tree),
        );
        let (native, _) = rx.recv().unwrap().panel_native.expect("drawn workspace");
        let grid = Arc::new(LumaGrid {
            size: w.size(),
            luma: (0..800 * 600)
                .map(|p| {
                    let at = Point {
                        x: p % 800,
                        y: p / 800,
                    };
                    if card.contains(at) || button.rect.contains(at) {
                        80
                    } else if at.x < 190 {
                        24
                    } else {
                        40
                    }
                })
                .collect(),
        });
        let job = PanelJob {
            bounds: w,
            grid,
            native,
            above: vec![],
            cards: vec![],
        };
        let Outcome::Panels(tree, _, _) = job.detect(w, 100) else {
            panic!("no panes")
        };
        let mut chain = tree.chain(Point { x: 500, y: 200 });
        let mut level = snip_geometry::ZoneLevel::default();
        assert_eq!(
            level.build(&mut chain, ZoneScale::new(100)).unwrap().rect,
            card
        );
        assert_eq!(level.wheel(&chain, 1).unwrap().rect, rect(190, 0, 800, 600));
        assert_eq!(level.wheel(&chain, -1).unwrap().rect, card);
        let path = tree.chain(Point { x: 80, y: 140 });
        assert_eq!(path.last().unwrap().control, button.control);
        assert_eq!(path.last().unwrap().rect, button.rect);
    }

    fn picture_layout(tree: &ZoneTree, panes: &[Rect]) -> Box<PanelLayout> {
        Box::new(PanelLayout {
            panes: panes.iter().map(|&r| part(50_033, r, 1)).collect(),
            native: PanelNative::from_tree(tree).unwrap(),
            placement: 100.into(),
        })
    }

    fn picture_tree(tree: &ZoneTree, panes: &[Rect]) -> ZoneTree {
        let Outcome::Panels(result, _, _) = picture_layout(tree, panes).place(tree.window().rect)
        else {
            unreachable!()
        };
        result
    }

    fn default_hit(tree: &ZoneTree, x: i32, y: i32) -> Rect {
        let mut chain = tree.chain(Point { x, y });
        snip_geometry::ZoneLevel::default()
            .build(&mut chain, ZoneScale::new(100))
            .unwrap()
            .rect
    }

    #[test]
    fn inferred_cards_respect_each_native_control_and_keep_the_gaps() {
        let w = rect(0, 0, 800, 600);
        let button = part(50_000, rect(20, 10, 160, 70), 1);
        let fill = rect(24, 14, 156, 66);
        let card = rect(20, 190, 160, 340);
        let rail = [
            part(50_000, rect(20, 100, 160, 160), 1),
            part(50_000, rect(20, 420, 160, 480), 1),
        ];
        let native = ZoneTree::new(w, [button, rail[0], rail[1]]);
        let layout = picture_layout(&native, &[fill, card]);
        let Outcome::Panels(tree, _, mut layout) = layout.place(w) else {
            unreachable!()
        };
        assert_eq!(default_hit(&tree, 80, 40), button.rect);
        assert_eq!(default_hit(&tree, 80, 250), card);
        layout.native = PanelNative::from_tree(&ZoneTree::new(w, rail)).unwrap();
        let Outcome::Panels(tree, _, _) = layout.place(w) else {
            unreachable!()
        };
        assert_eq!(
            default_hit(&tree, 80, 40),
            fill,
            "original cuts survive placement"
        );
    }

    #[test]
    fn picture_pass_preserves_overlapping_native_siblings() {
        let w = rect(0, 0, 800, 600);
        let front = child_zone(rect(40, 120, 180, 220));
        let tree = ZoneTree::new(
            w,
            [
                child_zone(rect(20, 100, 140, 180)),
                front,
                child_zone(rect(20, 320, 160, 400)),
            ],
        );
        assert_eq!(default_hit(&tree, 80, 150), front.rect);
        let placed = picture_tree(&tree, &[rect(300, 150, 700, 450)]);
        assert_eq!(default_hit(&placed, 80, 150), front.rect);
    }

    #[test]
    fn mixed_snap_starts_at_the_lit_button_and_keeps_drawn_card_edges() {
        let w = rect(0, 0, 800, 600);
        let button = rect(20, 100, 180, 260);
        let card = rect(300, 150, 700, 450);
        let native = ZoneTree::new(
            w,
            [
                part(50_000, button, 1),
                part(50_000, rect(20, 340, 180, 420), 1),
            ],
        );
        let tree = picture_tree(&native, &[rect(15, 95, 185, 265), card]);
        let targets: Vec<_> = tree.snap_targets().collect();
        assert_eq!(targets, [button, rect(20, 340, 180, 420), card]);
        for r in [button, card] {
            let press = Point { x: r.left, y: 180 };
            assert_eq!(default_hit(&tree, press.x, press.y), r);
            let start = snip_geometry::snap_start_point(press, 6, 28, &targets, |_, _| None);
            assert_eq!(start.x, Some(r.left));
        }
    }

    #[test]
    fn picture_pass_preserves_a_web_menu_over_a_deeper_sidebar() {
        let w = rect(279, 227, 2625, 1397);
        let menu = rect(291, 873, 699, 1334);
        let row = rect(300, 1282, 690, 1325);
        let check = rect(300, 1236, 690, 1279);
        let scale = ZoneScale::new(150);
        let native = ZoneTree::at_scale(
            w,
            [
                part(50_026, rect(279, 227, 711, 1397), 2),
                part(50_026, rect(279, 294, 710, 1330), 3),
                part(50_026, rect(291, 606, 695, 1330), 4),
                part(50_008, rect(291, 1122, 695, 1330), 5),
                part(50_026, menu, 2),
                part(50_009, menu, 3),
                part(50_026, menu, 4),
                part(50_011, row, 5),
                part(50_002, check, 5),
                part(50_000, rect(300, 400, 480, 480), 2),
            ],
            scale,
        );
        let card = rect(1100, 500, 1600, 850);
        let mut layout = picture_layout(&native, &[card]);
        layout.placement = 150.into();
        let Outcome::Panels(tree, _, _) = layout.place(w) else {
            unreachable!()
        };
        assert_eq!(default_hit(&tree, 1300, 700), card);
        for t in [&native, &tree] {
            let mut chain = t.chain(Point { x: 495, y: 1303 });
            let mut level = snip_geometry::ZoneLevel::default();
            assert_eq!(level.build(&mut chain, scale).unwrap().rect, row);
            assert_eq!(level.wheel(&chain, 1).unwrap().rect, menu);
            assert_eq!(
                t.chain(Point { x: 495, y: 1257 }).last().unwrap().rect,
                check
            );
        }
    }

    #[test]
    fn divider_keeps_native_hits_even_when_a_label_crosses_the_cut() {
        let w = rect(0, 0, 800, 600);
        let button = part(50_000, rect(20, 100, 160, 180), 1);
        let tree = ZoneTree::new(
            w,
            [
                part(50_020, rect(100, 110, 230, 160), 1),
                button,
                part(50_000, rect(20, 320, 160, 400), 1),
            ],
        );
        assert_eq!(default_hit(&tree, 120, 130), button.rect);
        let placed = picture_tree(&tree, &[rect(0, 0, 190, 600), rect(190, 0, 800, 600)]);
        assert_eq!(default_hit(&placed, 120, 130), button.rect);
    }

    #[test]
    fn a_divider_one_pixel_inside_the_buttons_keeps_both_panes() {
        let w = rect(0, 0, 800, 600);
        let left = rect(0, 0, 159, 600);
        let right = rect(159, 0, 800, 600);
        for height in [32, 60] {
            let button = part(50_000, rect(20, 100, 160, 100 + height), 1);
            let native = ZoneTree::new(
                w,
                [button, part(50_000, rect(20, 420, 160, 420 + height), 1)],
            );
            let tree = picture_tree(&native, &[left, right]);
            assert_eq!(default_hit(&tree, 80, 110), button.rect);
            assert_eq!(default_hit(&tree, 80, 300), left);
            assert_eq!(default_hit(&tree, 500, 300), right);
        }
    }

    #[test]
    fn buttons_and_labels_keep_the_existing_picture_targets() {
        let w = rect(0, 0, 800, 600);
        let card = rect(300, 150, 700, 450);
        let left = rect(0, 0, 190, 600);
        let right = rect(190, 0, 800, 600);
        for height in [32, 60] {
            let controls = [
                part(50_000, rect(20, 100, 160, 100 + height), 1),
                part(50_000, rect(20, 420, 160, 420 + height), 1),
            ];
            let with_labels = |labels: &[Rect]| {
                ZoneTree::new(
                    w,
                    controls
                        .into_iter()
                        .chain(labels.iter().map(|&r| part(50_020, r, 1))),
                )
            };
            let native = with_labels(&[
                rect(100, 250, 300, 280),
                rect(220, 100, 340, 132),
                rect(220, 420, 340, 452),
            ]);
            let tree = picture_tree(&native, &[left, right]);
            assert_eq!(default_hit(&tree, 80, 350), left);
            assert_eq!(default_hit(&tree, 500, 350), right);
            for label in [card, rect(302, 152, 698, 448)] {
                let tree = picture_tree(&with_labels(&[label]), &[card]);
                assert_eq!(default_hit(&tree, 500, 300), card);
            }
        }
    }

    #[test]
    fn only_chromium_reads_ask_for_the_web_properties() {
        assert!(matches!(view_of(WindowKind::Chromium), View::Pages));
        assert!(matches!(view_of(WindowKind::Taskbar), View::Groups));
        assert!(matches!(view_of(WindowKind::Other), View::Controls));
    }

    #[test]
    fn separate_native_targets_anywhere_open_an_extra_picture_pass_beside_a_free_third() {
        let w = rect(-800, -100, 0, 500);
        let a = child_zone(rect(-160, 0, -20, 60));
        let b = child_zone(rect(-160, 190, -20, 250));
        let rail = child_zone(rect(-180, -100, 0, 500));
        for y in [-50, 390] {
            let row = [
                child_zone(rect(-600, y, -440, y + 60)),
                child_zone(rect(-300, y, -180, y + 60)),
            ];
            assert_eq!(
                native_targets(w, false, row.into_iter()),
                Some(rect(-600, y, -180, y + 60))
            );
        }
        let middle = part(50_004, rect(-410, 140, -270, 200), 2);
        assert_eq!(
            native_targets(w, false, [rail, b, a].into_iter()),
            Some(rail.rect)
        );
        // Beside the stack and in the middle, or along both sides: a free third remains.
        assert_eq!(
            native_targets(w, false, [a, b, middle].into_iter()),
            Some(rect(-410, 0, -20, 250))
        );
        let left = child_zone(rect(-780, 190, -650, 250));
        assert_eq!(
            native_targets(w, false, [a, left].into_iter()),
            Some(rect(-780, 0, -20, 250))
        );
        // A picture viewer: floating buttons over its client-sized Image open no pass.
        let float = [
            part(50_000, rect(-480, -20, -320, 40), 2),
            part(50_000, rect(-480, 60, -320, 120), 2),
        ];
        assert!(native_targets(w, false, float.into_iter()).is_some());
        let image = part(50_006, rect(-800, -60, 0, 500), 1);
        let viewer = [image, float[0], float[1]];
        assert!(native_targets(w, false, viewer.into_iter()).is_none());
        // One target inside a wrapper is not two, and a grid of panels leaves no third.
        assert!(native_targets(w, false, [a, rail].into_iter()).is_none());
        let quarter = |l, t| child_zone(rect(l, t, l + 390, t + 290));
        let panels = [
            quarter(-800, -95),
            quarter(-400, -95),
            quarter(-800, 205),
            quarter(-400, 205),
        ];
        assert!(native_targets(w, false, panels.into_iter()).is_none());
    }

    #[test]
    fn wheel_only_content_keeps_the_same_picture_panes_as_an_empty_document() {
        let w = rect(0, 0, 800, 600);
        let grid = Arc::new(LumaGrid {
            size: w.size(),
            luma: (0..800 * 600)
                .map(|p| if p % 800 < 200 { 24 } else { 28 })
                .collect(),
        });
        let (tx, rx) = channel();
        let job = test_parts_job(42, w, false);
        let label = rect(300, 180, 600, 240);
        let detect = |control: Option<u16>| {
            let parts = control.map(|id| part(id, label, 2));
            let tree = ZoneTree::new(w, parts);
            if control.is_some() {
                assert!(!sparse(&tree), "no extra provider retry");
            }
            finish(&tx, &job, Stage::Parts, Outcome::Tree(tree));
            let (native, _) = rx.recv().unwrap().panel_native.unwrap();
            let picture = PanelJob {
                bounds: w,
                grid: grid.clone(),
                native,
                above: vec![],
                cards: vec![],
            };
            let Outcome::Panels(tree, count, _) = picture.detect(w, 100) else {
                panic!("missing panes")
            };
            assert_eq!(count, 2);
            let mut chain = tree.chain(Point { x: 400, y: 200 });
            let mut level = snip_geometry::ZoneLevel::default();
            let lit = level.build(&mut chain, ZoneScale::new(100)).unwrap();
            if let Some(id) = control {
                assert_eq!(level.wheel(&chain, -1).unwrap().control, id);
            }
            lit.rect
        };
        let empty = detect(None);
        assert_eq!(empty, rect(200, 0, 800, 600));
        for id in [50_020, 50_012, 50_014, 50_027, 50_038] {
            assert_eq!(detect(Some(id)), empty);
        }
    }

    #[test]
    fn a_label_only_browser_page_keeps_picture_fallback_when_controls_fail() {
        let w = rect(0, 0, 800, 600);
        let page = rect(0, 90, 800, 600);
        let label = part(50_020, rect(300, 180, 600, 240), 2);
        for outcome in [Outcome::Nothing, Outcome::Later, Outcome::Stale] {
            let (mut source, _, done, jobs) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            source.prefetch(42, w);
            let job = jobs.try_recv().unwrap();
            let tree = ZoneTree::new(w, [part(50_030, page, 1), label]);
            finish(&done, &job, Stage::Parts, Outcome::Page(tree, page));
            assert!(source.poll());
            assert!(!source.needs_panels(42));
            finish(&done, &job, Stage::Browser, outcome);
            assert!(source.poll());
            assert!(source.needs_panels(42));
            assert_eq!(source.get(42).unwrap().zones().last(), Some(label));
        }
    }

    #[test]
    fn sparse_window_gets_one_panel_pass_after_both_native_sources_finish() {
        let (mut source, jobs, done_tx, requests) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        let bounds = rect(0, 0, 800, 600);
        source.request_at(77, bounds, Point { x: 25, y: 200 });
        let job = jobs.recv().unwrap();
        let parts_job = requests.recv().unwrap();
        let button = part(50_000, rect(700, 0, 800, 36), 1);
        finish(
            &done_tx,
            &parts_job,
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
        let report = source.report(Instant::now(), Instant::now());
        assert_eq!((report.parts, report.panels), (1, 2));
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
                    runs.push((start.elapsed(), parts.ok().map(|s| s.parts)));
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
        let (mut source, _children_jobs, done_tx, parts_jobs) = source_with_parts();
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
    fn before_first_light_only_a_completed_control_can_beat_the_wake() {
        let w = rect(0, 0, 1000, 800);
        let child = child_zone(rect(250, 0, 1000, 800));
        let button = part(50_000, rect(280, 150, 660, 300), 2);
        let ready = ZoneTree::new(w, [child, button]);
        for (stage, reply, early) in [
            (
                Stage::Children,
                Outcome::Tree(ZoneTree::new(w, [child])),
                false,
            ),
            (
                Stage::Parts,
                Outcome::Tree(ZoneTree::new(w, [child])),
                false,
            ),
            (Stage::Parts, Outcome::Partial(ready.clone()), false),
            (Stage::Parts, Outcome::Retrying(ready.clone()), false),
            (Stage::Parts, Outcome::Tree(ready.clone()), true),
        ] {
            let (mut source, children, done, jobs) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            source.request(1, w, true);
            let native = children.try_recv().unwrap();
            let job = jobs.try_recv().unwrap();
            assert!(!source.poll_before_window(1, Point { x: 300, y: 210 }));
            let request = if stage == Stage::Children {
                &native
            } else {
                &job
            };
            finish(&done, request, stage, reply);
            assert_eq!(
                source.poll_before_window(1, Point { x: 300, y: 210 }),
                early
            );
            assert_eq!(source.get(1).unwrap().len() > 1, early);
            assert_eq!(source.poll(), !early);
            assert!(source.get(1).unwrap().len() > 1);
            assert!(!source.poll());
        }
    }

    #[test]
    fn before_first_light_a_page_is_ready_only_inside_its_current_interior() {
        let w = rect(0, 0, 1200, 900);
        let page = rect(64, 144, 1136, 836);
        let button = part(50_000, rect(180, 190, 450, 320), 2);
        let tree = ZoneTree::new(w, [part(50_030, rect(0, 80, 1200, 900), 1), button]);
        let body = Point { x: 200, y: 210 };
        for p in [
            body,
            Point { x: 64, y: 144 },
            Point { x: 1135, y: 835 },
            Point { x: 63, y: 210 },
            Point { x: 200, y: 143 },
            Point { x: 1136, y: 210 },
            Point { x: 200, y: 836 },
        ] {
            let (mut source, _children, done, jobs) = source_with_parts();
            source.begin_session(Arc::new(|| {}));
            source.request_at(77, w, body);
            let job = jobs.try_recv().unwrap();
            finish(&done, &job, Stage::Parts, Outcome::Page(tree.clone(), page));

            // A move after the request can put the pointer beside the toolbar.
            let inside = page.contains(p);
            assert_eq!(source.poll_before_window(77, p), inside);
            assert_eq!(source.poll(), !inside);
            assert_eq!(source.request_at(77, w, p), inside.then_some(page));
            assert!(
                jobs.try_recv().is_err(),
                "the browser read is already queued"
            );
            assert_eq!(
                source.get(77).unwrap().chain(body).last().unwrap().rect,
                button.rect
            );
        }
    }

    #[test]
    fn before_first_light_an_old_frame_cannot_release_a_new_native_pane() {
        let w = rect(0, 0, 800, 600);
        let moved = rect(50, 0, 850, 600);
        let button = part(50_000, rect(100, 100, 350, 260), 1);
        let pane = child_zone(rect(100, 80, 740, 540));
        let (mut source, children, done, jobs) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        source.request(1, w, true);
        let old = jobs.try_recv().unwrap();
        let _ = children.try_recv().unwrap();
        source.request(1, moved, true);
        let native = children.try_recv().unwrap();
        finish(
            &done,
            &old,
            Stage::Parts,
            Outcome::Tree(ZoneTree::new(w, [button])),
        );
        finish(
            &done,
            &native,
            Stage::Children,
            Outcome::Tree(ZoneTree::new(moved, [pane])),
        );
        assert!(!source.poll_before_window(1, Point { x: 300, y: 210 }));
        assert_eq!(source.get(1).unwrap().len(), 1);
        assert!(source.poll());
        assert_eq!(source.get(1).unwrap().len(), 2);
    }

    #[test]
    fn before_first_light_another_windows_reply_keeps_its_place_in_the_queue() {
        let w = rect(0, 0, 800, 600);
        let button = part(50_000, rect(100, 100, 350, 260), 1);
        let (mut source, _children, done, jobs) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        for id in [2, 1] {
            source.request(id, w, true);
            let job = jobs.try_recv().unwrap();
            finish(
                &done,
                &job,
                Stage::Parts,
                Outcome::Tree(ZoneTree::new(w, [button])),
            );
        }
        // Neither the first look nor a retry can skip the other window.
        for _ in 0..2 {
            assert!(!source.poll_before_window(1, Point { x: 300, y: 210 }));
            assert_eq!(source.get(1).unwrap().len(), 1);
            assert_eq!(source.get(2).unwrap().len(), 1);
        }
        assert!(source.poll());
        assert_eq!(source.get(1).unwrap().len(), 2);
        assert_eq!(source.get(2).unwrap().len(), 2);
        assert!(!source.poll());
    }

    #[test]
    fn only_a_running_parts_read_can_refine_a_lone_native_child() {
        let w = rect(0, 0, 1000, 800);
        let child = child_zone(rect(250, 0, 1000, 800));
        let (mut source, children, done, jobs) = source_with_parts();
        source.begin_session(Arc::new(|| {}));
        source.request(1, w, true);
        let native = children.try_recv().unwrap();
        let job = jobs.try_recv().unwrap();
        finish(
            &done,
            &native,
            Stage::Children,
            Outcome::Tree(ZoneTree::new(w, [child])),
        );
        assert!(source.poll());
        assert!(!source.refining_child(1), "queued");
        job.reads.started.fetch_add(1, Ordering::Relaxed);
        assert!(source.refining_child(1));
        assert!(!source.refining_child(2));
        let second = child_zone(rect(0, 0, 250, 800));
        source.cache.get_mut(&1).unwrap().tree = ZoneTree::new(w, [child, second]);
        assert!(!source.refining_child(1), "native peers");
        source.cache.get_mut(&1).unwrap().tree = ZoneTree::new(w, [child]);
        job.reads.finished.fetch_add(1, Ordering::Relaxed);
        assert!(!source.refining_child(1), "read ended");
        job.reads.started.fetch_add(1, Ordering::Relaxed);
        let next = part(50_000, rect(280, 150, 660, 300), 2);
        finish(
            &done,
            &job,
            Stage::Parts,
            Outcome::Tree(ZoneTree::new(w, [child, next])),
        );
        assert!(source.poll());
        assert!(!source.refining_child(1), "the tree is complete");
    }

    #[test]
    fn native_children_only_fill_a_bare_tree_during_a_host_retry() {
        let w = rect(0, 0, 1000, 800);
        let p = Point { x: 400, y: 220 };
        let child = Zone {
            rect: rect(250, 0, 1000, 800),
            kind: ZoneKind::Child,
            control: 0,
            depth: 1,
            raw_depth: 0,
        };
        let web = Zone {
            rect: rect(300, 180, 680, 260),
            kind: ZoneKind::Part,
            control: 50_000,
            ..child
        };
        let sidebar = Zone {
            rect: rect(20, 150, 220, 220),
            ..web
        };
        let hit = |source: &ZoneSource| source.get(1).unwrap().chain(p).last().unwrap().rect;
        for (populated, recovered) in [(true, false), (true, true), (false, false)] {
            for native_first in [true, false] {
                let (mut source, children, done, jobs) = source_with_parts();
                source.begin_session(Arc::new(|| {}));
                source.prefetch(1, w);
                let prefetch = jobs.try_recv().unwrap();
                let initial = if populated {
                    ZoneTree::new(w, [child, web])
                } else {
                    ZoneTree::new(w, [])
                };
                finish(&done, &prefetch, Stage::Parts, Outcome::Partial(initial));
                source.poll();
                assert_eq!(hit(&source), if populated { web.rect } else { w });
                source.request_at(1, w, p);
                let native = children.try_recv().unwrap();
                let retry = jobs.try_recv().unwrap();
                let send_native = || {
                    finish(
                        &done,
                        &native,
                        Stage::Children,
                        Outcome::Tree(ZoneTree::new(w, [child])),
                    )
                };
                let expected = if populated { web.rect } else { child.rect };
                if native_first {
                    send_native();
                    source.poll();
                    assert_eq!(hit(&source), expected, "while retrying");
                }
                let outcome = if recovered {
                    Outcome::Tree(ZoneTree::new(w, [child, web, sidebar]))
                } else {
                    Outcome::Nothing
                };
                finish(&done, &retry, Stage::Parts, outcome);
                source.poll();
                if !native_first {
                    send_native();
                    source.poll();
                }
                source.request_at(1, w, p);
                assert_eq!(hit(&source), expected);
                assert_eq!(
                    source
                        .get(1)
                        .unwrap()
                        .zones()
                        .any(|z| z.rect == sidebar.rect),
                    recovered
                );
                assert!(!source.pending(1));
                assert!(jobs.try_recv().is_err());
            }
        }
    }

    #[test]
    fn a_superseded_hover_cannot_undo_a_completed_prefetch() {
        let (mut source, children, done, jobs) = source_with_parts();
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
        let (mut source, _children_jobs, done_tx, parts_jobs) = source_with_parts();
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
        let (mut source, children_jobs, _done_tx, _parts_jobs) = source_with_parts();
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

    #[test]
    fn blocked_popup_cannot_delay_either_list_or_wake() {
        for cancel in [false, true] {
            let (mut source, _jobs, done, requests) = source_without_workers();
            let start = Instant::now();
            let session = source.session.clone();
            let busy = source.popup_busy.clone();
            let (send, popups) = channel();
            let (entered, started) = channel();
            let (release, blocked) = channel();
            let (notifier, wakes) = channel();
            let outer = rect(50, 50, 450, 350);
            let inner = rect(70, 70, 430, 330);
            let p = Point { x: 55, y: 55 };
            let wait = Duration::from_secs(3);
            let list_thread = std::thread::spawn({
                let session = session.clone();
                let done = done.clone();
                move || {
                    let mut first = true;
                    list_worker(requests, &done, &session, &send, || {
                        let hug = std::mem::take(&mut first).then(|| crate::Hug {
                            asked: vec![(7, outer)],
                            cards: vec![],
                        });
                        let list = if hug.is_some() {
                            vec![WindowInfo {
                                id: 7,
                                bounds: outer,
                                title: "PRIVATE_SENTINEL".into(),
                            }]
                        } else {
                            Vec::new()
                        };
                        (list, hug, true, WindowFrames::new())
                    });
                }
            });
            let reader = std::thread::spawn(move || {
                popup_worker(popups, &done, &session, &busy, |_, _| {
                    entered.send(()).unwrap();
                    let _ = blocked.recv();
                    crate::Hugged(vec![(7, inner)])
                });
            });
            source.windows_ahead();
            started.recv_timeout(wait).unwrap();
            source.begin_session(Arc::new(move || {
                let _ = notifier.send(());
            }));
            assert_eq!(listed_ids(&source), Some(vec![7]));
            assert!(source.card_pending_at(p));
            assert!(!source.card_pending_at(Point { x: 5, y: 5 }));
            let report = source.report(start, Instant::now());
            assert_eq!(report.phase, "accepted");
            assert!(report.popup_start.is_some() && report.popup_end.is_none());
            assert!(!report.to_string().contains("PRIVATE_SENTINEL"));
            if cancel {
                let wake = source.wake.clone().unwrap();
                source.end_session();
                source.begin_session(wake);
                source.request_windows();
                wakes
                    .recv_timeout(wait)
                    .expect("next wake before releasing old read");
                assert!(source.poll());
                let report = source.report(start, Instant::now());
                assert!(report.old_active);
                assert_eq!(report.windows, Some(0));
                assert_eq!(report.phase, "accepted");
                release.send(()).unwrap();
            } else {
                release.send(()).unwrap();
                wakes.recv_timeout(wait).unwrap();
                assert!(source.poll());
                assert!(!source.card_pending_at(p));
                assert_eq!(source.windows().unwrap()[0].bounds, inner);
                assert_eq!(source.report(start, Instant::now()).narrowed, Some(1));
            }
            drop(source);
            list_thread.join().unwrap();
            reader.join().unwrap();
        }
    }

    #[test]
    fn shell_cards_keep_their_own_targets_above_a_browser_after_delivery() {
        let work = rect(0, 0, 1800, 980);
        let start = rect(380, 200, 1120, 968);
        let phone = rect(1130, 200, 1390, 968);
        let search = rect(480, 180, 1320, 968);
        let window = |id, bounds| WindowInfo {
            id,
            bounds,
            title: String::new(),
        };
        for cards in [vec![start, phone], vec![search]] {
            let (mut source, _children, tx, requests) = source_without_workers();
            source.windows_ahead();
            let req = requests.recv().unwrap();
            let list = vec![window(7, Rect::default()), window(8, work)];
            req.publish(&tx, Outcome::Windows(list, vec![(7, work)], vec![]));
            source.begin_session(Arc::new(|| {}));
            let p = Point { x: 700, y: 500 };
            assert!(source.card_pending_at(p));
            req.publish(&tx, Outcome::Cards(vec![(7, cards.clone())]));
            assert!(source.poll());
            assert!(!source.card_pending_at(p));
            let bounds = crate::windows::cards_union(&cards).unwrap();
            assert_eq!(source.windows().unwrap()[0].bounds, bounds);
            for &target in &cards {
                let p = Point {
                    x: target.left + 70,
                    y: 500,
                };
                let hit = source
                    .windows()
                    .unwrap()
                    .iter()
                    .find(|w| w.bounds.contains(p))
                    .unwrap();
                assert_eq!(hit.id, 7);
                source.request_at(hit.id, hit.bounds, p);
                let chain = source.get(7).unwrap().chain(p);
                assert_eq!(chain.last().unwrap().rect, target);
            }
            let now = Instant::now();
            let report = source.report(now, now);
            assert_eq!(report.card_rects, Some(cards.len()));
            assert_eq!(report.hover_band, Some(true));
            source.request_at(8, work, Point { x: 100, y: 50 });
            assert_eq!(source.report(now, now).hover_band, Some(false));
        }
    }

    #[test]
    fn card_fit_waits_for_the_popup_look_in_either_order() {
        let outer = rect(0, 0, 500, 500);
        let popup = rect(10, 10, 200, 200);
        let wrong = rect(250, 250, 450, 450);
        for first in [false, true] {
            let (mut source, _, tx, requests) = source_without_workers();
            source.windows_ahead();
            let req = requests.recv().unwrap();
            let windows = vec![WindowInfo {
                id: 7,
                bounds: outer,
                title: String::new(),
            }];
            req.publish(
                &tx,
                Outcome::Windows(windows, vec![(7, outer)], vec![(7, outer)]),
            );
            let mut answers = [
                Outcome::Popups(crate::Hugged(vec![(7, popup)])),
                Outcome::Cards(vec![(7, vec![wrong])]),
            ];
            if first {
                answers.reverse();
            }
            for outcome in answers {
                req.publish(&tx, outcome);
            }
            source.begin_session(Arc::new(|| {}));
            assert_eq!(source.windows().unwrap()[0].bounds, popup);
            assert_eq!(
                source.report(Instant::now(), Instant::now()).rejected,
                Some(1)
            );
        }
    }

    #[test]
    fn unrelated_prefetch_failure_is_not_a_hover_failure() {
        let (mut source, _, _, _) = source_without_workers();
        source.begin_session(Arc::new(|| {}));
        let window = rect(0, 0, 500, 500);
        source.prefetch(10, window);
        let stats = &source.cache[&10].reads;
        stats.started.store(1, Ordering::Relaxed);
        stats.finished.store(1, Ordering::Relaxed);
        stats.failed.store(1, Ordering::Relaxed);
        source.request_at(20, window, Point { x: 10, y: 10 });
        let now = Instant::now();
        let report = source.report(now, now);
        assert_eq!(report.prefetch.unwrap().status, "com_error");
        assert_eq!(report.hover.unwrap().status, "queued");
    }

    /// The window list a worker made for `job`: one window, `id`.
    fn listed(job: &ListRequest, id: u64) -> Done {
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
        let (mut source, children, done, jobs) = source_without_workers();
        // An earlier session's list is not this one's.
        source.begin_session(Arc::new(|| {}));
        source.request_windows();
        done.send(listed(&jobs.try_recv().unwrap(), 1)).unwrap();
        assert!(source.poll());
        source.end_session();

        source.windows_ahead();
        assert_eq!(listed_ids(&source), None, "the last session's list is gone");
        let job = jobs.try_recv().expect("asked at the key press");
        assert!(job.progress.requested.get().is_some());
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
        assert_eq!(children.try_recv().unwrap().session, job.session);
    }

    #[test]
    fn a_late_window_list_needs_only_a_wake_after_the_worker_sends_it() {
        let (mut source, _children, done, jobs) = source_without_workers();
        source.windows_ahead();
        let early = jobs.try_recv().unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&wakes);
        source.begin_session(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }));
        source.request_windows();
        source.request_windows();
        assert!(jobs.try_recv().is_err());
        assert!(early.publish(&done, listed(&early, 7).outcome));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(source.poll());
        assert_eq!(listed_ids(&source), Some(vec![7]));
    }

    #[test]
    fn polling_before_the_first_frame_keeps_the_key_press_list() {
        let (mut source, _children, done, jobs) = source_without_workers();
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
        let (mut source, _children, done, jobs) = source_without_workers();
        source.windows_ahead();
        let early = jobs.try_recv().unwrap();
        source.begin_session(Arc::new(|| {}));
        assert_eq!(listed_ids(&source), None);
        source.request_windows();
        assert!(jobs.try_recv().is_err());
        assert!(early.progress.wake.get().is_some());
        // Simulate a later list which has lost the menu.
        done.send(listed(&early, 7)).unwrap();
        done.send(listed(&early, 8)).unwrap();
        assert!(source.poll());
        assert_eq!(listed_ids(&source), Some(vec![7]));
    }

    /// A key press whose capture never opens an overlay (an instant game recording, a
    /// failed freeze) leaves its list to no later session, even one that asks for none.
    #[test]
    fn a_window_list_asked_ahead_and_dropped_reaches_no_later_session() {
        let (mut source, _children, done, jobs) = source_without_workers();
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
        assert!(job.progress.requested.get().is_some());
        assert_ne!(job.session, stale.session);
    }

    /// A key press that opens no overlay leaves nothing behind, and one during an open
    /// session changes nothing.
    #[test]
    fn a_window_list_asked_ahead_never_reaches_another_session() {
        let (mut source, children, done, jobs) = source_without_workers();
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
        assert_eq!(children.try_recv().unwrap().session, fresh.session);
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
            let (mut source, children, done, jobs) = source_without_workers();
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
                outcome: Outcome::Windows(list, vec![(5, screen)], Vec::new()),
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
            tx.send(children.try_recv().unwrap()).unwrap();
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
        let (mut source, _children_jobs, _done_tx, _parts_jobs) = source_with_parts();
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
