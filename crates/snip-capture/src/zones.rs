//! Zones for Rectangle mode: the child windows and the UI Automation parts of a top-level
//! window, gathered off the overlay's thread.
//!
//! [`ZoneSource`] is what the overlay calls on every hover frame: [`ZoneSource::request_at`]
//! queues work ahead of [`ZoneSource::prefetch`], [`ZoneSource::poll`] collects replies
//! and [`ZoneSource::get`] returns the best tree so far.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect, WindowInfo, Zone, ZoneKind, ZoneScale, ZoneTree};
use snip_win::{is_shell_desktop, window_rect};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, FindWindowExW, GWL_STYLE, GetClassNameW, GetParent, GetSystemMetrics,
    GetWindowLongW, GetWindowThreadProcessId, IsWindowVisible, SM_CMONITORS, WS_VISIBLE,
};
use windows::core::{BOOL, w};

use crate::LumaGrid;
use crate::uia::{ReadError, Snapshot, View};
use crate::windows::{WindowFrame, WindowFrames, virtual_screen_bounds};
use crate::zone_progress::{Progress, Reads, ZoneReport};

/// The smallest child window offered, in pixels on each side.
const MIN_CHILD_PX: u32 = 8;

/// The child windows of top-level window `hwnd`: visible, at least [`MIN_CHILD_PX`] on each
/// side, each clipped to its parent's visible bounds (the top-level window's visible
/// frame, as [`crate::window_snapshot`] gives it). Physical pixels on the virtual screen
/// when the process is per-monitor DPI aware.
///
/// In [`ZoneTree`] order: a child window later in the list is on top of an earlier one it
/// overlaps. The top-level window may have hidden itself since the picture was frozen.
fn child_zones_in(hwnd: HWND, window: Rect) -> Vec<Zone> {
    collect_children(hwnd, window, false).0
}

/// [`child_zones_in`] plus any visible descendant `Chrome_RenderWidgetHostHWND` renderers
/// (such as WebView2 hosted inside a WPF/Win32 window), topmost first (as `EnumChildWindows`
/// enumerates them).
fn child_zones_and_renderers(hwnd: HWND, window: Rect) -> (Vec<Zone>, Vec<(HWND, Rect)>) {
    collect_children(hwnd, window, true)
}

