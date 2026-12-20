//! The windows on screen, for Window mode.

use std::borrow::Cow;

use crate::LumaGrid;
use snip_geometry::{Rect, WindowInfo};
use snip_win::ShellSurface;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow,
    GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TRANSPARENT, WS_POPUP, WS_THICKFRAME,
};
use windows::core::{BOOL, PCWSTR, w};

/// State passed into the `EnumWindows` callback for full window info.
struct CollectState {
    virtual_screen: Option<Rect>,
    windows: Vec<WindowInfo>,
    frames: Option<WindowFrames>,
    /// Id and bounds of windows that may hold a clear margin, for [`Hug::run`].
    clear_margin: Vec<(u64, Rect)>,
}

/// GetWindowRect before DWM, popup or card trimming. Visibility deliberately
/// isn't part of the identity: launchers may hide when the overlay takes focus.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WindowFrame {
    pub raw: Rect,
    pub thread: u32,
    pub process: u32,
}

impl WindowFrame {
    pub fn read(h: HWND, raw: Rect) -> Self {
        let mut process = 0;
        // SAFETY: the process out pointer lives throughout this read-only query.
        let thread = unsafe { GetWindowThreadProcessId(h, Some(&raw mut process)) };
        Self {
            raw,
            thread,
            process,
        }
    }
}

pub(crate) type WindowFrames = std::collections::HashMap<u64, WindowFrame>;

/// State passed into the `EnumWindows` callback for bounds-only snapshots (magnetic edges).
struct CollectRectsState {
    virtual_screen: Option<Rect>,
    rects: Vec<Rect>,
}

/// The top-level windows that are visible, not cloaked (such as windows on other virtual
/// desktops) and not minimised, front to back. Bounds are the visible frame without the
/// shadow, in physical pixels when the process is per-monitor DPI aware. A frameless popup
/// whose bounds also hold a clear margin (the taskbar's overflow of hidden icons and other
/// Windows 11 XAML flyouts) is narrowed to what it shows, as its UI Automation parts give it
/// ([`Hug::run`]); only such windows cost that look.
///
/// Titles are not read: [`title_of`] reads the one a caller shows.
pub fn window_snapshot() -> Vec<WindowInfo> {
    let (mut windows, hug) = window_snapshot_quick();
    if let Some(hug) = hug {
        hug.run().apply(&mut windows);
    }
    windows
}

/// [`window_snapshot`] without its look at what frameless popups show: such a window keeps
/// its own bounds, and the [`Hug`] that narrows it comes along (`None` when there is none),
/// to be run off the caller's thread so the look (up to 150 ms per window, from other
/// processes) holds up nothing.
///
/// A shell band window (the Search panel, Start, a jump list: [`shell_band_windows`]) is
/// narrowed instead to the card it shows in the frozen picture ([`Hug::cards`]); until
/// then it keeps its box, but for one spanning its monitor ([`listed_bounds`]).
///
/// No title is read (each one a `GetWindowTextW` and a `String` before the first frame):
/// [`title_of`] reads the one the breadcrumb or Narrator asks for.
pub fn window_snapshot_quick() -> (Vec<WindowInfo>, Option<Hug>) {
    let (list, hug, _) = window_snapshot_status();
    (list, hug)
}

/// Keep partial enumeration results usable while reporting a failed enumeration.
pub(crate) fn window_snapshot_status() -> (Vec<WindowInfo>, Option<Hug>, bool) {
    let (list, hug, ok, _) = enumerate_windows(false);
    (list, hug, ok)
}

