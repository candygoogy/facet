//! Pin windows. The picture is made up (a gradient), never a capture, and the window is
//! never shown: messages are sent straight to it, so nothing appears on the screen and the
//! mouse is never captured.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used)]

use snip_core::{PinEvent, PinManager, PinOptions};
use snip_geometry::{Bitmap, Point, Rect, Size};
use snip_render::{Backend, Renderer};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};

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

/// A pin's frame (its shadow, ring and badge, in its chrome's window) comes with the pin, before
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

/// Alt+F4 (Windows' `SC_CLOSE`) and `WM_CLOSE` on a pin close it the pin's own way, with
/// its Closing and Closed: the window is never destroyed behind the manager's back, and
/// it waits as the spare.
#[test]
fn alt_f4_and_wm_close_close_the_pin_its_own_way() {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SC_CLOSE, WM_CLOSE, WM_SYSCOMMAND};
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    for (msg, wp) in [(WM_SYSCOMMAND, SC_CLOSE as usize), (WM_CLOSE, 0)] {
        let id = pins
            .pin_bitmap(&renderer, &pattern(20, 20), Point { x: 0, y: 0 })
            .unwrap();
        let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
        // SAFETY: a message to our own window, on its thread.
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(LPARAM(0))) };
        // SAFETY: a plain query.
        let alive = unsafe { IsWindow(Some(hwnd)) }.as_bool();
        assert!(alive, "message {msg:#x}");
        assert_eq!(
            pins.take_events(),
            vec![PinEvent::Closing(id), PinEvent::Closed(id)]
        );
        assert_eq!(pins.count(), 0);
    }
    // The spare (a closed pin's window) is alive and makes the next pin.
    let id = pins
        .pin_bitmap(&renderer, &pattern(20, 20), Point { x: 0, y: 0 })
        .unwrap();
    assert!(pins.rect(id).is_some_and(|r| r.width() == 20));
}

/// A pin closing when the device is lost is not made again: it ends, with its Closed.
#[test]
fn a_device_loss_does_not_revive_a_closing_pin() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let picture = pattern(20, 20);
    let kept = pins
        .pin_bitmap(&renderer, &picture, Point { x: 0, y: 0 })
        .unwrap();
    let closing = pins
        .pin_bitmap(&renderer, &picture, Point { x: 100, y: 0 })
        .unwrap();
    for id in [kept, closing] {
        pins.set_png(id, snip_output::encode_png(&picture));
    }
    pins.take_events();
    pins.close(closing);

    let (made, closed) = pins.rebuild(&renderer);
    assert_eq!((made, closed), (1, vec![]));
    assert_eq!(pins.ids(), vec![kept]);
    assert_eq!(
        pins.take_events(),
        vec![PinEvent::Closing(closing), PinEvent::Closed(closing)]
    );
}

/// Copy, Save as or Open in editor asked before the pin's PNG came waits for it (the
/// last asked), and comes back with it; a closed pin keeps none.
#[test]
fn a_request_before_the_png_waits_for_it() {
    use snip_core::PinRequest;
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let picture = pattern(20, 20);
    let id = pins
        .pin_bitmap(&renderer, &picture, Point { x: 0, y: 0 })
        .unwrap();
    assert!(pins.wait_for_png(id, PinRequest::Copy));
    assert!(pins.wait_for_png(id, PinRequest::SaveAs));
    assert_eq!(
        pins.set_png(id, snip_output::encode_png(&picture)),
        Some(PinRequest::SaveAs)
    );
    // Done once.
    assert_eq!(pins.set_png(id, snip_output::encode_png(&picture)), None);

    pins.close(id);
    assert!(!pins.wait_for_png(id, PinRequest::Edit));
}

#[test]
fn a_pin_chrome_follows_every_drag_move() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    pins.prepare_spare(&renderer);
    let at = Point { x: 200, y: 180 };
    let id = pins.pin_bitmap(&renderer, &pattern(80, 60), at).unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    let initial_pin = pins.rect(id).unwrap();
    let initial_chrome = pins.chrome_rect(id).unwrap();
    let margin = initial_pin.left - initial_chrome.left;
    assert!(margin > 0);
    assert_eq!(
        initial_chrome,
        Rect {
            left: initial_pin.left - margin,
            top: initial_pin.top - margin,
            right: initial_pin.right + margin,
            bottom: initial_pin.bottom + margin,
        }
    );

    let grab = Point { x: 20, y: 15 };
    // SAFETY: messages to our own hidden window, on its thread.
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lparam(grab)));
        // A move under 3 DIP is not a drag yet: the pin stays (and keeps its arrow).
        let nudge = Point {
            x: grab.x + 2,
            y: grab.y + 1,
        };
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(lparam(nudge)));
        assert_eq!(pins.rect(id).unwrap(), initial_pin);
        for delta in [
            Point { x: 10, y: 5 },
            Point { x: 37, y: -12 },
            Point { x: -18, y: 44 },
            Point { x: 120, y: 80 },
        ] {
            let cur = Point {
                x: grab.x + delta.x,
                y: grab.y + delta.y,
            };
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(lparam(cur)));
            let p = pins.rect(id).unwrap();
            let c = pins.chrome_rect(id).unwrap();
            assert_eq!(
                c,
                Rect {
                    left: p.left - margin,
                    top: p.top - margin,
                    right: p.right + margin,
                    bottom: p.bottom + margin,
                },
                "after delta {delta:?}: pin={p:?} chrome={c:?}"
            );
        }
        SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(lparam(grab)));
    }
}

/// The pointer resting on a pin asks for its hint while some are left; each one shown
/// counts, once; after a pin has been zoomed, never again.
#[test]
fn the_pin_hint_shows_until_a_pin_is_zoomed() {
    use windows::Win32::UI::WindowsAndMessaging::WM_TIMER;
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    pins.prepare_spare(&renderer);
    pins.set_hint_shown(1);
    let id = pins
        .pin_bitmap(&renderer, &pattern(120, 90), Point { x: 200, y: 180 })
        .unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    pins.take_events();
    // The pointer moves to `at` and rests there (the window's rest timer, sent).
    let rest = |pins: &mut PinManager, at: Point| -> Option<Point> {
        // SAFETY: messages to our own hidden window, on its thread.
        unsafe {
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(lparam(at)));
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(2)), Some(LPARAM(0)));
        }
        pins.take_events().into_iter().find_map(|e| match e {
            PinEvent::Hint { id: of, at } if of == id => Some(at),
            _ => None,
        })
    };
    let at = Point { x: 30, y: 20 };
    assert_eq!(rest(&mut pins, at), Some(at));
    assert_eq!(
        pins.show_hint(&renderer, id, at),
        Some(2),
        "the second time"
    );
    assert_eq!(pins.show_hint(&renderer, id, at), None, "already showing");
    let at = rest(&mut pins, Point { x: 40, y: 25 }).unwrap();
    // A pin is zoomed: the hint is done, for every pin, once.
    assert!(pins.hint_done());
    assert!(!pins.hint_done());
    assert_eq!(pins.show_hint(&renderer, id, at), None);
    assert_eq!(rest(&mut pins, Point { x: 50, y: 30 }), None);
}
