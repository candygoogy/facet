//! Hearing a copy Windows makes itself (Alt+PrtScn copies the active window): a listener for
//! clipboard updates on a window, whether the clipboard now holds a bitmap another process
//! placed, whether it holds a picture at all, and where the active window is. Only
//! [`elevated_window_copy`] opens the clipboard, to read a bitmap's size, never its pixels.

use std::sync::atomic::{AtomicU32, Ordering};

use snip_geometry::Rect;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW, HBITMAP};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardOwner,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    RemoveClipboardFormatListener,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
};

use crate::WinError;
use crate::keys::foreground_is_elevated;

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
    static PNG_FORMAT: AtomicU32 = AtomicU32::new(0);
    let mut png = PNG_FORMAT.load(Ordering::Relaxed);
    if png == 0 {
        // SAFETY: a static NUL-terminated name; registering a known name returns its id.
        png = unsafe { RegisterClipboardFormatW(windows::core::w!("PNG")) };
        if png != 0 {
            PNG_FORMAT.store(png, Ordering::Relaxed);
        }
    }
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

/// Windows' own Alt+PrtScn of an administrator window, which the keyboard hook cannot see
/// (Windows keeps an elevated window's keys from a normal program's hook): the clipboard
/// holds a `CF_BITMAP` with no owner (Windows' copy empties the clipboard without a window;
/// every program's copy, snip's included, names its window), the foreground window is
/// elevated, and the bitmap has that window's size ([`copy_fits_window`]; a plain PrtScn
/// copies the whole screen). The window's bounds, where the toast goes, when all three
/// hold. Cheap until the last step: two format and owner queries for any other copy, and
/// the clipboard is opened only to read the bitmap's size.
pub fn elevated_window_copy() -> Option<Rect> {
    // SAFETY: plain calls; neither needs the clipboard open.
    let ownerless =
        unsafe { IsClipboardFormatAvailable(CF_BITMAP).is_ok() && GetClipboardOwner().is_err() };
    if !ownerless || !foreground_is_elevated() {
        return None;
    }
    // SAFETY: plain call.
    let foreground = unsafe { GetForegroundWindow() };
    let mut r = RECT::default();
    // SAFETY: `r` is a live local; a vanished window makes the call fail, which is checked.
    unsafe { GetWindowRect(foreground, &mut r) }.ok()?;
    let window = Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    let mut f = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes one RECT to the pointer, whose size is given.
    let frame = unsafe {
        DwmGetWindowAttribute(
            foreground,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut f).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .map_or(window, |()| Rect {
        left: f.left,
        top: f.top,
        right: f.right,
        bottom: f.bottom,
    });
    let size = clipboard_bitmap_size()?;
    copy_fits_window(size, window, frame).then_some(window)
}

/// The size of the clipboard's `CF_BITMAP`, opened for no window (a read: the owner stays
/// as it is) and closed at once. `None` when it is busy or holds none.
fn clipboard_bitmap_size() -> Option<(i32, i32)> {
    // SAFETY: plain call; closed below on every path once it succeeded.
    unsafe { OpenClipboard(None) }.ok()?;
    // SAFETY: the clipboard is open on this thread. The handle stays the clipboard's: it is
    // only asked its size, before the clipboard closes.
    let size = unsafe { GetClipboardData(CF_BITMAP) }.ok().and_then(|h| {
        let mut bm = BITMAP::default();
        // SAFETY: a live bitmap while the clipboard is open; `bm` is as large as the call
        // is told.
        let got = unsafe {
            GetObjectW(
                HBITMAP(h.0).into(),
                size_of::<BITMAP>() as i32,
                Some((&raw mut bm).cast()),
            )
        };
        (got != 0).then_some((bm.bmWidth, bm.bmHeight.abs()))
    });
    // SAFETY: opened above on this thread.
    let _ = unsafe { CloseClipboard() };
    size
}

/// Whether a copied bitmap of `size` (width, height) is a copy of the window with
/// `GetWindowRect` bounds `window` and DWM frame bounds `frame` (the visible window,
/// without the invisible resize borders): its size equals either, to a pixel.
fn copy_fits_window(size: (i32, i32), window: Rect, frame: Rect) -> bool {
    [window, frame].iter().any(|r| {
        (size.0 - (r.right - r.left)).abs() <= 1 && (size.1 - (r.bottom - r.top)).abs() <= 1
    })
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
    fn only_a_copy_the_size_of_the_window_counts_as_its_copy() {
        // A resizable window: 7 px invisible borders around the visible frame, which Windows'
        // copy leaves out; a dialog without them has both rects the same.
        let window = rect(100, 100, 645, 437);
        let frame = rect(107, 100, 638, 430);
        assert!(
            copy_fits_window((531, 330), window, frame),
            "the visible frame"
        );
        assert!(
            copy_fits_window((545, 337), window, frame),
            "the whole window rect"
        );
        assert!(
            copy_fits_window((532, 330), window, frame),
            "a pixel of rounding"
        );
        // A plain PrtScn over the same window copies the whole screen.
        assert!(!copy_fits_window((3840, 2160), window, frame));
        // Another picture of a size near the window's is not taken for it.
        assert!(!copy_fits_window((531, 340), window, frame));
    }
}