/// Only the asynchronous zones workers need the original window identities.
pub(crate) fn enumerate_windows(
    track_frames: bool,
) -> (Vec<WindowInfo>, Option<Hug>, bool, WindowFrames) {
    let mut state = CollectState {
        frames: track_frames.then(|| WindowFrames::with_capacity(32)),
        virtual_screen: virtual_screen_bounds(),
        windows: Vec::with_capacity(32),
        clear_margin: Vec::new(),
    };
    // SAFETY: the callback only accesses `state`, which outlives the call. A failed
    // enumeration leaves what was collected so far.
    let ok = unsafe { EnumWindows(Some(collect), LPARAM((&raw mut state) as isize)) }.is_ok();
    let CollectState {
        virtual_screen,
        mut windows,
        mut frames,
        clear_margin,
    } = state;
    let shell = shell_in_front();
    // The new Search panel (and quick settings) of `ShellHost.exe` is a frameless popup over
    // its whole monitor whose UI Automation parts miss the panel's own edges: Hug's look
    // stands until the picture gives the card.
    let mut cards: Vec<(u64, Rect)> = clear_margin
        .iter()
        .filter(|&&(id, _)| {
            shell && snip_win::shell_surface_of(id as isize) == Some(ShellSurface::ShellHost)
        })
        .filter_map(|&(id, bounds)| {
            let work = snip_win::work_area_of(bounds).unwrap_or(bounds);
            Some((id, bounds.intersect(&work)?))
        })
        .collect();
    let band: Vec<(HWND, Rect)> = shell_band_windows(shell)
        .filter(|&h| shown(h))
        .filter_map(|h| {
            let (raw, bounds) = describe(h, virtual_screen)?;
            if let Some(frames) = &mut frames {
                frames.insert(h.0 as usize as u64, WindowFrame::read(h, raw));
            }
            Some((h, bounds))
        })
        .collect();
    let helpers = start_helpers(&band, |h| snip_win::shell_surface_of(h.0 as isize));
    let band = band
        .into_iter()
        .zip(helpers)
        .filter(|&(_, helper)| !helper)
        .map(|((h, bounds), _)| {
            let id = h.0 as usize as u64;
            // UI Automation has nothing on these: the picture narrows them.
            cards.push((id, bounds));
            listed_window(
                id,
                listed_bounds(bounds, snip_win::monitor_bounds_of(bounds)),
            )
        })
        .collect::<Vec<_>>();
    put_in_front(&mut windows, band, |a, b| a.id == b.id);
    let asked = clear_margin;
    let hug = (!asked.is_empty() || !cards.is_empty()).then_some(Hug { asked, cards });
    (windows, hug, ok, frames.unwrap_or_default())
}

/// The frameless popups of a [`window_snapshot_quick`] that may show less than their bounds
/// (each by id, with those bounds), for [`Hug::run`], and its shell band windows, each by
/// id with its box, for [`Hug::cards`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hug {
    pub(crate) asked: Vec<(u64, Rect)>,
    pub(crate) cards: Vec<(u64, Rect)>,
}

/// What [`Hug::run`] found: the windows narrowed to what they show, by id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hugged(pub Vec<(u64, Rect)>);

impl Hug {
    /// Looks at what each window shows through UI Automation. Blocks, for up to 150 ms per
    /// window: call it off the UI thread.
    pub fn run(mut self) -> Hugged {
        if !self.keep_others() {
            return Hugged::default();
        }
        // The caller's COM apartment is unknown. Pass just ids and bounds to
        // the MTA thread, narrowing the same list down to the changed windows.
        std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    snip_win::with_mta(|| match crate::uia::Client::new() {
                        Ok(client) => self.narrowed(&client, || true),
                        Err(_) => Hugged::default(),
                    })
                })
                .join()
                .unwrap_or_default()
        })
    }

    /// [`Hug::run`] on a thread already in COM's multithreaded apartment that keeps
    /// `client` from one call to the next: made here the first time a window needs a
    /// look (and again after a failure), so the look starts without a new thread and a
    /// new client each time.
    pub(crate) fn run_on(
        mut self,
        client: &mut Option<crate::uia::Client>,
        current: impl Fn() -> bool,
        reads: &std::sync::Arc<crate::zone_progress::Reads>,
    ) -> Hugged {
        if !self.keep_others() {
            return Hugged::default();
        }
        if client.is_none() {
            *client = crate::uia::Client::new().ok();
        }
        match client {
            Some(client) => {
                client.reads = Some(reads.clone());
                self.narrowed(client, current)
            }
            None => {
                reads
                    .no_client
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                Hugged::default()
            }
        }
    }

    /// True when shell band windows wait for the frozen picture ([`Hug::cards`]).
    pub fn wants_picture(&self) -> bool {
        !self.cards.is_empty()
    }

    /// Narrows each shell window to the cards it shows in `grid` (Start with its phone
    /// panel: the pair), the frozen picture of `bounds` (as the frozen screen's luma read
    /// back). One whose card is not found
    /// is left out of the answer: a panel keeps its box, and one spanning its monitor
    /// stays out of reach ([`listed_bounds`]). Scans each window's box in the picture (a
    /// whole work area for Start): call it off the UI thread.
    pub fn cards(&self, grid: &LumaGrid, bounds: Rect) -> Hugged {
        Hugged(
            find_cards(&self.cards, grid, bounds)
                .into_iter()
                .filter_map(|(id, cards)| Some((id, cards_union(&cards)?)))
                .collect(),
        )
    }

    /// The shell band windows, for the zone worker, which narrows them once the overlay
    /// has the frozen picture.
    pub(crate) fn take_cards(&mut self) -> Vec<(u64, Rect)> {
        std::mem::take(&mut self.cards)
    }

    /// Leaves out Facet's own windows and the shell's desktop; true when any is left.
    fn keep_others(&mut self) -> bool {
        let own = std::process::id();
        self.asked.retain(|&(id, _)| {
            let h = HWND(id as usize as *mut core::ffi::c_void);
            let mut pid = 0u32;
            // SAFETY: `pid` is a valid out pointer.
            unsafe { GetWindowThreadProcessId(h, Some(&raw mut pid)) };
            pid != own && !is_shell_desktop(h)
        });
        !self.asked.is_empty()
    }

    fn narrowed(mut self, client: &crate::uia::Client, current: impl Fn() -> bool) -> Hugged {
        self.asked.retain_mut(|(id, bounds)| {
            if !current() {
                return false;
            }
            let h = HWND(*id as usize as *mut core::ffi::c_void);
            let Some(shown) = client
                .part_rects(h)
                .and_then(|parts| shown_bounds(*bounds, parts))
            else {
                return false;
            };
            *bounds = shown;
            true
        });
        Hugged(self.asked)
    }
}

