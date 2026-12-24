//! Mica behind a normal window with Windows' own title bar.
//!
//! DWM draws the main-window backdrop (`DWMSBT_MAINWINDOW`, Mica) behind the title bar and,
//! with the frame extended over the whole client area, behind the client area too, wherever
//! the window's content is clear. The content must therefore be a premultiplied-alpha swap
//! chain composed through DirectComposition (`WS_EX_NOREDIRECTIONBITMAP`), as the corner
//! card's is. The title bar, its caption buttons and snap layouts stay Windows' own.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWMSBT_MAINWINDOW, DWMSBT_TABBEDWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmExtendFrameIntoClientArea,
    DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE;
use windows::core::{BOOL, PCWSTR};

use crate::WinError;

/// The value of `DWMWA_SYSTEMBACKDROP_TYPE` for Mica (`DWMSBT_MAINWINDOW`).
pub const MICA_BACKDROP: i32 = DWMSBT_MAINWINDOW.0;
/// Its value for Mica Alt (`DWMSBT_TABBEDWINDOW`), which the home and settings window has.
pub const MICA_ALT_BACKDROP: i32 = DWMSBT_TABBEDWINDOW.0;

fn handle(hwnd: isize) -> HWND {
    HWND(hwnd as *mut core::ffi::c_void)
}

/// Sets one DWM attribute of `hwnd` to `value`.
fn set<T>(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: T) -> windows::core::Result<()> {
    // SAFETY: `value` is a live local of the size passed, as each attribute used here
    // expects (BOOL or DWM_SYSTEMBACKDROP_TYPE, 4 bytes each). A stale handle only fails.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attribute,
            (&raw const value).cast(),
            size_of::<T>() as u32,
        )
    }
}

/// Puts Mica behind the window `hwnd` (not shown yet, or shown), its title bar and frame in
/// the theme `dark`. Fails when this Windows has no Mica (before Windows 11 22H2) or DWM
/// refuses it; the caller then paints an opaque surface itself.
pub fn apply_mica(hwnd: isize, dark: bool) -> Result<(), WinError> {
    let hwnd = handle(hwnd);
    // The title bar's colours follow the theme; not worth failing the window for.
    let _ = set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL::from(dark));
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    // SAFETY: `margins` is a live local; a stale handle only fails.
    unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) }
        .map_err(|e| WinError::from_win("mica: DwmExtendFrameIntoClientArea", &e))?;
    set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_MAINWINDOW)
        .map_err(|e| WinError::from_win("mica: DWMWA_SYSTEMBACKDROP_TYPE", &e))
}

/// Draws the title bar and frame of `hwnd` in the theme `dark` (after a theme change).
pub fn set_dark_frame(hwnd: isize, dark: bool) {
    let _ = set(
        handle(hwnd),
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        BOOL::from(dark),
    );
}

/// The system backdrop DWM has for `hwnd` (`DWMWA_SYSTEMBACKDROP_TYPE`): [`MICA_BACKDROP`]
/// for Mica, [`MICA_ALT_BACKDROP`] for Mica Alt. `None` when it cannot be read.
pub fn backdrop_type(hwnd: isize) -> Option<i32> {
    let mut value = DWM_SYSTEMBACKDROP_TYPE(0);
    // SAFETY: `value` is a live local of the attribute's size (4 bytes).
    unsafe {
        DwmGetWindowAttribute(
            handle(hwnd),
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw mut value).cast(),
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        )
    }
    .ok()?;
    Some(value.0)
}

/// The area name `WM_SETTINGCHANGE` gives when the app or system theme, or the accent
/// colour, changes.
const THEME_AREA: &str = "ImmersiveColorSet";

/// Whether a `WM_SETTINGCHANGE` naming `area` is a theme change.
pub fn is_theme_area(area: &str) -> bool {
    area == THEME_AREA
}

/// Whether the window message `msg` with `lparam` tells that the theme (dark or light) or
/// the accent colour changed: `WM_SETTINGCHANGE` naming "ImmersiveColorSet". A window that
/// follows the theme reads it again ([`crate::is_dark_mode`]) and calls [`set_dark_frame`].
///
/// Each window procedure asks this itself: snip-win does not own the windows' procedures,
/// and hooking them (subclassing) would need comctl32's version 6.
pub fn is_theme_change(msg: u32, lparam: isize) -> bool {
    if msg != WM_SETTINGCHANGE || lparam == 0 {
        return false;
    }
    // SAFETY: for WM_SETTINGCHANGE a non-zero lParam points to a NUL-terminated string that
    // lives while the message is handled (Windows' documentation of the message).
    let area = unsafe { PCWSTR(lparam as *const u16).to_string() };
    area.is_ok_and(|a| is_theme_area(&a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_colour_set_change_is_a_theme_change() {
        let name: Vec<u16> = "ImmersiveColorSet\0".encode_utf16().collect();
        let ptr = name.as_ptr() as isize;
        assert!(is_theme_change(WM_SETTINGCHANGE, ptr));
        assert!(!is_theme_change(WM_SETTINGCHANGE, 0));
        assert!(!is_theme_change(WM_SETTINGCHANGE + 1, ptr));
        let other: Vec<u16> = "Policy\0".encode_utf16().collect();
        assert!(!is_theme_change(WM_SETTINGCHANGE, other.as_ptr() as isize));
    }
}
