//! Taking a window out of the picture at once: cloaked
//! (`DWMWA_CLOAK`), a window is still there but DWM no longer draws it, so it needs no
//! closing animation to wait out; one compositor pass (`DwmFlush`) later it is off the screen.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmFlush, DwmSetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOW, ShowWindow};
use windows::core::BOOL;

/// Cloaks the window `hwnd`: DWM stops drawing it, though it stays open. True when it
/// worked.
pub fn cloak_window(hwnd: isize) -> bool {
    set_cloak(hwnd, true)
}

/// Puts a window that was shown cloaked (its first frame drawn meanwhile) on the screen the
/// way Windows shows a new window: hidden, uncloaked, then shown and activated, so DWM plays
/// its open animation over the content already presented. Only uncloaking a window shown
/// while cloaked would skip that animation. True when the uncloak worked.
pub fn reveal_window(hwnd: isize) -> bool {
    let target = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: plain calls on a window handle; a stale or foreign handle only makes them fail.
    unsafe {
        let _ = ShowWindow(target, SW_HIDE);
    }
    let uncloaked = set_cloak(hwnd, false);
    // SAFETY: as above.
    unsafe {
        let _ = ShowWindow(target, SW_SHOW);
    }
    uncloaked
}

/// Sets or clears `DWMWA_CLOAK` on `hwnd`. True when it worked.
fn set_cloak(hwnd: isize, cloak: bool) -> bool {
    let value = BOOL::from(cloak);
    // SAFETY: `value` is a live local BOOL, passed with its size, as `DWMWA_CLOAK` expects.
    // A stale or foreign handle only makes the call fail.
    unsafe {
        DwmSetWindowAttribute(
            HWND(hwnd as *mut core::ffi::c_void),
            DWMWA_CLOAK,
            (&raw const value).cast(),
            size_of::<BOOL>() as u32,
        )
    }
    .is_ok()
}

/// Waits for DWM's next composition pass (`DwmFlush`), so a change just made (a cloak) is on
/// the screen when it returns: one refresh of the display, about 4 ms at 240 Hz. Blocks;
/// call it off the UI thread. True when it worked.
pub fn wait_for_composition() -> bool {
    // SAFETY: no arguments; it only blocks the calling thread until DWM presents.
    unsafe { DwmFlush() }.is_ok()
}