impl Hugged {
    /// Narrows the windows of `windows` it names to what they show.
    pub fn apply(&self, windows: &mut [WindowInfo]) {
        for w in windows.iter_mut() {
            if let Some(&(_, shown)) = self.0.iter().find(|(id, _)| *id == w.id) {
                w.bounds = shown;
            }
        }
    }

    /// Takes the cards `found` in the picture ([`Hug::cards`]) over UI Automation's look
    /// for the same windows, where they fit it ([`card_fits`]).
    pub fn take_cards(&mut self, found: Hugged) {
        self.apply_cards(found);
    }

    pub(crate) fn apply_cards(&mut self, found: Hugged) -> usize {
        let mut accepted = 0;
        for (id, card) in found.0 {
            let look = self.0.iter().find(|(l, _)| *l == id).map(|&(_, r)| r);
            if card_fits(card, look) {
                self.0.retain(|(l, _)| *l != id);
                self.0.push((id, card));
                accepted += 1;
            }
        }
        accepted
    }
}

/// True when `card`, traced on the foot of a window's box, is that window's own and not
/// another's in the same place: two of `ShellHost.exe`'s popups (media over quick
/// settings) share a box, and the foot holds only the lower one's card. It is a window's
/// own when nothing else tells (no `look`, or an empty one: [`listed_bounds`]), or when it
/// holds UI Automation's `look` of the window or sits inside it.
pub(crate) fn card_fits(card: Rect, look: Option<Rect>) -> bool {
    let holds = |outer: Rect, inner: Rect| {
        outer.left <= inner.left
            && outer.top <= inner.top
            && outer.right >= inner.right
            && outer.bottom >= inner.bottom
    };
    match look {
        None => true,
        Some(look) if look.is_empty() => true,
        Some(look) => holds(card, look) || holds(look, card),
    }
}

/// The cards each of the shell windows `cards` (id and box) shows in `grid`, the picture
/// of `bounds`, the first one first, for those where any is found ([`crate::panels::band_cards`]).
pub(crate) fn find_cards(
    cards: &[(u64, Rect)],
    grid: &LumaGrid,
    bounds: Rect,
) -> Vec<(u64, Vec<Rect>)> {
    cards
        .iter()
        .filter_map(|&(id, window)| {
            let scale = snip_win::scale_percent_of(window);
            let found = crate::panels::band_cards(grid, bounds, window, scale);
            (!found.is_empty()).then_some((id, found))
        })
        .collect()
}

/// The union of a window's cards ([`find_cards`]): its bounds as a zone.
pub(crate) fn cards_union(cards: &[Rect]) -> Option<Rect> {
    cards.iter().copied().reduce(|a, b| a.union(&b))
}

/// Which of the shell band windows `band` (front to back, with their boxes) are only Start's
/// helpers: while Start is open, `SearchHost.exe` keeps a window shown over Start's middle
/// with nothing in it (it fills once something is typed, and Start then closes). It would
/// be a zone over Start, and its picture holds Start's card, so it is left out. `surface`
/// tells which shell program draws a window; it is asked only when two or more are shown.
fn start_helpers<H: Copy>(
    band: &[(H, Rect)],
    surface: impl Fn(H) -> Option<ShellSurface>,
) -> Vec<bool> {
    if band.len() < 2 {
        return vec![false; band.len()];
    }
    let surfaces: Vec<Option<ShellSurface>> = band.iter().map(|&(h, _)| surface(h)).collect();
    let start_open = surfaces.contains(&Some(ShellSurface::Start));
    surfaces
        .iter()
        .map(|&s| start_open && s == Some(ShellSurface::Search))
        .collect()
}

