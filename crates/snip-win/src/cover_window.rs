//! A window that covers a whole monitor without being taken for a full-screen game: the
//! overlay's windows and the test pattern's full-screen video window.

use windows::Win32::Foundation::LRESULT;
use windows::Win32::UI::WindowsAndMessaging::{WINDOW_STYLE, WM_NCCALCSIZE, WS_CAPTION, WS_POPUP};

/// The style of a window that covers a monitor: a popup with a caption style, of which
/// nothing shows (its window procedure answers `WM_NCCALCSIZE` with [`hidden_caption`], so
/// the client area is the whole window, with no room for a caption or a frame).
///
/// A borderless window that covers a monitor and has the focus is taken for a full-screen
/// game. On a display with a variable refresh rate the refresh then follows the frames the
/// window presents, from about two seconds after it took the focus until it goes: with
/// FreeSync at 48 to 240 Hz (Radeon RX 9070 XT, Windows 11 build 26300) a drag with a
/// 125 Hz mouse ran the display at 72 to 96 Hz and the overlay's frames at 40 to 55 a
/// second, each waiting two refreshes for its frame signal (2026-11-28). With `WS_BORDER`
/// or the whole of `WS_CAPTION` in its style the same window leaves the display at its
/// rate; a thick frame, or being a pixel smaller or larger than the monitor, does not.
/// Snipping Tool's own overlay window has `WS_CAPTION` (11.2609.15.0), which is the one
/// taken here.
pub const COVER_STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0);

/// What a [`COVER_STYLE`] window's procedure answers first: `WM_NCCALCSIZE` with zero, the
/// rectangle the message brings (the window's) left as it is, which takes the caption and
/// the frame away. `None` for every other message. The first `WM_NCCALCSIZE` comes while
/// the window is being made, so the procedure asks this before anything else.
pub fn hidden_caption(msg: u32) -> Option<LRESULT> {
    (msg == WM_NCCALCSIZE).then_some(LRESULT(0))
}