fn collect_children(
    hwnd: HWND,
    window: Rect,
    collect_renderers: bool,
) -> (Vec<Zone>, Vec<(HWND, Rect)>) {
    // SAFETY: plain read-only query.
    let top_visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let mut state = ChildState {
        top: hwnd,
        window,
        top_visible,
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

struct ChildState {
    top: HWND,
    window: Rect,
    top_visible: bool,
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
        let visible = if self.top_visible {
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
        || snip_win::class_is(h, &["Chrome_RenderWidgetHostHWND"]),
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

fn send_job(worker: &Sender<Job>, job: Job, progress: &Progress) -> bool {
    if worker.send(job).is_err() {
        progress.worker_lost.store(true, Ordering::Relaxed);
        return false;
    }
    true
}

impl Job {
    fn new(
        stage: Stage,
        session: u64,
        id: u64,
        window: Rect,
        wake: Option<Wake>,
        reads: Arc<Reads>,
    ) -> Self {
        Self {
            frame: None,
            reads,
            stage,
            pointer: None,
            session,
            id,
            window,
            wake,
            picture: None,
            recompose: None,
            ahead: false,
        }
    }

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
        let visible = snip_win::extended_frame(hwnd).unwrap_or(raw);
        visible == self.window
            || (visible.intersect(&self.window) == Some(self.window)
                && crate::windows::may_be_clear_margin(hwnd, raw, visible))
    }
}

// Keep the worker's decision with the snapshot across late replies. Sparse trees
// keep their placement and label merging.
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
            // Keep the worker's immutable tree only for the native target fallback.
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
    tree.zones().skip(1).any(|z| {
        matches!(z.kind, ZoneKind::Part | ZoneKind::Layer)
            && z.control != 50_030
            && !fills_client(tree.window().rect, z.rect)
    })
}

/// Ignore title-bar controls and near-full client surfaces when deciding
/// whether an app exposes its layout. Chromium can have dozens of toolbar
/// buttons before it exposes the first page control. Worker threads only.
fn sparse(tree: &ZoneTree) -> bool {
    sparse_interior(tree, false)
}

// Keep the common x and y intervals independently. An empty interval
// means two targets are separate, even with a wrapper around both.
fn target_rects(
    window: Rect,
    zones: impl Iterator<Item = Zone>,
    common: &mut Rect,
) -> impl Iterator<Item = Rect> {
    zones.filter_map(move |z| {
        let r = z.rect;
        if z.wheel_only()
            || fills_client(window, r)
            || page_surface(window, &z)
            || r.bottom.abs_diff(window.top) <= window.height() / 8
            || r.top.abs_diff(window.bottom) <= window.height() / 8
        {
            return None;
        }
        common.left = common.left.max(r.left);
        common.top = common.top.max(r.top);
        common.right = common.right.min(r.right);
        common.bottom = common.bottom.min(r.bottom);
        Some(r)
    })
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
    let mut common = window;
    for r in target_rects(window, zones, &mut common) {
        let span = bounds.map_or(r, |b| b.union(&r));
        if !vertical(span) && !horizontal(span) {
            return None;
        }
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
// wherever they sit: along one edge, or anywhere when they leave at least a third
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
    let mut common = window;
    let targets: Vec<_> = target_rects(window, zones, &mut common).collect();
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

/// Zones for one overlay session. Four workers list windows, narrow popups, list
/// children and query UI Automation so a slow app cannot stall the other queues.
/// Start at launch to warm up COM and UI Automation. Call only from the overlay thread.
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

    fn request(&mut self, id: u64, window: Rect) {
        self.request_inner(id, window, None);
    }

    /// Asks for the parts at `p`. A returned page interior needs another
    /// request when the pointer leaves it, even inside the same window.
    pub fn request_at(&mut self, id: u64, window: Rect, p: Point) -> Option<Rect> {
        self.last_hover = Some(id);
        self.request_inner(id, window, Some(p))
    }

    fn request_inner(&mut self, id: u64, window: Rect, p: Option<Point>) -> Option<Rect> {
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
            pointer: p,
            ..Job::new(
                stage,
                session,
                id,
                window,
                wake.clone(),
                entry.reads.clone(),
            )
        };
        if entry.children == State::NotAsked {
            entry.children = State::Waiting;
            send_job(
                &self.children,
                job(Stage::Children, &self.wake),
                &self.progress,
            );
        }
        let ahead = entry.parts == State::Waiting && entry.parts_ahead;
        if let Some(page) = entry.page {
            if p.is_some_and(|p| page.contains(p)) {
                return Some(page);
            }
            if entry.parts != State::Waiting {
                entry.parts = State::Waiting;
                send_job(&self.parts, job(Stage::Browser, &self.wake), &self.progress);
            }
        } else if entry.parts == State::NotAsked || ahead || entry.retry_on_hover {
            entry.parts = State::Waiting;
            entry.parts_ahead = false;
            entry.retry_on_hover = false;
            send_job(&self.parts, job(Stage::Parts, &self.wake), &self.progress);
        }
        None
    }

    /// Asks ahead for the UI Automation parts (with the child windows) of top-level window
    /// `id` whose visible frame is `window`, before the pointer gets there: the worker takes
    /// it only while no [`ZoneSource::request_at`] waits, and a request for it then is taken at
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
        let frame = self
            .frames
            .get()
            .and_then(|frames| frames.get(&id))
            .copied();
        let reads = entry.reads.clone();
        let job = Job {
            frame,
            ahead: true,
            ..Job::new(
                Stage::Parts,
                self.session.load(Ordering::Relaxed),
                id,
                window,
                self.wake.clone(),
                reads,
            )
        };
        send_job(&self.parts, job, &self.progress);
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
            self.request(id, window);
            return;
        }
        let reads = Arc::default();
        let job = Job::new(
            Stage::Panels,
            self.session.load(Ordering::Relaxed),
            id,
            entry.window,
            self.wake.clone(),
            reads,
        );
        let job = Job {
            picture: Some(PanelJob {
                grid: Arc::clone(grid),
                bounds,
                above: above.to_vec(),
                native: native.clone(),
                cards: Vec::new(),
            }),
            ..job
        };
        entry.panels = if send_job(&self.children, job, &self.progress) {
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
    /// (`find_cards`). Once a session; called once the picture is read back,
    /// never from a mouse move. [`ZoneSource::windows`] has the narrowed list after a
    /// [`ZoneSource::poll`] that returned true: one spanning its monitor is out of reach
    /// until then, and stays so if no card is found.
    pub fn request_cards(&mut self, bounds: Rect, grid: &Arc<LumaGrid>) {
        if !self.needs_cards() {
            return;
        }
        let reads = Arc::default();
        let job = Job::new(
            Stage::Cards,
            self.session.load(Ordering::Relaxed),
            0,
            Rect::default(),
            self.wake.clone(),
            reads,
        );
        let job = Job {
            picture: Some(PanelJob {
                grid: Arc::clone(grid),
                bounds,
                above: Vec::new(),
                native: PanelNative::default(),
                cards: self.cards.clone(),
            }),
            ..job
        };
        self.cards_state = if send_job(&self.children, job, &self.progress) {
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
                    recompose: Some(layout),
                    ..Job::new(
                        Stage::Panels,
                        done.session,
                        done.id,
                        done.window,
                        self.wake.clone(),
                        entry.reads.clone(),
                    )
                };
                if send_job(&self.children, job, &self.progress) {
                    entry.panels = State::Waiting;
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
fn finish(done: &Sender<Done>, job: &Job, outcome: Outcome) -> bool {
    let panel_native = match &outcome {
        Outcome::Tree(tree)
        | Outcome::Partial(tree)
        | Outcome::Retrying(tree)
        | Outcome::Page(tree, _)
            if job.stage != Stage::Panels =>
        {
            PanelNative::from_tree(tree)
                .map(|native| (native, job.stage != Stage::Children && has_real_parts(tree)))
        }
        _ => None,
    };
    let sent = done
        .send(Done {
            session: job.session,
            id: job.id,
            window: job.window,
            stage: job.stage,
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
            if !finish(done, &job, outcome) {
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
            if job.session == session.load(Ordering::Relaxed) && !finish(done, &job, outcome) {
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
        if !finish(done, &job, Outcome::Tree(tree)) {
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
        ahead: true,
        ..Job::new(
            Stage::Browser,
            page.session,
            page.id,
            page.window,
            page.wake.clone(),
            page.reads.clone(),
        )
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
                        && !finish(done, &old, Outcome::Later)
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
                    && !finish(done, &old, Outcome::Later)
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
#[expect(
    clippy::too_many_arguments,
    reason = "the host and embedded renderers share one deadline and yield callback"
)]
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
            if !finish(done, &job, outcome) {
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
            if job.session == session.load(Ordering::Relaxed) && !finish(done, &job, outcome) {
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
                    if !finish(done, &job, Outcome::Stale) {
                        return;
                    }
                    continue;
                }
                if !finish(done, &job, Outcome::Page(tree, page)) {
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
            if !finish(done, &job, Outcome::Stale) {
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
                if !finish(done, &job, outcome) {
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
                if !finish(done, &job, Outcome::Later) {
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
        if !waiting_for_host && !finish(done, &job, outcome) {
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
            && !finish(done, &job, Outcome::Nothing)
        {
            return;
        }
        if !idle && retry_read {
            taken.1.remove(&(job.id, job.window));
            if !finish(done, &job, Outcome::RetryOnHover) {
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
                if !finish(done, &job, Outcome::Stale) {
                    return;
                }
                continue;
            }
            if waiting_for_host {
                let outcome = match second {
                    WindowSnapshot::Done { tree, .. } => Outcome::Tree(tree),
                    _ => Outcome::Nothing,
                };
                if job.session == session.load(Ordering::Relaxed) && !finish(done, &job, outcome) {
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
                        && !finish(done, &job, Outcome::Tree(tree))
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
                && !finish(done, &job, Outcome::Nothing)
            {
                return;
            }
        }
    }
}

#[cfg(test)]
#[path = "zones_scorecard.rs"]
mod scorecard;

#[cfg(test)]
mod tests;