/// Like [`window_snapshot`], returning only visible frame bounds without querying window
/// titles (`GetWindowTextW`) or allocating `String`s. Used by magnetic edges when the
/// overlay opens in non-Window modes.
pub fn window_rects_snapshot() -> Vec<Rect> {
    let mut state = CollectRectsState {
        virtual_screen: virtual_screen_bounds(),
        rects: Vec::with_capacity(32),
    };
    // SAFETY: the callback only accesses `state`, which outlives the call. A failed
    // enumeration leaves what was collected so far.
    let _ = unsafe { EnumWindows(Some(collect_rects), LPARAM((&raw mut state) as isize)) };
    let CollectRectsState {
        virtual_screen,
        mut rects,
    } = state;
    let band: Vec<(HWND, Rect)> = shell_band_windows(shell_in_front())
        .filter(|&h| shown(h))
        .filter_map(|h| describe(h, virtual_screen).map(|(_, bounds)| (h, bounds)))
        .collect();
    let helpers = start_helpers(&band, |h| snip_win::shell_surface_of(h.0 as isize));
    let band = band
        .into_iter()
        .zip(helpers)
        .filter(|&((_, bounds), helper)| {
            !helper && !spans_its_monitor(bounds, snip_win::monitor_bounds_of(bounds))
        })
        .map(|((_, bounds), _)| bounds)
        .collect::<Vec<_>>();
    // Equal bounds give the same magnetic edges, so they serve to leave a repeat out.
    put_in_front(&mut rects, band, |a, b| a == b);
    rects
}

/// The top-level `Windows.UI.Core.CoreWindow`s, front to back: the shell's surfaces in the
/// immersive z-bands (a taskbar jump list, Start, Search, Notification Centre), which
/// `EnumWindows` never gives, though a `FindWindowExW` walk does. The class filter runs in
/// the kernel, so the walk touches only these few windows. It also keeps out
/// `XamlExplorerHostIslandWindow`, the taskbar's hover-preview host: it spans its monitor
/// with an empty UI Automation tree and no card to find, so it would be a whole-screen
/// zone. These windows have no UI Automation parts and no child windows either: each is
/// narrowed to the card it shows in the frozen picture ([`Hug::cards`]). Closed, these
/// surfaces are cloaked or empty, and [`describe`] drops them. A window closed during the
/// walk ends it early. None without `shell` ([`shell_in_front`]).
fn shell_band_windows(shell: bool) -> impl Iterator<Item = HWND> {
    let mut after = None;
    let mut going = shell;
    std::iter::from_fn(move || {
        if !going {
            return None;
        }
        // SAFETY: plain read-only query; the class name is a static string.
        let h = unsafe {
            FindWindowExW(
                None,
                after,
                w!("Windows.UI.Core.CoreWindow"),
                PCWSTR::null(),
            )
        }
        .ok();
        going = h.is_some();
        after = h;
        h
    })
}

/// Whether one of the shell's surfaces (Start, Search, a jump list, the notification
/// centre) is the foreground window: each takes the foreground as it opens and closes as
/// it loses it, so with none in front there is no band window to list, and the walk
/// (about 10 us of kernel calls) is skipped. Asked as a capture starts, before the overlay
/// can take the foreground: it cannot while a shell surface is up. One cached process
/// lookup, which the overlay's own check of the same window then finds.
fn shell_in_front() -> bool {
    // SAFETY: plain read-only query.
    let foreground = unsafe { GetForegroundWindow() };
    !foreground.is_invalid() && snip_win::shell_surface_of(foreground.0 as isize).is_some()
}

/// The bounds a shell band window with box `bounds` is listed with until its card is
/// known: its box, or an empty rectangle at its corner, which no point hits, for one that
/// spans its monitor ([`spans_its_monitor`]). Start's host is shown over the monitor's
/// whole work area; as a zone it would cover every window there, so only its card, once
/// found, makes it one.
fn listed_bounds(bounds: Rect, monitor: Option<Rect>) -> Rect {
    if spans_its_monitor(bounds, monitor) {
        Rect {
            right: bounds.left,
            bottom: bounds.top,
            ..bounds
        }
    } else {
        bounds
    }
}

/// True for a shell band window that spans nearly all of `monitor` (at least 90 % of its
/// width and of its height), such as Start's host over the whole work area. A panel (a
/// jump list, Search, the narrow Notification Centre) does not. No monitor found keeps the
/// window as it is.
fn spans_its_monitor(bounds: Rect, monitor: Option<Rect>) -> bool {
    monitor.is_some_and(|m| {
        u64::from(bounds.width()) * 10 >= u64::from(m.width()) * 9
            && u64::from(bounds.height()) * 10 >= u64::from(m.height()) * 9
    })
}

