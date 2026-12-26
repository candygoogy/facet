//! Taking a window out of the picture at once: cloaked
//! (`DWMWA_CLOAK`), a window is still there but DWM no longer draws it, so it needs no
//! closing animation to wait out; one compositor pass (`DwmFlush`) later it is off the screen.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAK, DWMWA_CLOAKED, DwmFlush, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::core::BOOL;

/// Cloaks the window `hwnd`: DWM stops drawing it, though it stays open. True when it
/// worked.
pub fn cloak_window(hwnd: isize) -> bool {
    let value = BOOL::from(true);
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

/// Whether DWM hides the window. A failed query counts as visible.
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

/// Waits for DWM's next composition pass (`DwmFlush`), so a change just made (a cloak) is on
/// the screen when it returns: one refresh of the display, about 4 ms at 240 Hz. Blocks;
/// call it off the UI thread. True when it worked.
pub fn wait_for_composition() -> bool {
    // SAFETY: no arguments; it only blocks the calling thread until DWM presents.
    unsafe { DwmFlush() }.is_ok()
}
