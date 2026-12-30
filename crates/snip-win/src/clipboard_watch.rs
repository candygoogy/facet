//! Hearing a copy Windows makes itself (PrtScn or Alt+PrtScn): a listener for
//! clipboard updates on a window, whether the clipboard now holds a bitmap another process
//! placed, whether it holds a picture at all, and where the active window is. Only
//! [`elevated_copy`] opens the clipboard, to read a bitmap's size, never its pixels.

use std::sync::atomic::{AtomicU32, Ordering};

use snip_geometry::Rect;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW, HBITMAP};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId,
};

use crate::WinError;
use crate::frame::{extended_frame, window_rect};
use crate::keys::window_elevation;

/// `CF_BITMAP`: what Windows' own PrtScn and Alt+PrtScn place.
const CF_BITMAP: u32 = 2;
/// `CF_DIB`, which Windows makes from a `CF_BITMAP` (and the other way round).
const CF_DIB: u32 = 8;

/// `CF_DIBV5`, which Windows makes from either of the two above.
const CF_DIBV5: u32 = 17;

/// Windows' number of what the clipboard holds now: it changes with every copy, by any
/// program. 0 when this process may not use the clipboard. Reads nothing of the content.
pub fn clipboard_number() -> u32 {
    // SAFETY: a plain call; the clipboard need not be open.
    unsafe { GetClipboardSequenceNumber() }
}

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

/// A Windows-style bitmap copy over an administrator window. This is
/// evidence for a notice only. Its size cannot identify the key, or even
/// prove that Windows made the copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyKind {
    /// Matches the active window or its visible frame.
    Window,
    /// Matches the entire virtual screen.
    Screen,
}

/// The kind of copy, where to show the notice and its clipboard sequence.
/// Read only the size of an ownerless bitmap. Ask for the virtual desktop
/// only for a confirmed administrator window, and only if PrtScn is on.
pub fn elevated_copy(screen: impl FnOnce() -> Option<Rect>) -> Option<(CopyKind, Rect, u32)> {
    // SAFETY: plain calls; neither needs the clipboard open.
    let ownerless =
        unsafe { IsClipboardFormatAvailable(CF_BITMAP).is_ok() && GetClipboardOwner().is_err() };
    if !ownerless {
        return None;
    }
    let sequence = clipboard_number();
    // SAFETY: plain call.
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid() || sequence == 0 {
        return None;
    }
    let elevated = window_elevation(foreground);
    if elevated == Some(false) {
        return None;
    }
    let window = window_rect(foreground)?;
    let frame = extended_frame(foreground).unwrap_or(window);
    let size = clipboard_bitmap_size()?;
    // SAFETY: plain query. Do not mix the window or owner of two copies.
    if sequence != clipboard_number() || foreground != unsafe { GetForegroundWindow() } {
        return None;
    }
    // Preserve the window fallback for an unreadable token. Only a
    // confirmed elevated foreground gets the additional screen notice.
    let bounds = if elevated == Some(true) {
        screen()
    } else {
        None
    };
    copy_kind(size, window, frame, bounds).map(|kind| (kind, window, sequence))
}

/// The size of the clipboard's `CF_BITMAP`, opened for no window (a read: the owner stays
/// as it is) and closed at once. `None` when it is busy or holds none.
fn clipboard_bitmap_size() -> Option<(i32, i32)> {
    // SAFETY: plain call; closed below on every path once it succeeded.
    unsafe { OpenClipboard(None) }.ok()?;
    // SAFETY: the clipboard is open on this thread. The handle stays the clipboard's: it is
    // only asked its size, before the clipboard closes.
    let bitmap = unsafe {
        GetClipboardOwner()
            .is_err()
            .then(|| GetClipboardData(CF_BITMAP).ok())
            .flatten()
    };
    let size = bitmap.and_then(|h| {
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
        (got != 0).then_some((bm.bmWidth, bm.bmHeight.saturating_abs()))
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
        size.0.abs_diff(r.right.saturating_sub(r.left)) <= 1
            && size.1.abs_diff(r.bottom.saturating_sub(r.top)) <= 1
    })
}

fn copy_kind(
    size: (i32, i32),
    window: Rect,
    frame: Rect,
    screen: Option<Rect>,
) -> Option<CopyKind> {
    if let Some(bounds) = screen
        && !bounds.is_empty()
        && u32::try_from(size.0).ok() == Some(bounds.width())
        && u32::try_from(size.1).ok() == Some(bounds.height())
    {
        // If a borderless window fills the desktop either description
        // could fit. The general screenshot notice is true in both cases.
        return Some(CopyKind::Screen);
    }
    copy_fits_window(size, window, frame).then_some(CopyKind::Window)
}

/// The bounds of the foreground window (physical pixels on the virtual desktop with
/// per-monitor DPI awareness), or a one-pixel rectangle at the pointer when there is none;
/// `None` when neither can be read.
pub fn active_window_area() -> Option<Rect> {
    // SAFETY: plain call.
    let foreground = unsafe { GetForegroundWindow() };
    if !foreground.is_invalid()
        && let Some(area) = window_rect(foreground)
    {
        return Some(area);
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
    fn a_whole_screen_copy_needs_the_exact_virtual_size_and_the_shortcut_on() {
        let screen = rect(-1920, -180, 2560, 1440);
        let window = rect(100, 100, 645, 437);
        let classify = |size, bounds| copy_kind(size, window, window, bounds);
        assert_eq!(classify((4480, 1620), Some(screen)), Some(CopyKind::Screen));
        assert_eq!(classify((4480, 1620), None), None);
        for size in [(2560, 1440), (4479, 1620), (4480, 1621)] {
            assert_eq!(classify(size, Some(screen)), None);
        }
        assert_eq!(classify((545, 337), Some(screen)), Some(CopyKind::Window));
        assert_eq!(
            copy_kind((4480, 1620), screen, screen, Some(screen)),
            Some(CopyKind::Screen)
        );
        assert_eq!(
            copy_kind((4480, 1620), screen, screen, None),
            Some(CopyKind::Window)
        );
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
