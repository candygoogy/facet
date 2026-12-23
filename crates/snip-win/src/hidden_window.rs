//! Other programs' windows that hide themselves from screen captures (their display
//! affinity, `SetWindowDisplayAffinity`): a capture of the area they cover shows what is
//! behind them (`WDA_EXCLUDEFROMCAPTURE`) or black (`WDA_MONITOR`). Only told, never
//! worked around.

use snip_geometry::Rect;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetForegroundWindow, GetWindowDisplayAffinity, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, WDA_EXCLUDEFROMCAPTURE, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

/// How a window hides itself from captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hides {
    /// `WDA_EXCLUDEFROMCAPTURE`: what is behind it is captured instead.
    Excluded,
    /// `WDA_MONITOR` (or any other non-zero affinity): it shows black.
    Black,
}

/// A shown top-level window, as the scan read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    /// The window.
    pub hwnd: isize,
    /// Its process.
    pub pid: u32,
    /// Its visible frame, in physical pixels.
    pub bounds: Rect,
    /// `GetWindowDisplayAffinity`'s value; 0 is `WDA_NONE`.
    pub affinity: u32,
    /// Clicks pass through it (`WS_EX_TRANSPARENT`): an overlay that may not hide what is
    /// behind it, so it never counts as covering.
    pub see_through: bool,
}

/// Another program's window that hides itself over a captured area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenWindow {
    /// Its title (at most [`TITLE_MAX`] UTF-16 units of it, as the window gives it: shape it
    /// for display with `snip_render::hidden_window_name`), or its program's name when it
    /// has none (or "A window").
    pub name: String,
    /// Whether `name` is the window's own title, text another program chose.
    pub titled: bool,
    /// Its process.
    pub pid: u32,
    /// How it hides.
    pub hides: Hides,
}

/// The front-most of `windows` (front to back) of another process than `own` that has a
/// display affinity and shows in `area`: some of its part in `area` is not covered by
/// other programs' windows in front of it (a borderless game left behind another window by
/// Alt+Tab is not told). `own`'s windows (the overlay over everything) never cover. Pure.
pub fn hiding_over(windows: &[Shown], area: Rect, own: u32) -> Option<(Shown, Hides)> {
    windows.iter().enumerate().find_map(|(i, w)| {
        if w.pid == own || w.affinity == 0 {
            return None;
        }
        let part = w.bounds.intersect(&area)?;
        let in_front = windows[..i]
            .iter()
            .filter(|o| o.pid != own && !o.see_through)
            .map(|o| o.bounds);
        if covered(part, in_front) {
            return None;
        }
        Some((*w, hides_by(w.affinity)))
    })
}

/// Whether `covers` together cover all of `r`.
fn covered(r: Rect, covers: impl Iterator<Item = Rect>) -> bool {
    let mut left = vec![r];
    for c in covers {
        left = left.into_iter().flat_map(|p| subtract(p, c)).collect();
        if left.is_empty() {
            return true;
        }
    }
    false
}

/// What of `r` lies outside `cut`: up to four rectangles.
fn subtract(r: Rect, cut: Rect) -> Vec<Rect> {
    let Some(i) = r.intersect(&cut) else {
        return vec![r];
    };
    let pieces = [
        Rect { bottom: i.top, ..r },
        Rect { top: i.bottom, ..r },
        Rect {
            top: i.top,
            bottom: i.bottom,
            right: i.left,
            ..r
        },
        Rect {
            top: i.top,
            bottom: i.bottom,
            left: i.right,
            ..r
        },
    ];
    pieces.into_iter().filter(|p| !p.is_empty()).collect()
}

/// The front-most visible, not cloaked, not minimised top-level window of another process
/// whose display affinity hides it from the capture of `area` (physical pixels), where it
/// shows ([`hiding_over`]). One `EnumWindows` and a few reads per shown window; the name
/// only for the one found.
pub fn hidden_window_over(area: Rect) -> Option<HiddenWindow> {
    hidden_window_over_any(&[area])
}

/// [`hidden_window_over`] for the first of `areas` (each monitor, the overlay's) where such
/// a window shows, with one enumeration for all of them.
pub fn hidden_window_over_any(areas: &[Rect]) -> Option<HiddenWindow> {
    if areas.is_empty() {
        return None;
    }
    let target_union = areas
        .iter()
        .copied()
        .reduce(|a, b| a.union(&b))
        .map(pad_for_frame_bounds);
    let found = shown_windows(target_union);
    // SAFETY: plain call.
    let own = unsafe { GetCurrentProcessId() };
    let (w, hides) = areas
        .iter()
        .find_map(|&area| hiding_over(&found, area, own))?;
    Some(hidden_window(w, hides))
}