/// True for a window to look at at all: visible and not minimised. Cheap win32k reads, made
/// before any DWM call or title query.
fn shown(h: HWND) -> bool {
    // SAFETY: plain read-only queries.
    unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }
}

/// Puts the entries of `band` (front to back) in front of `list` (the windows `EnumWindows`
/// gave, front to back), keeping their order: the shell's band surfaces draw above every
/// normal window and the taskbar. One that `list` already holds (`same`) stays where it is.
fn put_in_front<T>(
    list: &mut Vec<T>,
    band: impl IntoIterator<Item = T>,
    same: impl Fn(&T, &T) -> bool,
) {
    let mut front = 0;
    for entry in band {
        if !list[front..].iter().any(|w| same(w, &entry)) {
            list.insert(front, entry);
            front += 1;
        }
    }
}

pub(crate) fn virtual_screen_bounds() -> Option<Rect> {
    // SAFETY: plain read-only system metrics queries.
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(Rect {
        left,
        top,
        right: left.saturating_add(width),
        bottom: top.saturating_add(height),
    })
}

fn rect_on_virtual_screen(rect: Rect, virtual_screen: Option<Rect>) -> bool {
    !rect.is_empty() && virtual_screen.is_none_or(|vs| rect.intersect(&vs).is_some())
}

fn listed_window(id: u64, bounds: Rect) -> WindowInfo {
    WindowInfo {
        id,
        bounds,
        title: String::new(),
    }
}

unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
    if !shown(h) {
        return BOOL(1);
    }
    // SAFETY: `data` is the `&mut CollectState` that `window_snapshot` passed, alive during
    // the enumeration and used by nothing else meanwhile.
    let state = unsafe { &mut *(data.0 as *mut CollectState) };
    if let Some((raw, bounds)) = describe(h, state.virtual_screen) {
        let id = h.0 as usize as u64;
        if let Some(frames) = &mut state.frames {
            frames.insert(id, WindowFrame::read(h, raw));
        }
        if may_be_clear_margin(h, raw, bounds) {
            state.clear_margin.push((id, bounds));
        }
        state.windows.push(listed_window(id, bounds));
    }
    BOOL(1)
}

unsafe extern "system" fn collect_rects(h: HWND, data: LPARAM) -> BOOL {
    if !shown(h) {
        return BOOL(1);
    }
    // SAFETY: `data` is the `&mut CollectRectsState` that `window_rects_snapshot` passed,
    // alive during the enumeration and used by nothing else meanwhile.
    let state = unsafe { &mut *(data.0 as *mut CollectRectsState) };
    if let Some((_, bounds)) = describe(h, state.virtual_screen) {
        state.rects.push(bounds);
    }
    BOOL(1)
}

/// True when window `h`, with its own bounds `raw` and frame bounds `bounds`, may hold a
/// clear margin for [`Hug::run`]. Only a window without a DWM frame needs a style query, and
/// only a frameless popup needs the extended style too.
pub(crate) fn may_be_clear_margin(h: HWND, raw: Rect, bounds: Rect) -> bool {
    // SAFETY: plain read-only query on a window handle.
    let style = |index| unsafe { GetWindowLongW(h, index) as u32 };
    raw == bounds && may_have_clear_margin(style(GWL_STYLE), || style(GWL_EXSTYLE))
}

/// The window's own bounds and its visible frame bounds, or `None` if it should not be
/// offered. A window closed since the enumeration makes the calls fail and is left out.
fn describe(h: HWND, virtual_screen: Option<Rect>) -> Option<(Rect, Rect)> {
    let mut raw = RECT::default();
    // SAFETY: `raw` is a valid out pointer; fast win32k read that lets us skip DWM RPCs
    // and title queries for dead, zero-area, and wholly off-screen helper windows.
    unsafe { GetWindowRect(h, &mut raw) }.ok()?;
    let raw_bounds = Rect {
        left: raw.left,
        top: raw.top,
        right: raw.right,
        bottom: raw.bottom,
    };
    if !rect_on_virtual_screen(raw_bounds, virtual_screen) {
        return None;
    }
    // SAFETY: plain read-only query on the enumerated handle.
    let ex_style = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
    if is_overlay(ex_style, raw_bounds, || {
        snip_win::monitor_bounds_of(raw_bounds)
    }) {
        return None;
    }
    if is_cloaked(h) {
        return None;
    }
    let bounds = frame_bounds(h, raw_bounds);
    if !rect_on_virtual_screen(bounds, virtual_screen) {
        return None;
    }
    Some((raw_bounds, bounds))
}

