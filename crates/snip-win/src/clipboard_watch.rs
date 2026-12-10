//! Hearing a copy Windows makes itself (Alt+PrtScn copies the active window): a listener for
//! clipboard updates on a window, whether the clipboard now holds a bitmap another process
//! placed, whether it holds a picture at all, and where the active window is. Nothing here
//! opens the clipboard or reads what it holds.

use snip_geometry::Rect;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardOwner, IsClipboardFormatAvailable,
    RegisterClipboardFormatW, RemoveClipboardFormatListener,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
};

use crate::WinError;

/// `CF_BITMAP`: what Windows' own PrtScn and Alt+PrtScn place.
const CF_BITMAP: u32 = 2;
/// `CF_DIB`, which Windows makes from a `CF_BITMAP` (and the other way round).
const CF_DIB: u32 = 8;

/// `CF_DIBV5`, which Windows makes from either of the two above.
const CF_DIBV5: u32 = 17;

/// Whether the clipboard holds a picture Facet can pin: a bitmap in any of Windows' forms
/// (`CF_BITMAP`, `CF_DIB`, `CF_DIBV5`, each made from the others) or a "PNG". Only asks
/// which formats are there; the clipboard is not opened, so it is cheap enough for a menu
/// that is opening.
pub fn clipboard_has_picture() -> bool {
    // SAFETY: a static NUL-terminated name; registering a known name returns its id.
    let png = unsafe { RegisterClipboardFormatW(windows::core::w!("PNG")) };
    // SAFETY: plain calls; none needs the clipboard open.
    unsafe {
        [CF_BITMAP, CF_DIB, CF_DIBV5, png]
            .into_iter()
            .filter(|f| *f != 0)
            .any(|f| IsClipboardFormatAvailable(f).is_ok())
    }
}

/// Starts (`on`) or stops sending `WM_CLIPBOARDUPDATE` to `hwnd` after every change of the
/// clipboard. Call it on the thread that owns `hwnd`.
pub fn listen_to_clipboard(hwnd: isize, on: bool) -> Result<(), WinError> {
    let h = HWND(hwnd as *mut _);
    if on {
        // SAFETY: plain call; an invalid window handle makes it fail, which is returned.
        unsafe { AddClipboardFormatListener(h) }
            .map_err(|e| WinError::from_win("AddClipboardFormatListener", &e))
    } else {
        // SAFETY: as above; a window that is not listening makes it fail harmlessly.
        unsafe { RemoveClipboardFormatListener(h) }
            .map_err(|e| WinError::from_win("RemoveClipboardFormatListener", &e))
    }
}

/// Whether the clipboard holds a bitmap (`CF_BITMAP` or `CF_DIB`) whose owner is not a
/// window of this process: snip's own copies do not count. Only asks which formats are
/// there and who owns them; the clipboard is not opened.
pub fn clipboard_has_foreign_bitmap() -> bool {
    // SAFETY: plain calls; neither needs the clipboard open.
    let bitmap = unsafe {
        IsClipboardFormatAvailable(CF_BITMAP).is_ok() || IsClipboardFormatAvailable(CF_DIB).is_ok()
    };
    if !bitmap {
        return false;
    }
    // SAFETY: plain call. No owner (Windows' own copy empties the clipboard without a
    // window) is an error here, and not ours.
    let Ok(owner) = (unsafe { GetClipboardOwner() }) else {
        return true;
    };
    let mut pid = 0u32;
    // SAFETY: `pid` is a live local; a vanished window leaves it 0.
    unsafe { GetWindowThreadProcessId(owner, Some(&mut pid)) };
    // SAFETY: plain call.
    pid != unsafe { GetCurrentProcessId() }
}

/// The bounds of the foreground window (physical pixels on the virtual desktop with
/// per-monitor DPI awareness), or a one-pixel rectangle at the pointer when there is none;
/// `None` when neither can be read.
pub fn active_window_area() -> Option<Rect> {
    // SAFETY: plain call.
    let foreground = unsafe { GetForegroundWindow() };
    let mut r = RECT::default();
    // SAFETY: `r` is a live local; a null or vanished window makes the call fail, which is
    // checked.
    if !foreground.is_invalid() && unsafe { GetWindowRect(foreground, &mut r) }.is_ok() {
        return Some(Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        });
    }
    let mut p = POINT::default();
    // SAFETY: `p` is a live local.
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some(Rect {
        left: p.x,
        top: p.y,
        right: p.x + 1,
        bottom: p.y + 1,
    })
}
