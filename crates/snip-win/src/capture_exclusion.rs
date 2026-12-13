//! Leaving Facet's own windows out of screen captures (`WDA_EXCLUDEFROMCAPTURE`): the
//! overlay while it captures the screen under it, the corner card and toast, and the
//! recording's bar and zone border.
//!
//! For demos only, `SNIP_DEMO_SHOW_CHROME=1` (read once, when first asked) leaves Facet's
//! own windows capturable, so a screen recording of Facet at work (`cargo xtask demo`)
//! shows its recording bar, border, card and toast. It never touches another program's
//! windows: it only stops Facet from setting the flag on its own. Off by default; any other
//! value, or none, is off. Read only in builds with the `test-hooks` feature: the shipped
//! program always leaves its windows out.

#[cfg(feature = "test-hooks")]
use std::sync::OnceLock;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};

/// The environment variable of the demo switch.
pub const DEMO_SHOW_CHROME_VAR: &str = "SNIP_DEMO_SHOW_CHROME";

/// Whether the demo switch's value `value` turns it on: only `1` does.
pub fn show_chrome_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Whether this process runs with the demo switch on ([`DEMO_SHOW_CHROME_VAR`]), read once.
/// Never without the `test-hooks` feature.
#[cfg(not(feature = "test-hooks"))]
pub fn demo_show_chrome() -> bool {
    false
}

/// Whether this process runs with the demo switch on ([`DEMO_SHOW_CHROME_VAR`]), read once.
#[cfg(feature = "test-hooks")]
pub fn demo_show_chrome() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = show_chrome_from(std::env::var(DEMO_SHOW_CHROME_VAR).ok().as_deref());
        if on {
            tracing::info!(
                "{DEMO_SHOW_CHROME_VAR}=1: Facet's own windows stay capturable (demos only)"
            );
        }
        on
    })
}

/// Leaves Facet's own window `hwnd` out of captures, unless the demo switch is on. True
/// when it is left out now.
pub fn leave_out_of_captures(hwnd: HWND) -> bool {
    leave_out_of_captures_unless(hwnd, demo_show_chrome())
}

/// [`leave_out_of_captures`] with the switch given: with `show_chrome` the window is left
/// as it is (false). Best effort: before Windows 10 2004 the call fails (false).
pub fn leave_out_of_captures_unless(hwnd: HWND, show_chrome: bool) -> bool {
    if show_chrome {
        return false;
    }
    // SAFETY: a plain call; a window of another thread or process only makes it fail.
    unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) }.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowDisplayAffinity, WDA_NONE, WINDOW_EX_STYLE,
        WS_POPUP,
    };
    use windows::core::w;

    #[test]
    fn the_switch_is_off_unless_it_says_1() {
        assert!(!show_chrome_from(None));
        assert!(!show_chrome_from(Some("")));
        assert!(!show_chrome_from(Some("0")));
        assert!(!show_chrome_from(Some("yes")));
        assert!(show_chrome_from(Some("1")));
        assert!(show_chrome_from(Some(" 1 ")));
    }

    fn affinity(hwnd: HWND) -> u32 {
        let mut a = 0u32;
        // SAFETY: our own window; `a` is a live local.
        let _ = unsafe { GetWindowDisplayAffinity(hwnd, &mut a) };
        a
    }

    #[test]
    fn with_the_switch_on_a_window_stays_capturable() {
        // A hidden popup of the system's STATIC class: never shown.
        // SAFETY: a plain window of a system class, destroyed below on this thread.
        let make = || unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("capture exclusion test"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        };
        let (on, off) = (make().unwrap(), make().unwrap());
        assert!(!leave_out_of_captures_unless(on, true));
        assert_eq!(affinity(on), WDA_NONE.0);
        assert!(leave_out_of_captures_unless(off, false));
        assert_eq!(affinity(off), WDA_EXCLUDEFROMCAPTURE.0);
        // SAFETY: our own windows, made above on this thread.
        unsafe {
            let _ = DestroyWindow(on);
            let _ = DestroyWindow(off);
        }
    }
}
