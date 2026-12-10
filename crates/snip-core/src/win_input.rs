//! Small Windows helpers the overlay, editor and corner card windows share: the point in a
//! mouse message, a key's state, and the text actions' calls out of the window.

use snip_geometry::Point;
use tracing::warn;
use windows::Win32::Foundation::LPARAM;
#[cfg(not(test))]
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};

/// The mouse messages' flag for the main button held (Windows' `MK_LBUTTON`, in a feature
/// this crate does not otherwise need).
pub(crate) const MK_LBUTTON: usize = 0x0001;

/// The point in a mouse message's `lp`, as signed 16-bit values: client coordinates, or
/// screen ones for `WM_MOUSEWHEEL`.
#[inline]
pub(crate) fn client_point(lp: LPARAM) -> Point {
    Point {
        x: i32::from((lp.0 & 0xffff) as u16 as i16),
        y: i32::from(((lp.0 >> 16) & 0xffff) as u16 as i16),
    }
}

/// Whether the key `vk` is held, as of the message being handled.
#[cfg(not(test))]
#[inline]
pub(crate) fn key_down(vk: u16) -> bool {
    // SAFETY: a plain query.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

/// Under test, whether a test holds the key `vk` ([`hold_keys_for_tests`]), never the
/// real keyboard.
#[cfg(test)]
pub(crate) fn key_down(vk: u16) -> bool {
    HELD_FOR_TESTS.with_borrow(|held| held.contains(&vk))
}

#[cfg(test)]
thread_local! {
    /// The keys [`key_down`] says are held on this thread, under test. Not the thread's key
    /// state: Windows brings that into line with the real keyboard when the user presses or
    /// lets go of a key, even on a thread that reads no input and just set it with
    /// `SetKeyboardState`, so a Shift the user held turned a test's Tab into Shift+Tab.
    static HELD_FOR_TESTS: std::cell::RefCell<Vec<u16>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Holds `keys` down, and only them, as [`key_down`] reads them on this thread.
#[cfg(test)]
pub(crate) fn hold_keys_for_tests(keys: &[u16]) {
    HELD_FOR_TESTS.with_borrow_mut(|held| {
        held.clear();
        held.extend_from_slice(keys);
    });
}

/// Whether Ctrl (either one) is held now, whatever the messages handled so far say: right
/// for a window without the focus too, which gets no key messages.
pub(crate) fn ctrl_held() -> bool {
    // SAFETY: a plain query.
    unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0 }
}

/// Whether the main mouse button is held now, whatever the messages handled so far say.
/// `GetAsyncKeyState` reads the physical buttons, so with the buttons swapped (Windows'
/// left-handed setting) the main one is the right one.
pub(crate) fn main_button_held() -> bool {
    // SAFETY: plain queries.
    unsafe {
        let main = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        GetAsyncKeyState(i32::from(main.0)) < 0
    }
}

/// Puts `text` on the clipboard, `false` when it could not (logged as `who`'s).
pub(crate) fn copy_text_now(who: &str, text: &str) -> bool {
    snip_output::copy_text(text)
        .map_err(|e| warn!("{who}: cannot copy the text: {e}"))
        .is_ok()
}

/// Hands `address` to Windows to open, `false` when it could not (logged as `who`'s).
pub(crate) fn open_address_now(who: &str, address: &str) -> bool {
    snip_win::open_address(address)
        .map_err(|e| warn!("{who}: cannot open the QR code's address: {e}"))
        .is_ok()
}
