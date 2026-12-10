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

fn manager() -> PinManager {
    PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    })
}

/// A pin's frame (its edge and shadow, in its chrome's window) comes with the pin, before
/// any hover, round it the same each side, and follows its zoom.
#[test]
fn a_pin_frame_shows_at_rest_and_follows_the_zoom() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    pins.prepare_spare(&renderer);
    let at = Point { x: 300, y: 200 };
    let id = pins.pin_bitmap(&renderer, &pattern(40, 30), at).unwrap();
    let around = |pin: Rect, chrome: Rect| {
        let m = pin.left - chrome.left;
        assert!(m > 0, "{chrome:?} round {pin:?}");
        assert_eq!(
            (
                pin.top - chrome.top,
                chrome.right - pin.right,
                chrome.bottom - pin.bottom
            ),
            (m, m, m)
        );
    };
    around(pins.rect(id).unwrap(), pins.chrome_rect(id).unwrap());
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    wheel(hwnd, 1, false, at);
    assert_eq!(pins.rect(id), Some(rect(300, 200, 44, 33)));
    around(pins.rect(id).unwrap(), pins.chrome_rect(id).unwrap());
}

/// "Close all pins" closes every pin; the count the tray menu shows follows.
#[test]
fn close_all_closes_every_pin() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    for x in [0, 100, 200] {
        pins.pin_bitmap(&renderer, &pattern(20, 20), Point { x, y: 0 })
            .unwrap();
    }
    assert_eq!(pins.count(), 3);
    pins.close_all();
    let closed = pins
        .take_events()
        .into_iter()
        .filter(|e| matches!(e, PinEvent::Closed(_)))
        .count();
    assert_eq!((closed, pins.count()), (3, 0));
}

/// After a device loss each pin is made again from its PNG at the same place, zoom and
/// opacity, keeping its id; one whose PNG has not come yet closes.
#[test]
fn a_device_loss_rebuilds_pins_from_their_png() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let picture = pattern(40, 30);
    let kept = pins
        .pin_bitmap(&renderer, &picture, Point { x: 50, y: 60 })
        .unwrap();
    let waiting = pins
        .pin_bitmap(&renderer, &picture, Point { x: 300, y: 60 })
        .unwrap();
    pins.set_png(kept, snip_output::encode_png(&picture));
    pins.set_zoom(kept, 2.0);
    pins.set_opacity(kept, 60);
    let before = pins.rect(kept);
    pins.take_events();

    let (made, closed) = pins.rebuild(&renderer);
    assert_eq!((made, closed), (1, vec![waiting]));
    assert_eq!(pins.ids(), vec![kept]);
    assert_eq!(pins.rect(kept), before);
    assert_eq!(pins.zoom(kept), Some(2.0));
    assert_eq!(pins.opacity(kept), Some(60));
    assert_eq!(pins.picture_size(kept), Some(Size { w: 40, h: 30 }));
    assert!(pins.png(kept).is_some());
    assert_eq!(pins.take_events(), vec![PinEvent::Closed(waiting)]);
}
