//! The windows on screen, for Window mode.

use snip_geometry::{Rect, WindowInfo};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetSystemMetrics, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    WS_CAPTION, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP, WS_THICKFRAME,
};
use windows::core::BOOL;

/// State passed into the `EnumWindows` callback for full window info.
struct CollectState {
    virtual_screen: Option<Rect>,
    windows: Vec<WindowInfo>,
    /// Indices into `windows` of those that may hold a clear margin
    /// ([`may_have_clear_margin`]), for [`hug_shown_parts`].
    clear_margin: Vec<usize>,
}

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
/// ([`hug_shown_parts`]); only such windows cost that look.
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
pub fn window_snapshot_quick() -> (Vec<WindowInfo>, Option<Hug>) {
    let mut state = CollectState {
        virtual_screen: virtual_screen_bounds(),
        windows: Vec::with_capacity(32),
        clear_margin: Vec::new(),
    };
    // SAFETY: the callback only accesses `state`, which outlives the call. A failed
    // enumeration leaves what was collected so far.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM((&raw mut state) as isize)) };
    let asked: Vec<(u64, Rect)> = state
        .clear_margin
        .iter()
        .filter_map(|&i| state.windows.get(i).map(|w| (w.id, w.bounds)))
        .collect();
    let hug = (!asked.is_empty()).then_some(Hug { asked });
    (state.windows, hug)
}

/// The frameless popups of a [`window_snapshot_quick`] that may show less than their bounds
/// (each by id, with those bounds), for [`Hug::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hug {
    asked: Vec<(u64, Rect)>,
}

/// What [`Hug::run`] found: the windows narrowed to what they show, by id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hugged(pub Vec<(u64, Rect)>);

impl Hug {
    /// Looks at what each window shows through UI Automation. Blocks, for up to 150 ms per
    /// window: call it off the UI thread.
    pub fn run(self) -> Hugged {
        let mut windows: Vec<WindowInfo> = self
            .asked
            .iter()
            .map(|&(id, bounds)| WindowInfo {
                id,
                bounds,
                title: String::new(),
            })
            .collect();
        let all: Vec<usize> = (0..windows.len()).collect();
        hug_shown_parts(&mut windows, &all);
        Hugged(
            windows
                .into_iter()
                .zip(self.asked)
                .filter(|(w, (_, before))| w.bounds != *before)
                .map(|(w, _)| (w.id, w.bounds))
                .collect(),
        )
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
    state.rects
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

unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: plain read-only queries; skip invisible/minimised windows early before
    // making any DWM RPC or title calls.
    if !unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() } {
        return BOOL(1);
    }
    // SAFETY: `data` is the `&mut CollectState` that `window_snapshot` passed, alive during
    // the enumeration and used by nothing else meanwhile.
    let state = unsafe { &mut *(data.0 as *mut CollectState) };
    if let Some((raw, bounds)) = describe(h, state.virtual_screen) {
        // No DWM frame (the bounds are the window's own) and the style of a frameless
        // composed popup: two plain reads, so every other window costs nothing more.
        // SAFETY: plain read-only queries.
        let (style, ex_style) = unsafe {
            (
                GetWindowLongW(h, GWL_STYLE) as u32,
                GetWindowLongW(h, GWL_EXSTYLE) as u32,
            )
        };
        if raw == bounds && may_have_clear_margin(style, ex_style) {
            state.clear_margin.push(state.windows.len());
        }
        state.windows.push(WindowInfo {
            id: h.0 as usize as u64,
            bounds,
            title: title(h),
        });
    }
    BOOL(1)
}

unsafe extern "system" fn collect_rects(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: plain read-only queries; skip invisible/minimised windows early before
    // making any DWM RPC calls.
    if !unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() } {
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
    if is_cloaked(h) {
        return None;
    }
    let bounds = frame_bounds(h, raw_bounds);
    if !rect_on_virtual_screen(bounds, virtual_screen) {
        return None;
    }
    Some((raw_bounds, bounds))
}

/// True for the style of a frameless popup drawn only through composition (no redirection
/// surface): a Windows 11 XAML flyout such as the taskbar's overflow of hidden icons
/// (`TopLevelWindowForOverflowXamlIsland`), whose window spans a clear margin around the
/// panel it shows (room for its shadow and its slide). Windows with a caption or a sizing
/// frame are left out: DWM's frame bounds already give what they show.
fn may_have_clear_margin(style: u32, ex_style: u32) -> bool {
    style & WS_POPUP.0 != 0
        && style & WS_CAPTION.0 != WS_CAPTION.0
        && style & WS_THICKFRAME.0 == 0
        && ex_style & WS_EX_NOREDIRECTIONBITMAP.0 != 0
}