/// True for an overlay: a layered window that lets the pointer through to the windows
/// under it (`WS_EX_LAYERED` with `WS_EX_TRANSPARENT`) and covers the whole of `monitor`
/// (looked up only for such a window), as a graphics driver's does while showing nothing.
/// It cannot be pointed at, and in the list it would be the window under every pointer on
/// its monitor. A smaller window of that style (a tooltip) is one to pick.
fn is_overlay(ex_style: u32, bounds: Rect, monitor: impl FnOnce() -> Option<Rect>) -> bool {
    let through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
    ex_style & through == through && monitor().is_some_and(|m| bounds.intersect(&m) == Some(m))
}

/// True for the style of a frameless popup drawn only through composition (no redirection
/// surface): a Windows 11 XAML flyout such as the taskbar's overflow of hidden icons
/// (`TopLevelWindowForOverflowXamlIsland`), whose window spans a clear margin around the
/// panel it shows (room for its shadow and its slide). Windows with a caption or a sizing
/// frame are left out: DWM's frame bounds already give what they show.
fn may_have_clear_margin(style: u32, ex_style: impl FnOnce() -> u32) -> bool {
    style & WS_POPUP.0 != 0
        && style & WS_CAPTION.0 != WS_CAPTION.0
        && style & WS_THICKFRAME.0 == 0
        && ex_style() & WS_EX_NOREDIRECTIONBITMAP.0 != 0
}

/// What window `window` shows, from its UI Automation parts' rectangles: their union inside
/// the window, leaving out those that span all of it (the window's root or the XAML island,
/// which cover the clear margin too). `None` when nothing smaller is there, too small to be
/// a zone, or the union is the window: it then keeps its own bounds.
fn shown_bounds(window: Rect, parts: impl IntoIterator<Item = Rect>) -> Option<Rect> {
    let union = parts
        .into_iter()
        .filter_map(|p| p.intersect(&window))
        .filter(|r| *r != window)
        .reduce(|a, b| a.union(&b))?;
    (union != window && snip_geometry::zone_large_enough(&union)).then_some(union)
}

/// True for the shell's desktop windows (`Progman`, "Program Manager", and `WorkerW`, which
/// hold the wallpaper and the icons' `SHELLDLL_DefView`): they span every monitor, so they
/// are never a zone of their own.
pub(crate) fn is_shell_desktop(h: HWND) -> bool {
    // Room for a longer name, so one that starts with either is not cut to it.
    let mut buf = [0u16; 16];
    // SAFETY: the stack buffer is valid for its slice length, which the call is given.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    let class = &buf[..usize::try_from(n).unwrap_or(0).min(buf.len())];
    ["Progman", "WorkerW"]
        .iter()
        .any(|name| class.iter().copied().eq(name.encode_utf16()))
}

pub(crate) fn is_cloaked(h: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes one u32 to the pointer, whose size is given.
    let read = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    read.is_ok() && cloaked != 0
}

pub(crate) fn frame_bounds(h: HWND, fallback: Rect) -> Rect {
    let mut r = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes one RECT to the pointer, whose size is given.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_ok() {
        Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    } else {
        fallback
    }
}

/// The title of listed window `w`: the one the list carries, else (the snapshots here list
/// none) read now from the window its id names, empty once it is gone. A window renamed
/// since the snapshot gives its newer title.
pub fn title_of(w: &WindowInfo) -> Cow<'_, str> {
    if w.title.is_empty() {
        Cow::Owned(title(HWND(w.id as usize as *mut core::ffi::c_void)))
    } else {
        Cow::Borrowed(&w.title)
    }
}