/// Pads a target area by 16 px so `GetWindowRect` (which can include invisible drop-shadow
/// borders slightly outside or inside `DWMWA_EXTENDED_FRAME_BOUNDS`) never falsely rejects a
/// window whose extended frame overlaps the target.
fn pad_for_frame_bounds(r: Rect) -> Rect {
    const PAD: i32 = 16;
    Rect {
        left: r.left.saturating_sub(PAD),
        top: r.top.saturating_sub(PAD),
        right: r.right.saturating_add(PAD),
        bottom: r.bottom.saturating_add(PAD),
    }
}

/// Whether a window's raw `GetWindowRect` bounds are non-empty and could overlap
/// `target_union` (when supplied), letting us skip DWM and affinity queries for disjoint or
/// zero-area windows.
fn raw_rect_may_overlap(raw: Rect, target_union: Option<Rect>) -> bool {
    !raw.is_empty() && target_union.is_none_or(|u| raw.intersect(&u).is_some())
}

/// The foreground window, if it belongs to another process and hides itself from captures
/// (its display affinity): what Windows' Alt+PrtScn copies of it is what is behind it, or
/// black. One affinity read; the name only when it hides.
pub fn foreground_hides() -> Option<HiddenWindow> {
    // SAFETY: plain call.
    let h = unsafe { GetForegroundWindow() };
    if h.is_invalid() {
        return None;
    }
    let mut affinity = 0u32;
    let mut pid = 0u32;
    // SAFETY: plain queries with valid out pointers; a stale handle only makes them fail,
    // and an unreadable affinity is taken as none.
    unsafe {
        let _ = GetWindowDisplayAffinity(h, &mut affinity);
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    // SAFETY: plain call.
    let own = unsafe { GetCurrentProcessId() };
    if affinity == 0 || pid == own {
        return None;
    }
    let w = Shown {
        hwnd: h.0 as isize,
        pid,
        bounds: Rect::default(),
        affinity,
        see_through: false,
    };
    Some(hidden_window(w, hides_by(affinity)))
}

/// How a window with display affinity `affinity` (not 0) hides.
fn hides_by(affinity: u32) -> Hides {
    if affinity == WDA_EXCLUDEFROMCAPTURE.0 {
        Hides::Excluded
    } else {
        Hides::Black
    }
}

/// `w`, named by its title, or its program's name when it has none.
fn hidden_window(w: Shown, hides: Hides) -> HiddenWindow {
    let hwnd = HWND(w.hwnd as *mut core::ffi::c_void);
    let title = title(hwnd);
    let titled = !title.trim().is_empty();
    let name = if titled {
        title
    } else {
        program_name(w.pid).unwrap_or_else(|| "A window".to_owned())
    };
    HiddenWindow {
        name,
        titled,
        pid: w.pid,
        hides,
    }
}

struct CollectState {
    target_union: Option<Rect>,
    found: Vec<Shown>,
}

/// The shown top-level windows overlapping `target_union`, front to back ([`shown`]).
fn shown_windows(target_union: Option<Rect>) -> Vec<Shown> {
    let mut state = CollectState {
        target_union,
        found: Vec::with_capacity(32),
    };
    // SAFETY: the callback only reads `target_union` and pushes to `found`, both inside
    // `state` which outlives the call. A failed enumeration leaves what was collected so far.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM((&raw mut state) as isize)) };
    state.found
}

unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut CollectState` that `shown_windows` passed, alive
    // during the enumeration and used by nothing else meanwhile.
    let state = unsafe { &mut *(data.0 as *mut CollectState) };
    if let Some(w) = shown(h, state.target_union) {
        state.found.push(w);
    }
    BOOL(1)
}

/// `h`'s entry if it is shown (visible, not minimised, not cloaked, not empty) and could
/// overlap `target_union`. A window closed meanwhile makes the calls fail and is left out.
fn shown(h: HWND, target_union: Option<Rect>) -> Option<Shown> {
    // SAFETY: plain queries; a stale handle only makes them fail.
    let visible = unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() };
    if !visible {
        return None;
    }
    let mut raw = RECT::default();
    // SAFETY: `raw` is a valid out pointer; fast win32k read that rejects empty and
    // disjoint windows before any DWM RPC (`DwmGetWindowAttribute`) or affinity query.
    unsafe { GetWindowRect(h, &mut raw) }.ok()?;
    let raw_bounds = Rect {
        left: raw.left,
        top: raw.top,
        right: raw.right,
        bottom: raw.bottom,
    };
    if !raw_rect_may_overlap(raw_bounds, target_union) {
        return None;
    }
    if is_cloaked(h) {
        return None;
    }
    let bounds = frame_bounds(h, raw_bounds);
    if !raw_rect_may_overlap(bounds, target_union) {
        return None;
    }
    let mut affinity = 0u32;
    let mut pid = 0u32;
    // SAFETY: plain queries with valid out pointers. An unreadable affinity is taken as
    // none.
    let ex_style = unsafe {
        let _ = GetWindowDisplayAffinity(h, &mut affinity);
        GetWindowThreadProcessId(h, Some(&mut pid));
        GetWindowLongW(h, GWL_EXSTYLE) as u32
    };
    Some(Shown {
        hwnd: h.0 as isize,
        pid,
        bounds,
        affinity,
        see_through: ex_style & WS_EX_TRANSPARENT.0 != 0,
    })
}

fn is_cloaked(h: HWND) -> bool {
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

fn frame_bounds(h: HWND, fallback: Rect) -> Rect {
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

/// The most of a window's title read, in UTF-16 units: more than any message shows, and
/// a bound on what another program can make Facet hold.
pub const TITLE_MAX: usize = 256;

fn title(h: HWND) -> String {
    // SAFETY: plain query.
    let len = unsafe { GetWindowTextLengthW(h) };
    let mut buf = vec![0u16; usize::try_from(len).unwrap_or(0).min(TITLE_MAX) + 1];
    // SAFETY: the buffer is valid for its length, which the call is given.
    let copied = unsafe { GetWindowTextW(h, &mut buf) };
    let end = usize::try_from(copied).unwrap_or(0).min(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// The program file's name without its extension ("bf6" for `bf6.exe`).
fn program_name(pid: u32) -> Option<String> {
    let process = crate::process::open_to_wait(pid)?;
    let path = crate::process::image_path(&process)?;
    Some(path.file_stem()?.to_string_lossy().into_owned())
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

    fn window(pid: u32, bounds: Rect, affinity: u32) -> Shown {
        Shown {
            hwnd: 1,
            pid,
            bounds,
            affinity,
            see_through: false,
        }
    }

    /// The front-most window of another process with an affinity that shows in the area is
    /// the one told. Not: our own windows, windows without an affinity, windows elsewhere,
    /// and a game left behind other programs' windows that cover all of the area.
    #[test]
    fn the_front_most_other_window_hiding_in_the_area_is_told() {
        let screen = rect(0, 0, 1920, 1080);
        let game = window(7, screen, WDA_EXCLUDEFROMCAPTURE.0);
        let video = window(8, rect(100, 100, 500, 400), 1);
        let ours = window(1, screen, 0);
        let other_monitor = window(10, rect(1920, 0, 3840, 1080), 1);
        let all = [ours, other_monitor, video, game];
        assert_eq!(hiding_over(&all, screen, 1), Some((video, Hides::Black)));
        let zone = rect(600, 600, 800, 800);
        assert_eq!(hiding_over(&all, zone, 1), Some((game, Hides::Excluded)));

        // Alt+Tab to Discord, the borderless game behind: Discord and the taskbar cover it.
        let discord = window(9, rect(0, 0, 1920, 1040), 0);
        let taskbar = window(11, rect(0, 1040, 1920, 1080), 0);
        let behind = [ours, discord, taskbar, game];
        assert_eq!(hiding_over(&behind, screen, 1), None);
        // A strip of the game still shows, so it is told.
        let narrower = window(9, rect(0, 0, 1900, 1040), 0);
        let strip = [narrower, taskbar, game];
        assert_eq!(
            hiding_over(&strip, screen, 1),
            Some((game, Hides::Excluded))
        );
        // A click-through overlay in front covers nothing.
        let overlay = Shown {
            see_through: true,
            ..discord
        };
        let through = [overlay, taskbar, game];
        assert_eq!(
            hiding_over(&through, screen, 1),
            Some((game, Hides::Excluded))
        );
    }

    #[test]
    fn raw_rect_may_overlap_rejects_empty_and_disjoint_windows() {
        let target = Some(pad_for_frame_bounds(rect(100, 100, 500, 400)));
        assert!(!raw_rect_may_overlap(rect(100, 100, 100, 400), target));
        assert!(!raw_rect_may_overlap(rect(600, 100, 900, 400), target));
        assert!(!raw_rect_may_overlap(
            rect(-32000, -32000, -31800, -31900),
            target
        ));
        // Within 16 px padding of target: kept for exact DWM frame check.
        assert!(raw_rect_may_overlap(rect(510, 100, 700, 400), target));
        assert!(raw_rect_may_overlap(rect(200, 200, 300, 300), target));
        assert!(raw_rect_may_overlap(rect(0, 0, 10, 10), None));
        assert!(!raw_rect_may_overlap(rect(0, 0, 0, 10), None));
    }
}
