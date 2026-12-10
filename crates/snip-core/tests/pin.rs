//! Pin windows. The picture is made up (a gradient), never a capture, and the window is
//! never shown: messages are sent straight to it, so nothing appears on the screen and the
//! mouse is never captured.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used)]

use snip_core::{PinEvent, PinManager, PinOptions};
use snip_geometry::{Bitmap, Point, Rect, Size};
use snip_render::{Backend, Renderer};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONDBLCLK, WM_MOUSEWHEEL};

fn pattern(w: u32, h: u32) -> Bitmap {
    let mut b = Bitmap::new(Size { w, h });
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i % 256) as u8, 0x40, 0x80, 0xff]);
    }
    b
}

fn lparam(p: Point) -> LPARAM {
    LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize)
}

fn rect(left: i32, top: i32, w: i32, h: i32) -> Rect {
    Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// A wheel message of `notches` notches at `at` (on the desktop), with Ctrl or not.
fn wheel(hwnd: HWND, notches: i16, ctrl: bool, at: Point) {
    let delta = (notches * 120) as u16 as usize;
    let keys = if ctrl { 0x0008 } else { 0 };
    // SAFETY: a message to our own window, on its thread.
    unsafe {
        SendMessageW(
            hwnd,
            WM_MOUSEWHEEL,
            Some(WPARAM((delta << 16) | keys)),
            Some(lparam(at)),
        )
    };
}

#[test]
fn pin_window_zooms_around_the_pointer_and_closes_on_double_click() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    let at = Point { x: 100, y: 120 };
    let id = pins.pin_bitmap(&renderer, &pattern(40, 30), at).unwrap();
    assert_eq!(pins.count(), 1);
    // One picture pixel per screen pixel, where the picture was.
    assert_eq!(pins.rect(id), Some(rect(100, 120, 40, 30)));
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);

    // One notch in with the pointer on the top-left pixel: it stays, the window grows.
    wheel(hwnd, 1, false, at);
    assert_eq!(pins.zoom(id), Some(1.1));
    assert_eq!(pins.rect(id), Some(rect(100, 120, 44, 33)));
    // Ctrl+wheel: opacity, the size unchanged.
    wheel(hwnd, -1, true, at);
    assert_eq!(pins.opacity(id), Some(90));
    assert_eq!(pins.rect(id), Some(rect(100, 120, 44, 33)));
    let events = pins.take_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, PinEvent::Zoomed { zoom, .. } if *zoom == 1.1))
    );
    assert!(events.contains(&PinEvent::Opacity { id, percent: 90 }));

    // SAFETY: a message to our own window, on its thread.
    unsafe {
        SendMessageW(
            hwnd,
            WM_LBUTTONDBLCLK,
            Some(WPARAM(1)),
            Some(lparam(Point { x: 5, y: 5 })),
        )
    };
    let events = pins.take_events();
    assert_eq!(events, vec![PinEvent::Closing(id), PinEvent::Closed(id)]);
    assert_eq!(pins.count(), 0);
    assert_eq!(pins.rect(id), None);
}