#[cfg(test)]
thread_local! {
    static TITLE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn title(h: HWND) -> String {
    #[cfg(test)]
    TITLE_READS.set(TITLE_READS.get() + 1);
    let mut buf = [0u16; 256];
    // SAFETY: the stack buffer is valid for its slice length, which the call is given.
    // Reading directly into a 256-code-unit stack buffer avoids a second Win32 call
    // (`GetWindowTextLengthW`) for almost every window.
    let copied = unsafe { GetWindowTextW(h, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    let end = (copied as usize).min(buf.len());
    if end < buf.len() - 1 {
        return String::from_utf16_lossy(&buf[..end]);
    }
    // SAFETY: plain query; only reached when the title may have been truncated at 255 units.
    let len = unsafe { GetWindowTextLengthW(h) };
    if len <= 0 {
        return String::from_utf16_lossy(&buf[..end]);
    }
    let needed = len as usize + 1;
    if needed <= buf.len() {
        return String::from_utf16_lossy(&buf[..end]);
    }
    let mut big = vec![0u16; needed];
    // SAFETY: the buffer is valid for its length, which the call is given.
    let copied = unsafe { GetWindowTextW(h, &mut big) };
    let end = usize::try_from(copied).unwrap_or(0).min(big.len());
    String::from_utf16_lossy(&big[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::rect;

    /// The snapshot reads no title before the first frame; [`title_of`] reads the one asked
    /// for, from the window itself (nothing here prints a title).
    #[test]
    fn the_snapshot_reads_no_title_and_title_of_reads_one() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        TITLE_READS.set(0);
        // SAFETY: a hidden window of a system class on this thread, destroyed below.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("facet-title-test"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let listed = listed_window(hwnd.0 as usize as u64, rect(0, 0, 10, 10));
        assert_eq!(TITLE_READS.get(), 0);
        assert_eq!(title_of(&listed), "facet-title-test");
        assert_eq!(TITLE_READS.get(), 1);
        let carried = WindowInfo {
            title: "given".into(),
            ..listed
        };
        assert!(matches!(title_of(&carried), Cow::Borrowed("given")));
        // SAFETY: our own window, made above.
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn rect_on_virtual_screen_rejects_empty_and_wholly_offscreen_windows() {
        let vs = Some(rect(0, 0, 3840, 2160));
        assert!(!rect_on_virtual_screen(rect(10, 10, 10, 100), vs));
        assert!(!rect_on_virtual_screen(rect(10, 10, 100, 10), vs));
        assert!(!rect_on_virtual_screen(
            rect(-32000, -32000, -31800, -31900),
            vs
        ));
        assert!(!rect_on_virtual_screen(rect(3840, 0, 4000, 100), vs));
        // Partially off-screen windows are kept.
        assert!(rect_on_virtual_screen(rect(-100, 0, 10, 100), vs));
        assert!(rect_on_virtual_screen(rect(100, 100, 500, 500), vs));
        // Without a virtual screen metric, only non-empty is required.
        assert!(rect_on_virtual_screen(
            rect(-32000, -32000, -31800, -31900),
            None
        ));
        assert!(!rect_on_virtual_screen(rect(0, 0, 0, 0), None));
    }

    /// Styles read on Windows 11 (2026-12-11): the overflow of hidden icons is a candidate;
    /// framed windows (browsers, UWP frames, Terminal) and the redirected taskbar are not.
    /// Media controls over quick settings: two popups of `ShellHost.exe` share a box, and
    /// the card on its foot is quick settings'. It stands for the window whose look it
    /// holds, not for the media controls above it.
    #[test]
    fn a_card_stands_only_for_the_window_whose_look_it_holds() {
        let quick = rect(2900, 1300, 3800, 2070);
        assert!(card_fits(quick, Some(rect(2912, 1312, 3788, 2000))));
        assert!(card_fits(quick, Some(rect(0, 0, 3840, 2088))));
        assert!(card_fits(quick, None));
        assert!(card_fits(quick, Some(rect(0, 0, 0, 0))));
        assert!(!card_fits(quick, Some(rect(2900, 900, 3800, 1280))));
    }

    #[test]
    fn only_frameless_composed_popups_may_have_a_clear_margin() {
        // TopLevelWindowForOverflowXamlIsland.
        assert!(may_have_clear_margin(0x8400_0000, || 0x0020_0088));
        // Chrome_WidgetWin_1, ApplicationFrameWindow, CASCADIA_HOSTING_WINDOW_CLASS.
        assert!(!may_have_clear_margin(0x16CF_0000, || unreachable!(
            "framed window queried its extended style"
        )));
        assert!(!may_have_clear_margin(0x95CF_0000, || 0x0020_0100));
        assert!(!may_have_clear_margin(0x14CF_0000, || 0x0020_0100));
        // Shell_TrayWnd: a popup, but drawn through a redirection surface.
        assert!(!may_have_clear_margin(0x9600_0000, || 0x0000_0088));
    }

    /// The overflow's window as recorded (3386,1917 to 3737,2088 at 150 %), with its XAML
    /// island spanning all of it: the highlight takes the panel, not the clear margin left
    /// of and above it.
    #[test]
    fn a_click_through_window_over_a_whole_monitor_is_an_overlay_not_a_window() {
        let (layered, through) = (WS_EX_LAYERED.0, WS_EX_TRANSPARENT.0);
        let monitor = rect(0, 0, 3840, 2160);
        let on = || Some(monitor);
        // Layered, click-through, topmost, never activated, over the monitor (or more).
        assert!(is_overlay(layered | through | 0x0800_0008, monitor, on));
        assert!(is_overlay(layered | through, rect(-8, -8, 3848, 2168), on));
        // A tooltip has the same style: still a window to pick.
        let tip = rect(900, 700, 1180, 760);
        assert!(!is_overlay(layered | through | 0x0800_0088, tip, on));
        assert!(!is_overlay(layered | through, monitor, || None));
        // Layered alone (many ordinary windows, maximized or not), the paint-order flag
        // alone, the overflow of hidden icons, a UWP frame and the taskbar as recorded:
        // none is one, and none costs the look at its monitor.
        for ex_style in [layered, through, 0x0020_0088, 0x0020_0100, 0x0000_0088] {
            assert!(!is_overlay(ex_style, monitor, || unreachable!()));
        }
    }

    /// The jump list and Start (immersive-band `Windows.UI.Core.CoreWindow`s, which
    /// `EnumWindows` never gives) go in front of the windows it gave, in their own order; one
    /// it gave too stays where it was.
    #[test]
    fn shell_band_windows_go_in_front_once() {
        let mut list = vec![10u64, 20, 30];
        put_in_front(&mut list, [40, 20, 60], |a, b| a == b);
        assert_eq!(list, [40, 60, 10, 20, 30]);
        let mut empty: Vec<u64> = Vec::new();
        put_in_front(&mut empty, [5, 6], |a, b| a == b);
        assert_eq!(empty, [5, 6]);
    }

    /// Start's host over the monitor's work area would be one zone over every window: until
    /// its card is known no point hits it. The jump list, Search and Notification Centre
    /// panels keep their boxes.
    #[test]
    fn a_band_window_spanning_its_monitor_is_listed_out_of_reach() {
        let monitor = Some(rect(0, 0, 3840, 2160));
        let start = listed_bounds(rect(0, 0, 3840, 2088), monitor);
        assert!(start.is_empty());
        for panel in [
            rect(1837, 1851, 2314, 2088),
            rect(1276, 753, 2563, 2088),
            rect(3300, 0, 3840, 2088),
        ] {
            assert_eq!(listed_bounds(panel, monitor), panel);
        }
        let unknown = rect(0, 0, 3840, 2088);
        assert_eq!(listed_bounds(unknown, None), unknown);
    }

    /// While Start is open, Search's window over its middle is only Start's helper and is
    /// left out; Search on its own (typing in Start closes Start) and a jump list stay.
    #[test]
    fn search_s_window_over_open_start_is_left_out() {
        let r = rect(0, 0, 10, 10);
        let surface = |s: Option<ShellSurface>| move |_: u8| s;
        let both = [(0u8, r), (1, r)];
        let pick = |h: u8| [Some(ShellSurface::Search), Some(ShellSurface::Start)][h as usize];
        assert_eq!(start_helpers(&both, pick), [true, false]);
        assert_eq!(
            start_helpers(&[(0u8, r)], surface(Some(ShellSurface::Search))),
            [false]
        );
        let jump = |h: u8| {
            [
                Some(ShellSurface::ShellExperience),
                Some(ShellSurface::Search),
            ][h as usize]
        };
        assert_eq!(start_helpers(&both, jump), [false, false]);
    }

    #[test]
    fn a_flyout_is_narrowed_to_the_panel_it_shows() {
        let window = rect(3386, 1917, 3737, 2088);
        let island = window;
        let panel = rect(3446, 1965, 3719, 2070);
        let icon_a = rect(3458, 1977, 3506, 2025);
        let icon_b = rect(3512, 1977, 3560, 2025);
        let parts = [island, panel, icon_a, icon_b];
        assert_eq!(shown_bounds(window, parts), Some(panel));
        // Parts only (no panel element): their union, clipped to the window.
        let spill = rect(3700, 2050, 3800, 2100);
        assert_eq!(
            shown_bounds(window, [island, icon_a, spill]),
            Some(rect(3458, 1977, 3737, 2088))
        );
    }

    #[test]
    fn a_flyout_without_smaller_parts_keeps_its_bounds() {
        let window = rect(3386, 1917, 3737, 2088);
        assert_eq!(shown_bounds(window, []), None);
        assert_eq!(shown_bounds(window, [window, rect(0, 0, 4000, 2200)]), None);
        // Off the window, empty, or too small to be a zone.
        assert_eq!(
            shown_bounds(
                window,
                [
                    rect(0, 0, 100, 100),
                    Rect::default(),
                    rect(3400, 1930, 3402, 1932)
                ]
            ),
            None
        );
        // Parts that together span the window.
        assert_eq!(
            shown_bounds(
                window,
                [rect(3386, 1917, 3600, 2088), rect(3600, 1917, 3737, 2088)]
            ),
            None
        );
    }
}