/// What window `window` shows, from its UI Automation parts' rectangles: their union inside
/// the window, leaving out those that span all of it (the window's root or the XAML island,
/// which cover the clear margin too). `None` when nothing smaller is there, too small to be
/// a zone, or the union is the window: it then keeps its own bounds.
fn shown_bounds(window: Rect, parts: &[Rect]) -> Option<Rect> {
    let union = parts
        .iter()
        .filter_map(|p| p.intersect(&window))
        .filter(|r| *r != window)
        .reduce(|a, b| a.union(&b))?;
    (union != window && snip_geometry::zone_large_enough(&union)).then_some(union)
}

/// Narrows `windows[i]` for each `i` in `which` to what it shows ([`shown_bounds`]). One UI
/// Automation client on a thread of its own in COM's multithreaded apartment (the caller's
/// apartment is unknown), with [`crate::uia::DEADLINE`] per window; a window that does not
/// answer in time, or is the shell's desktop or Facet's own, keeps its bounds.
fn hug_shown_parts(windows: &mut [WindowInfo], which: &[usize]) {
    let own = std::process::id();
    let asked: Vec<(usize, HWND, Rect)> = which
        .iter()
        .filter_map(|&i| {
            let w = windows.get(i)?;
            let h = HWND(w.id as usize as *mut core::ffi::c_void);
            let mut pid = 0u32;
            // SAFETY: `pid` is a valid out pointer.
            unsafe { GetWindowThreadProcessId(h, Some(&raw mut pid)) };
            (pid != own && !is_shell_desktop(h)).then_some((i, h, w.bounds))
        })
        .collect();
    if asked.is_empty() {
        return;
    }
    // Raw handles are not `Send`; the scoped thread gets their values.
    let ids: Vec<isize> = asked.iter().map(|(_, h, _)| h.0 as isize).collect();
    let found: Vec<Option<Vec<Rect>>> = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                snip_win::with_mta(|| {
                    let Ok(client) = crate::uia::Client::new() else {
                        return Vec::new();
                    };
                    ids.iter()
                        .map(|&h| client.part_rects(HWND(h as *mut core::ffi::c_void)))
                        .collect()
                })
            })
            .join()
            .unwrap_or_default()
    });
    for ((i, _, window), parts) in asked.into_iter().zip(found) {
        if let Some(shown) = parts.and_then(|p| shown_bounds(window, &p)) {
            windows[i].bounds = shown;
        }
    }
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

fn title(h: HWND) -> String {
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

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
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
    #[test]
    fn only_frameless_composed_popups_may_have_a_clear_margin() {
        // TopLevelWindowForOverflowXamlIsland.
        assert!(may_have_clear_margin(0x8400_0000, 0x0020_0088));
        // Chrome_WidgetWin_1, ApplicationFrameWindow, CASCADIA_HOSTING_WINDOW_CLASS.
        assert!(!may_have_clear_margin(0x16CF_0000, 0x0020_0100));
        assert!(!may_have_clear_margin(0x95CF_0000, 0x0020_0100));
        assert!(!may_have_clear_margin(0x14CF_0000, 0x0020_0100));
        // Shell_TrayWnd: a popup, but drawn through a redirection surface.
        assert!(!may_have_clear_margin(0x9600_0000, 0x0000_0088));
    }

    /// The overflow's window as recorded (3386,1917 to 3737,2088 at 150 %), with its XAML
    /// island spanning all of it: the highlight takes the panel, not the clear margin left
    /// of and above it.
    #[test]
    fn a_flyout_is_narrowed_to_the_panel_it_shows() {
        let window = rect(3386, 1917, 3737, 2088);
        let island = window;
        let panel = rect(3446, 1965, 3719, 2070);
        let icon_a = rect(3458, 1977, 3506, 2025);
        let icon_b = rect(3512, 1977, 3560, 2025);
        let parts = [island, panel, icon_a, icon_b];
        assert_eq!(shown_bounds(window, &parts), Some(panel));
        // Parts only (no panel element): their union, clipped to the window.
        let spill = rect(3700, 2050, 3800, 2100);
        assert_eq!(
            shown_bounds(window, &[island, icon_a, spill]),
            Some(rect(3458, 1977, 3737, 2088))
        );
    }

    #[test]
    fn a_flyout_without_smaller_parts_keeps_its_bounds() {
        let window = rect(3386, 1917, 3737, 2088);
        assert_eq!(shown_bounds(window, &[]), None);
        assert_eq!(
            shown_bounds(window, &[window, rect(0, 0, 4000, 2200)]),
            None
        );
        // Off the window, empty, or too small to be a zone.
        assert_eq!(
            shown_bounds(
                window,
                &[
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
                &[rect(3386, 1917, 3600, 2088), rect(3600, 1917, 3737, 2088)]
            ),
            None
        );
    }
}
