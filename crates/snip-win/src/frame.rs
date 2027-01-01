//! Moving and sizing a window by its client area, in physical pixels: what a window that
//! grows or shrinks over a few frames needs (GPUI sizes a window but cannot move it in the
//! same step), kept within its monitor's work area; and the first show of a window made
//! hidden.

use crate::WinError;
use snip_geometry::Rect;
use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint,
    MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, IDC_ARROW, LoadCursorW, LoadIconW, RegisterClassExW,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, WNDCLASSEXW,
};
use windows::core::PCWSTR;

/// Registers a visible window class with the arrow cursor and optionally the app icon.
/// With no registration context, window creation reports any registration failure.
///
/// # Safety
/// The class name and procedure must be valid for the program's lifetime.
pub unsafe fn register_class(
    mut class: WNDCLASSEXW,
    app_icon: bool,
    module_context: &'static str,
    registration_context: Option<&'static str>,
) -> Result<HINSTANCE, WinError> {
    // SAFETY: The executable's module is never unloaded.
    let module =
        unsafe { GetModuleHandleW(None) }.map_err(|e| WinError::from_win(module_context, &e))?;
    let instance = HINSTANCE::from(module);
    class.cbSize = size_of::<WNDCLASSEXW>() as u32;
    class.hInstance = instance;
    // SAFETY: A shared system cursor.
    class.hCursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    if app_icon {
        // SAFETY: Resource 1 is the app icon. Test programs may not have one.
        class.hIcon = unsafe { LoadIconW(Some(instance), PCWSTR(std::ptr::without_provenance(1))) }
            .unwrap_or_default();
    }
    // SAFETY: The caller supplies the static class name and procedure.
    if unsafe { RegisterClassExW(&class) } == 0
        && let Some(context) = registration_context
    {
        let error = windows::core::Error::from_thread();
        if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(WinError::from_win(context, &error));
        }
    }
    Ok(instance)
}

/// A window's client area on the screen, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientRect {
    /// The left edge on the virtual screen.
    pub left: i32,
    /// The top edge on the virtual screen.
    pub top: i32,
    /// The width.
    pub width: i32,
    /// The height.
    pub height: i32,
}

/// How far the window's frame reaches past its client area on each side.
#[derive(Debug, Clone, Copy, Default)]
struct FrameEdges {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

fn handle(hwnd: isize) -> HWND {
    HWND(hwnd as *mut core::ffi::c_void)
}

pub(crate) fn rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// The whole window, including any invisible resize borders. An empty rectangle is valid.
pub fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: `r` is a live local. A vanished window makes the call fail.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(rect(r))
}

/// The visible frame without resize borders. Callers choose a fallback if DWM cannot tell.
pub fn extended_frame(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes one RECT, passed with its size.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some(rect(r))
}

/// The window's client area and its frame's edges, as they are now.
fn measure(hwnd: isize) -> Option<(ClientRect, FrameEdges)> {
    let hwnd = handle(hwnd);
    let outer = window_rect(hwnd)?;
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: plain queries into live locals; a stale handle only makes them fail.
    unsafe {
        GetClientRect(hwnd, &mut client).ok()?;
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return None;
        }
    }
    let rect = ClientRect {
        left: origin.x,
        top: origin.y,
        width: client.right - client.left,
        height: client.bottom - client.top,
    };
    let edges = FrameEdges {
        left: rect.left - outer.left,
        top: rect.top - outer.top,
        right: outer.right - (rect.left + rect.width),
        bottom: outer.bottom - (rect.top + rect.height),
    };
    Some((rect, edges))
}

/// The client area of `hwnd` on the screen; `None` when it can't be read.
pub fn client_rect(hwnd: isize) -> Option<ClientRect> {
    measure(hwnd).map(|(rect, _)| rect)
}

/// `rect` (a client area `hwnd` is to take) moved, if need be, so the whole window fits its
/// monitor's work area: its top-left stays where it is unless the window would cross the
/// work area's right or bottom edge, and never goes past its left or top edge. Unchanged
/// when the work area can't be read.
pub fn fit_work_area(hwnd: isize, rect: ClientRect) -> ClientRect {
    let Some((_, edges)) = measure(hwnd) else {
        return rect;
    };
    // SAFETY: MonitorFromWindow accepts a window handle and returns the nearest monitor.
    let monitor = unsafe { MonitorFromWindow(handle(hwnd), MONITOR_DEFAULTTONEAREST) };
    let Some(info) = crate::monitor_info(monitor) else {
        return rect;
    };
    let work = info.monitorInfo.rcWork;
    let fit = |start: i32, size: i32, before: i32, after: i32, low: i32, high: i32| {
        let outer_start = start - before;
        let outer_end = start + size + after;
        let shifted = if outer_end > high {
            outer_start - (outer_end - high)
        } else {
            outer_start
        };
        shifted.max(low) + before
    };
    ClientRect {
        left: fit(
            rect.left,
            rect.width,
            edges.left,
            edges.right,
            work.left,
            work.right,
        ),
        top: fit(
            rect.top,
            rect.height,
            edges.top,
            edges.bottom,
            work.top,
            work.bottom,
        ),
        ..rect
    }
}

/// Moves and sizes `hwnd` so its client area is `rect`, in one step, without activating it
/// or changing its place in the Z order. True when it worked.
pub fn set_client_rect(hwnd: isize, rect: ClientRect) -> bool {
    let Some((_, edges)) = measure(hwnd) else {
        return false;
    };
    // SAFETY: a plain call; a stale handle only makes it fail.
    unsafe {
        SetWindowPos(
            handle(hwnd),
            None,
            rect.left - edges.left,
            rect.top - edges.top,
            rect.width + edges.left + edges.right,
            rect.height + edges.top + edges.bottom,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOCOPYBITS,
        )
    }
    .is_ok()
}

/// The primary monitor's display scale (1.0 is 96 DPI), the one GPUI centres a new window
/// on; 1.0 when Windows cannot tell.
pub fn primary_scale() -> f32 {
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    // SAFETY: plain queries; both pointers are live locals.
    let read = unsafe {
        let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
    };
    if read.is_ok() && dpi_x > 0 {
        dpi_x as f32 / 96.0
    } else {
        1.0
    }
}

/// First show of the window reopened by an update. ShowWindow's first call
/// can honour the launcher's show command instead of the one we pass.
pub fn show_without_activation(hwnd: isize, rect: ClientRect) -> bool {
    set_client_rect(hwnd, rect);
    // SAFETY: no pointers, and a stale window handle makes the call fail.
    unsafe {
        SetWindowPos(
            handle(hwnd),
            None,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE
                | SWP_NOZORDER
                | SWP_NOOWNERZORDER
                | SWP_NOMOVE
                | SWP_NOSIZE
                | SWP_SHOWWINDOW,
        )
    }
    .is_ok()
}

/// Shows `hwnd`, made hidden and never shown yet, for the first time, its client area at
/// `rect`, activated. DWM plays Windows' open animation only for a window's first show (a
/// later show, after a hide, or an uncloak comes on the screen in one frame), so a window
/// that must not be seen before its first frame is made hidden and shown here, not shown
/// cloaked. True when it was placed.
pub fn show_first_time(hwnd: isize, rect: ClientRect) -> bool {
    let placed = set_client_rect(hwnd, rect);
    // SAFETY: a plain call; a stale handle only makes it fail.
    unsafe {
        let _ = ShowWindow(handle(hwnd), SW_SHOWNORMAL);
    }
    placed
}
