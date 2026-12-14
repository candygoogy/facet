//! Puts a window that was just shown in front, at the moment it is shown.
//!
//! Showing a window brings it to the front only while Windows lets this program take the
//! foreground. When it does not, the show still makes the window the active one of its
//! thread, but places it in the z-order behind the window in front. From a notification
//! clicked in the notification centre that window is a hidden one of the shell, far down
//! (`ApplicationManager_DesktopShellWindow` of explorer.exe on 2026-12-12), so the new
//! window lands under every normal window. [`crate::try_foreground`] then gets it the
//! foreground, and changes nothing in the z-order: a window already active in its thread
//! is not put on top again. It ends up the foreground window, with the keyboard, under the
//! other programs' windows, and its entrance plays there unseen.
//!
//! [`bring_shown`] closes that gap in the same call: a window that the show left behind and
//! that took the foreground is raised to the top of its band at once, before a frame of
//! its entrance is composed. A window the show brought to the front (every other way an
//! editor opens) is left as it is, with no call added. Nothing is watched or done later.

use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongW,
    GetWindowRect, GetWindowThreadProcessId, HWND_TOP, IsIconic, IsWindowVisible, SWP_NOMOVE,
    SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

use crate::ForegroundTry;

/// How a window just shown got to the front ([`bring_shown`]), for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// The foreground window right after the show, as "class exe": the window itself when
    /// showing it brought it to the front.
    pub before: String,
    /// How taking the foreground went.
    pub front: ForegroundTry,
    /// The raise, when the show had left the window behind.
    pub raise: Option<Raise>,
}

/// A window raised to the top of the z-order because showing it had left it behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raise {
    /// Up to three other programs' windows that covered it before, nearest first.
    pub covered_before: Vec<String>,
    /// Windows accepted the raise.
    pub raised: bool,
    /// What still covers it after: empty when it is on top.
    pub covered_after: Vec<String>,
}

/// Whether a window just shown is raised to the top of the z-order: the show did not
/// bring it to the front (Windows refused the activation and placed it behind the window
/// in front), and it took the foreground afterwards. Not when the show put it in front
/// (it is on top already), and never when the foreground was refused too: it stays behind
/// the program the user is in.
fn raise_after_show(shown_in_front: bool, took_foreground: bool) -> bool {
    !shown_in_front && took_foreground
}

/// `hwnd`, of this thread, was shown just now: takes the foreground for it
/// ([`crate::try_foreground`]) and, when the show had left it behind
/// ([`raise_after_show`]), raises it to the top of its band, so it is in front from its
/// first frame on. Call it right after the show, on the thread that owns `hwnd`.
pub fn bring_shown(hwnd: isize) -> Shown {
    // SAFETY: plain call.
    let foreground = unsafe { GetForegroundWindow() }.0 as isize;
    let before = describe_window(foreground);
    let front = crate::try_foreground(hwnd);
    let raise = raise_after_show(foreground == hwnd, front.ours).then(|| raise_shown(hwnd));
    Shown {
        before,
        front,
        raise,
    }
}

/// Raises `hwnd` (of this thread, already holding the foreground) to the top of its z-order
/// band and reports which other programs' windows covered it before and after.
pub fn raise_shown(hwnd: isize) -> Raise {
    let window = HWND(hwnd as *mut _);
    let covered_before = covering(window);
    // SAFETY: our window, on this thread; moved to the top of its band only. It is
    // the foreground window, so Windows does not hold it under another program's.
    let raised =
        unsafe { SetWindowPos(window, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE) }
            .is_ok();
    Raise {
        covered_before,
        raised,
        covered_after: covering(window),
    }
}

/// `hwnd` as "class exe", for the log; "none" for no window.
pub fn describe_window(hwnd: isize) -> String {
    describe(hwnd)
}

/// Up to three other programs' windows above `window` in the z-order that overlap it, as
/// "class exe", nearest first: shown, not minimized, not cloaked, not always on top (those
/// stay above any window) and not click-through.
fn covering(window: HWND) -> Vec<String> {
    let Some(mine) = frame(window) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut at = window;
    // A bound against a z-order that changes under the walk.
    for _ in 0..512 {
        // SAFETY: plain call; the end of the list or a vanished handle is an error.
        let Ok(above) = (unsafe { GetWindow(at, GW_HWNDPREV) }) else {
            break;
        };
        at = above;
        // SAFETY: plain calls; a vanished handle answers false or 0.
        let (shown, ex) = unsafe {
            (
                IsWindowVisible(above).as_bool() && !IsIconic(above).as_bool(),
                GetWindowLongW(above, GWL_EXSTYLE) as u32,
            )
        };
        if !shown
            || ex & (WS_EX_TOPMOST.0 | WS_EX_TRANSPARENT.0) != 0
            || is_cloaked(above)
            || crate::on_top::of_this_process(above.0 as isize)
        {
            continue;
        }
        if frame(above).is_some_and(|r| overlap(&r, &mine)) {
            found.push(describe(above.0 as isize));
            if found.len() == 3 {
                break;
            }
        }
    }
    found
}

/// Whether two rectangles share any area.
fn overlap(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// The visible frame of `h` (without the invisible resize borders), its window rectangle
/// when DWM cannot tell.
fn frame(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes one RECT to the pointer, whose size is
    // given.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_ok() {
        return Some(r);
    }
    // SAFETY: `r` is a live local.
    unsafe { GetWindowRect(h, &mut r) }.ok().map(|()| r)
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

/// `hwnd` as "class exe", for the log; "none" for no window.
fn describe(hwnd: isize) -> String {
    if hwnd == 0 {
        return "none".to_owned();
    }
    format!("{} {}", class_name(hwnd), exe_name(hwnd))
}

/// The window class of `hwnd`, for the log; empty when it cannot be read.
fn class_name(hwnd: isize) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: `buf` is a live local; an invalid handle returns 0.
    let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut buf) };
    String::from_utf16_lossy(buf.get(..len.max(0) as usize).unwrap_or_default())
}

/// The file name of the program that owns `hwnd` (no folder), for the log; empty when it
/// cannot be read.
fn exe_name(hwnd: isize) -> String {
    let mut pid = 0;
    // SAFETY: plain call; an invalid handle leaves `pid` 0.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    // SAFETY: plain query; the handle is closed before returning.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `process` is a valid handle; `buf` holds `len` UTF-16 code units.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    // SAFETY: `process` came from `OpenProcess` and is not used afterwards.
    let _ = unsafe { CloseHandle(process) };
    if !ok {
        return String::new();
    }
    let path = String::from_utf16_lossy(buf.get(..len as usize).unwrap_or_default());
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The notification centre's case: the show left the window behind (the foreground was
    /// still the shell's window), then it took the foreground. Raised at once. A window the
    /// show brought to the front is on top already, and one refused the foreground stays
    /// behind the program the user is in.
    #[test]
    fn a_window_shown_behind_that_took_the_foreground_is_raised_and_no_other() {
        assert!(raise_after_show(false, true));
        assert!(!raise_after_show(true, true));
        assert!(!raise_after_show(false, false));
    }
}
