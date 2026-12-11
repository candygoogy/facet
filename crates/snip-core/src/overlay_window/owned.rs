//! The windows an overlay window owns for a while: pins' chromes, lent to it while it is
//! over them ([`crate::pin::PinManager::cover`]), and the toast and the corner card, lent as
//! they leave ([`crate::preview_window::Preview::cover`]). Destroying a window destroys the
//! windows it owns, so the overlay lets go of them first ([`release_owned`] with [`is_lent`]);
//! their pins take them back, the others hide owned by none. Only those: the thread's IME
//! window, which Windows hands from owner to owner, is left be.

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GW_OWNER, GWLP_HWNDPARENT, GetWindow, SetWindowLongPtrW,
};
use windows::core::BOOL;

/// Whether `hwnd` is one of the windows lent to an overlay window: a pin's chrome, or a
/// transient window ([`snip_render::window::transient::is_lent`]).
pub(super) fn is_lent(hwnd: HWND) -> bool {
    crate::pin::is_chrome_window(hwnd) || snip_render::window::transient::is_lent(hwnd)
}

/// Lets go of every window of this thread that `owner` owns and `lent` says was lent to it:
/// each is owned by none until its own code takes it back, and outlives `owner`'s
/// destruction. How many there were.
pub(super) fn release_owned(owner: HWND, lent: fn(HWND) -> bool) -> usize {
    let mut found: (HWND, Vec<HWND>) = (owner, Vec::new());
    // SAFETY: the callback only touches `found`, which outlives the call; a failed
    // enumeration leaves what it found.
    let _ = unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(collect),
            LPARAM((&raw mut found) as isize),
        )
    };
    found.1.retain(|&w| lent(w));
    for &w in &found.1 {
        // SAFETY: our thread's window; a popup's "parent" slot is its owner.
        unsafe { SetWindowLongPtrW(w, GWLP_HWNDPARENT, 0) };
    }
    found.1.len()
}

unsafe extern "system" fn collect(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `(owner, found)` that `release_owned` passed, alive during the
    // enumeration and used by nothing else meanwhile.
    let (owner, found) = unsafe { &mut *(data.0 as *mut (HWND, Vec<HWND>)) };
    // SAFETY: a plain query; an unowned window gives an error.
    if unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|o| o == *owner) {
        found.push(h);
    }
    BOOL(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IsWindow,
        WINDOW_EX_STYLE, WS_POPUP,
    };
    use windows::core::w;

    fn popup(owner: Option<HWND>) -> HWND {
        // SAFETY: a hidden window of a system class, on this thread.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner,
                None,
                None,
                None,
            )
        }
        .unwrap()
    }

    /// A pin's chrome lent to an overlay window outlives that window's destruction (a
    /// rebuild of the overlay's windows while it holds the chrome).
    #[test]
    fn an_owned_window_outlives_its_released_owner() {
        let owner = popup(None);
        let owned = popup(None);
        // Lent after it was made, as a pin's chrome is.
        // SAFETY: our thread's windows.
        unsafe { SetWindowLongPtrW(owned, GWLP_HWNDPARENT, owner.0 as isize) };
        // SAFETY: a plain query.
        let lent = |h: HWND| unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) } == 7;
        // SAFETY: our thread's window.
        unsafe { SetWindowLongPtrW(owned, GWLP_USERDATA, 7) };
        assert_eq!(release_owned(owner, lent), 1);
        // SAFETY: our thread's windows; plain queries.
        unsafe {
            assert!(GetWindow(owned, GW_OWNER).is_err());
            DestroyWindow(owner).unwrap();
            assert!(IsWindow(Some(owned)).as_bool());
            DestroyWindow(owned).unwrap();
        }
    }
}
