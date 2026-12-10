//! A normal window with Windows' own title bar and caption buttons and Mica behind it:
//! Core's editor, and the video helper's clip window.
//!
//! The window has `WS_OVERLAPPEDWINDOW` and `WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW`
//! ([`frame_outer_for`]), its frame extended over the whole client area and DWM's
//! main-window backdrop ([`mica_or_solid`], through `snip_win::apply_mica`); the client area
//! is a paced, premultiplied DirectComposition swap chain, clear where the Mica shows and
//! painted elsewhere. Without Mica (before Windows 11 22H2) the client area paints Mica's
//! base colour itself ([`MICA_BASE_DARK`], [`MICA_BASE_LIGHT`]).

use snip_geometry::{Rect, Size};
use snip_win::WinError;
use tracing::info;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, IDC_ARROW, LoadCursorW, LoadIconW, RegisterClassExW, WNDCLASSEXW, WNDPROC,
    WS_EX_APPWINDOW, WS_EX_NOREDIRECTIONBITMAP, WS_OVERLAPPEDWINDOW,
};
use windows::core::PCWSTR;

/// The client area's colour where the Mica would be, without Mica: Mica's base colours
/// (SolidBackgroundFillColorBase, dark and light).
pub const MICA_BASE_DARK: [u8; 4] = [0x20, 0x20, 0x20, 0xff];
/// See [`MICA_BASE_DARK`].
pub const MICA_BASE_LIGHT: [u8; 4] = [0xf3, 0xf3, 0xf3, 0xff];

/// The colour a frame's client area paints itself where the Mica would be, in theme
/// `dark`: Mica's base colour; while a contrast theme is on, its Window colour, and then
/// always ([`frame_paints_base`]).
pub fn mica_base(dark: bool) -> [u8; 4] {
    match crate::contrast::current() {
        Some(c) => c.window,
        None if dark => MICA_BASE_DARK,
        None => MICA_BASE_LIGHT,
    }
}

/// Whether a frame whose Mica is on (`mica`) paints [`mica_base`] itself: without Mica,
/// and in a contrast theme, which has no material.
pub fn frame_paints_base(mica: bool) -> bool {
    !mica || crate::contrast::is_on()
}

/// Registers the window class `class` with the window procedure `proc`, snip's app icon
/// (the program's icon resource 1) and the arrow cursor. Registering again fails
/// harmlessly. `class` must live as long as the program (a `w!` literal): Windows keeps
/// the class under that name.
pub fn register_frame_class(class: PCWSTR, proc: WNDPROC) -> Result<(), WinError> {
    // SAFETY: plain calls; the class's strings are static and the procedure lives for the
    // program. Registering again fails harmlessly.
    unsafe {
        let instance = GetModuleHandleW(None)
            .map_err(|e| WinError::new("frame: GetModuleHandleW", e.code().0))?;
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        // snip's app icon, the program's icon resource 1 (none in a test program: Windows'
        // default then). Windows picks the small size from the same resource.
        let icon = LoadIconW(
            Some(instance.into()),
            PCWSTR(std::ptr::without_provenance(1)),
        )
        .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: proc,
            hInstance: instance.into(),
            hCursor: cursor,
            hIcon: icon,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
    Ok(())
}

/// The scale of the window `hwnd` in percent, from its DPI: 100 when it cannot be read.
pub fn frame_scale(hwnd: isize) -> u32 {
    // SAFETY: a plain query on our window.
    let dpi = unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) };
    if dpi == 0 {
        100
    } else {
        ((dpi * 100 + 48) / 96).clamp(100, 500)
    }
}

/// The size of the client area of `hwnd`, pixels; empty when it cannot be read.
pub fn frame_client_size(hwnd: isize) -> Size {
    let mut r = RECT::default();
    // SAFETY: `r` is a live local; a stale window only fails.
    let _ = unsafe { GetClientRect(HWND(hwnd as *mut _), &mut r) };
    Size {
        w: (r.right - r.left).max(0) as u32,
        h: (r.bottom - r.top).max(0) as u32,
    }
}

/// The window rectangle whose client area is `client` at `dpi`, for a window of
/// `WS_OVERLAPPEDWINDOW` with `WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW`.
pub fn frame_outer_for(client: Rect, dpi: u32) -> Rect {
    let mut r = RECT {
        left: client.left,
        top: client.top,
        right: client.right,
        bottom: client.bottom,
    };
    // SAFETY: `r` is a live local.
    let _ = unsafe {
        AdjustWindowRectExForDpi(
            &mut r,
            WS_OVERLAPPEDWINDOW,
            false,
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
            dpi,
        )
    };
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// Puts Mica behind `hwnd` in the theme `dark`: true when it is on; false when this
/// Windows has none, and the client area must paint Mica's base colour itself.
pub fn mica_or_solid(hwnd: isize, dark: bool) -> bool {
    match snip_win::apply_mica(hwnd, dark) {
        Ok(()) => true,
        Err(e) => {
            info!("frame: no Mica, painting its colour: {e}");
            false
        }
    }
}
