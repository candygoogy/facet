//! The windows on screen, for Window mode.

use snip_geometry::{Rect, WindowInfo};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindowVisible,
};
use windows::core::BOOL;

/// The top-level windows that are visible, not cloaked (such as windows on other virtual
/// desktops) and not minimised, front to back. Bounds are the visible frame without the
/// shadow, in physical pixels when the process is per-monitor DPI aware.
pub fn window_snapshot() -> Vec<WindowInfo> {
    let mut handles: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes to `handles`, which outlives the call. A failed
    // enumeration leaves what was collected so far.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM((&raw mut handles) as isize)) };
    handles.into_iter().filter_map(describe).collect()
}

unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<HWND>` that `window_snapshot` passed, alive during the
    // enumeration and used by nothing else meanwhile.
    let handles = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
    handles.push(h);
    BOOL(1)
}

/// The window's entry, or `None` if it should not be offered. A window closed since the
/// enumeration makes the calls fail and is left out.
fn describe(h: HWND) -> Option<WindowInfo> {
    // SAFETY: plain queries; a stale handle only makes them fail.
    let shown = unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() };
    if !shown || is_cloaked(h) {
        return None;
    }
    let bounds = frame_bounds(h)?;
    if bounds.is_empty() {
        return None;
    }
    Some(WindowInfo {
        id: h.0 as usize as u64,
        bounds,
        title: title(h),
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

fn frame_bounds(h: HWND) -> Option<Rect> {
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
    if dwm.is_err() {
        // SAFETY: `r` is a valid out pointer.
        unsafe { GetWindowRect(h, &mut r) }.ok()?;
    }
    Some(Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

fn title(h: HWND) -> String {
    // SAFETY: plain query.
    let len = unsafe { GetWindowTextLengthW(h) };
    let mut buf = vec![0u16; usize::try_from(len).unwrap_or(0) + 1];
    // SAFETY: the buffer is valid for its length, which the call is given.
    let copied = unsafe { GetWindowTextW(h, &mut buf) };
    let end = usize::try_from(copied).unwrap_or(0).min(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
