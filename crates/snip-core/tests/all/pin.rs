//! Pin windows. The picture is made up (a gradient), never a capture, and the window is
//! never shown: messages are sent straight to it, so nothing appears on the screen and the
//! mouse is never captured.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use snip_core::{PinEvent, PinManager, PinOptions};
use snip_geometry::{Bitmap, Point, Rect, Size};
use snip_render::{Backend, Renderer};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL,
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

/// `MK_CONTROL` and `MK_SHIFT` in a wheel message's key state.
const CTRL: usize = 0x0008;
const SHIFT: usize = 0x0004;

/// A wheel message `msg` of `units` wheel units (120 a notch) at `at` (on the desktop),
/// with the keys `keys` down.
fn wheel_units(hwnd: HWND, msg: u32, units: i16, keys: usize, at: Point) {
    let delta = units as u16 as usize;
    // SAFETY: a message to our own window, on its thread.
    unsafe {
        SendMessageW(
            hwnd,
            msg,
            Some(WPARAM((delta << 16) | keys)),
            Some(lparam(at)),
        )
    };
}

/// A wheel message of `notches` notches at `at` (on the desktop), with Ctrl or not.
fn wheel(hwnd: HWND, notches: i16, ctrl: bool, at: Point) {
    let keys = if ctrl { CTRL } else { 0 };
    wheel_units(hwnd, WM_MOUSEWHEEL, notches * 120, keys, at);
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
    wheel(hwnd, 1, true, at);
    assert_eq!(pins.zoom(id), Some(1.1));
    assert_eq!(pins.rect(id), Some(rect(100, 120, 44, 33)));
    // Shift+wheel: opacity, the size unchanged.
    wheel_units(hwnd, WM_MOUSEWHEEL, -120, SHIFT, at);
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
    wheel(hwnd, 1, true, at);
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
    pins.set_png(kept, Arc::new(snip_output::encode_png(&picture)));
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
        pins.set_png(id, Arc::new(snip_output::encode_png(&picture)));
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
    // The copy counts from when it was asked for, not from the picture's arrival.
    let copy = PinRequest::Copy(snip_output::ClipTicket::now());
    assert!(pins.wait_for_png(id, copy));
    let png = || Arc::new(snip_output::encode_png(&picture));
    assert_eq!(pins.set_png(id, png()), Some(copy));
    assert!(pins.wait_for_png(id, copy));
    assert!(pins.wait_for_png(id, PinRequest::SaveAs));
    assert_eq!(
        pins.set_png(id, Arc::new(snip_output::encode_png(&picture))),
        Some(PinRequest::SaveAs)
    );
    // Done once.
    assert_eq!(
        pins.set_png(id, Arc::new(snip_output::encode_png(&picture))),
        None
    );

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
    let renderer = std::rc::Rc::new(Renderer::new(Backend::Hardware).unwrap());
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

/// The window's rect on the virtual desktop.
fn window_of(hwnd: HWND) -> Rect {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut r = RECT::default();
    // SAFETY: a plain query of our own window.
    unsafe { GetWindowRect(hwnd, &mut r) }.unwrap();
    rect(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

/// The wheel alone does nothing to a pin: only Ctrl+wheel (a touchpad pinch comes as that)
/// zooms it.
#[test]
fn only_ctrl_wheel_zooms_a_pin() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let at = Point { x: 100, y: 100 };
    let id = pins.pin_bitmap(&renderer, &pattern(200, 100), at).unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    pins.take_events();
    wheel(hwnd, 3, false, at);
    wheel_units(hwnd, WM_MOUSEWHEEL, -40, 0, at);
    assert_eq!(pins.zoom(id), Some(1.0));
    assert_eq!(window_of(hwnd), rect(100, 100, 200, 100));
    assert!(pins.take_events().is_empty(), "no zoom, no label");
    wheel(hwnd, 1, true, at);
    assert_eq!(pins.zoom(id), Some(1.1));
    assert_eq!(window_of(hwnd), rect(100, 100, 220, 110));
    assert!(!pins.take_failed());
}

/// Ctrl+wheel zooms by every unit (a smooth wheel, a pinch), at once: a notch's worth of
/// small steps comes to the same size as the notch, and after every step the window is the
/// picture at its zoom, round the same point, its chrome round it.
#[test]
fn small_ctrl_wheel_steps_zoom_as_one_notch_the_window_in_step() {
    use snip_geometry::pin_size;
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(true),
    });
    pins.prepare_spare(&renderer);
    let picture = Size { w: 200, h: 100 };
    let at = Point { x: 100, y: 100 };
    let fine = pins.pin_bitmap(&renderer, &pattern(200, 100), at).unwrap();
    let notch = pins
        .pin_bitmap(&renderer, &pattern(200, 100), Point { x: 600, y: 100 })
        .unwrap();
    let hwnd = |id| HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    let (fine_hwnd, notch_hwnd) = (hwnd(fine), hwnd(notch));
    let in_step = |pins: &PinManager, id, hwnd: HWND| {
        let window = window_of(hwnd);
        assert_eq!(window.size(), pin_size(picture, pins.zoom(id).unwrap()));
        assert_eq!(Some(window), pins.rect(id));
        let chrome = pins.chrome_rect(id).unwrap();
        let m = window.left - chrome.left;
        assert_eq!(
            (window.top - chrome.top, chrome.right - window.right),
            (m, m)
        );
    };
    // Two notches in, each in 15 steps of 8 units (a precision touchpad), past the detent.
    for _ in 0..30 {
        wheel_units(fine_hwnd, WM_MOUSEWHEEL, 8, CTRL, at);
        in_step(&pins, fine, fine_hwnd);
    }
    for _ in 0..2 {
        wheel(notch_hwnd, 1, true, Point { x: 600, y: 100 });
        in_step(&pins, notch, notch_hwnd);
    }
    // And one out: no window held larger than the pin while it shrinks.
    for _ in 0..15 {
        wheel_units(fine_hwnd, WM_MOUSEWHEEL, -8, CTRL, at);
        in_step(&pins, fine, fine_hwnd);
    }
    wheel(notch_hwnd, -1, true, Point { x: 600, y: 100 });
    in_step(&pins, notch, notch_hwnd);
    let (a, b) = (pins.zoom(fine).unwrap(), pins.zoom(notch).unwrap());
    assert!((a - b).abs() < 1e-4, "{a} against {b}");
    assert_eq!(
        pins.rect(fine).unwrap().size(),
        pins.rect(notch).unwrap().size()
    );
    // The corner under the pointer stayed.
    let r = pins.rect(fine).unwrap();
    assert_eq!((r.left, r.top), (100, 100));
    pins.take_events();
    assert!(!pins.take_failed());
}

/// Shift+wheel and the thumb wheel change the opacity by every unit; a middle click brings
/// the size and the opacity back to 100 %.
#[test]
fn a_pin_fades_on_shift_wheel_and_thumb_wheel_and_resets_on_middle_click() {
    use windows::Win32::UI::WindowsAndMessaging::WM_MBUTTONDOWN;
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let at = Point { x: 300, y: 200 };
    let id = pins.pin_bitmap(&renderer, &pattern(40, 30), at).unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    wheel_units(hwnd, WM_MOUSEWHEEL, -240, SHIFT, at);
    assert_eq!(pins.opacity(id), Some(80));
    // The thumb wheel: left is fainter, 12 units a percent.
    wheel_units(hwnd, WM_MOUSEHWHEEL, -36, 0, at);
    assert_eq!(pins.opacity(id), Some(77));
    assert_eq!(pins.zoom(id), Some(1.0));
    wheel(hwnd, 3, true, at);
    assert!(pins.zoom(id).unwrap() > 1.3);
    pins.take_events();
    // SAFETY: a message to our own window, on its thread.
    unsafe { SendMessageW(hwnd, WM_MBUTTONDOWN, Some(WPARAM(0x10)), Some(lparam(at))) };
    assert_eq!(pins.zoom(id), Some(1.0));
    assert_eq!(pins.opacity(id), Some(100));
    assert_eq!(pins.rect(id).unwrap().size(), Size { w: 40, h: 30 });
    // The zoom's news comes last, so the label says "100%", not the opacity.
    let events = pins.take_events();
    assert!(matches!(events.last(), Some(PinEvent::Zoomed { zoom, .. }) if *zoom == 1.0));
    assert!(events.contains(&PinEvent::Opacity { id, percent: 100 }));
}

/// At a limit (800 %, 100 % opacity) the wheel changes nothing but still tells, so the
/// label shows where the pin stands; the window stays as it is.
#[test]
fn the_wheel_at_a_limit_still_shows_the_label() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let at = Point { x: 300, y: 200 };
    let id = pins.pin_bitmap(&renderer, &pattern(40, 30), at).unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    pins.set_zoom(id, 8.0);
    let before = pins.rect(id).unwrap();
    pins.take_events();
    wheel(hwnd, 1, true, Point { x: 400, y: 300 });
    assert_eq!(pins.zoom(id), Some(8.0));
    assert_eq!(pins.rect(id), Some(before));
    let events = pins.take_events();
    assert!(
        matches!(events.as_slice(), [PinEvent::Zoomed { zoom, rect, .. }] if *zoom == 8.0 && *rect == before),
        "{events:?}"
    );
    wheel_units(hwnd, WM_MOUSEWHEEL, 120, SHIFT, at);
    assert_eq!(pins.opacity(id), Some(100));
    assert_eq!(
        pins.take_events(),
        vec![PinEvent::Opacity { id, percent: 100 }]
    );
}

/// The arrow keys nudge a focused pin a pixel, ten with Shift (read from the keyboard's
/// state, so only the plain step is sent here); the chrome moves with it.
#[test]
fn the_arrow_keys_nudge_a_pin_with_its_chrome() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT};
    use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    pins.prepare_spare(&renderer);
    let id = pins
        .pin_bitmap(&renderer, &pattern(40, 30), Point { x: 300, y: 200 })
        .unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    let margin = {
        let (p, c) = (pins.rect(id).unwrap(), pins.chrome_rect(id).unwrap());
        p.left - c.left
    };
    pins.take_events();
    for vk in [VK_LEFT, VK_LEFT, VK_DOWN] {
        // SAFETY: a message to our own window, on its thread.
        unsafe { SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(usize::from(vk.0))), None) };
    }
    let r = pins.rect(id).unwrap();
    assert_eq!(r, rect(298, 201, 40, 30));
    assert_eq!(pins.chrome_rect(id).unwrap().left, r.left - margin);
    assert_eq!(pins.chrome_rect(id).unwrap().top, r.top - margin);
    let moved = pins
        .take_events()
        .into_iter()
        .filter(|e| matches!(e, PinEvent::Moved { .. }))
        .count();
    assert_eq!(moved, 3);
}

/// The last pin closed comes back where it was, at its zoom and opacity, once; only the
/// latest is kept, and one closed before its PNG came is not.
#[test]
fn a_closed_pin_comes_back_as_it_was() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let picture = pattern(40, 30);
    let id = pins
        .pin_bitmap(&renderer, &picture, Point { x: 50, y: 60 })
        .unwrap();
    pins.set_png(id, Arc::new(snip_output::encode_png(&picture)));
    pins.set_zoom(id, 2.0);
    pins.set_opacity(id, 60);
    let before = pins.rect(id).unwrap();
    assert!(!pins.can_restore());
    pins.close(id);
    pins.take_events();
    assert!(pins.can_restore());

    let closed = pins.take_closed().unwrap();
    assert!(!pins.can_restore(), "once");
    let bitmap = snip_output::encode::decode_png(&closed.png).unwrap();
    let back = pins.restore(&renderer, &bitmap, closed).unwrap();
    assert_ne!(back, id);
    assert_eq!(pins.rect(back), Some(before));
    assert_eq!(pins.zoom(back), Some(2.0));
    assert_eq!(pins.opacity(back), Some(60));
    assert!(pins.png(back).is_some());

    // A pin closed before its PNG came cannot come back, and it is the latest now.
    let early = pins
        .pin_bitmap(&renderer, &picture, Point { x: 0, y: 0 })
        .unwrap();
    pins.close(back);
    pins.take_events();
    assert!(pins.can_restore());
    pins.close(early);
    pins.take_events();
    assert!(!pins.can_restore());
}

/// A pin closed zoomed in past where its whole picture fills its monitor (zoomed on a larger
/// one) comes back at that fill, around the middle of what showed of it.
#[test]
fn a_closed_pin_comes_back_no_larger_than_its_monitor() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    // 4000 x 2: wider than a monitor's half at least, too thin to zoom out.
    let picture = pattern(4000, 2);
    let size = picture.size;
    let png = Arc::new(snip_output::encode_png(&picture));
    // Closed at 200 %, from the desktop's origin.
    let view = rect(0, 0, 8000, 4);
    let closed = snip_core::ClosedPin {
        transfer_name: None,
        capture: None,
        png,
        opened_picture: false,
        rect: view,
        zoom: 2.0,
        opacity: 100,
        thumb: None,
    };
    // Its monitor: the one most of it is on.
    let layout = snip_win::monitors().unwrap();
    let screen = layout
        .monitors()
        .iter()
        .filter_map(|m| m.bounds.intersect(&view).map(|part| (part, m.bounds)))
        .max_by_key(|(part, _)| u64::from(part.width()) * u64::from(part.height()))
        .map(|(_, bounds)| bounds)
        .unwrap();
    let fill = snip_geometry::pin_max_zoom(size, screen.size());
    assert!(fill < 2.0, "{fill}");
    let back = pins.restore(&renderer, &picture, closed).unwrap();
    assert_eq!(pins.zoom(back), Some(fill));
    let shown = view.intersect(&screen).unwrap();
    let middle = Point {
        x: (shown.left + shown.right) / 2,
        y: (shown.top + shown.bottom) / 2,
    };
    assert_eq!(
        pins.rect(back),
        Some(snip_geometry::pin_zoom_around(view, size, fill, middle))
    );
}

/// Click-through: the pin's window lets the mouse through (layered and transparent) and
/// takes it again; the count the tray menu shows follows.
#[test]
fn pin_click_through_toggles_the_window_style_and_back() {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    pins.prepare_spare(&renderer);
    let id = pins
        .pin_bitmap(&renderer, &pattern(40, 30), Point { x: 0, y: 0 })
        .unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    // SAFETY: a plain query of our own window.
    let style = || unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    let through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
    assert_eq!(style() & through, WS_EX_LAYERED.0);
    pins.take_events();

    pins.set_click_through(id, true);
    assert_eq!(style() & through, through);
    assert!(pins.is_click_through(id));
    assert_eq!(pins.click_through_count(), 1);
    assert_eq!(
        pins.take_events(),
        vec![PinEvent::ClickThrough { id, on: true }]
    );

    pins.end_click_through();
    assert_eq!(style() & through, WS_EX_LAYERED.0);
    assert_eq!(pins.click_through_count(), 0);
    assert_eq!(
        pins.take_events(),
        vec![PinEvent::ClickThrough { id, on: false }]
    );
    assert!(!pins.take_failed());
}

/// A click-through pin still takes the mouse over its badge, in a window of its own: resting
/// there asks for the badge's tooltip, and a click there takes the mouse back.
#[test]
fn a_click_on_a_click_through_pins_badge_turns_it_back() {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, HTCLIENT, WM_NCHITTEST, WM_TIMER,
        WS_EX_TRANSPARENT,
    };
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    pins.prepare_spare(&renderer);
    let id = pins
        .pin_bitmap(&renderer, &pattern(200, 100), Point { x: 300, y: 200 })
        .unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    pins.set_click_through(id, true);
    pins.take_events();
    let badge = HWND(pins.badge_hwnd(id).unwrap() as *mut core::ffi::c_void);
    let mut r = RECT::default();
    // SAFETY: plain queries and messages to our own hidden windows, on their thread.
    unsafe {
        GetWindowRect(badge, &mut r).unwrap();
        // Over the pin's top-left corner, where the badge is.
        assert!(
            r.left < 300 && r.top < 200 && r.right > 300 && r.bottom > 200,
            "{r:?}"
        );
        let ex = GetWindowLongPtrW(badge, GWL_EXSTYLE) as u32;
        assert_eq!(ex & WS_EX_TRANSPARENT.0, 0, "it takes the mouse");
        let hit = SendMessageW(
            badge,
            WM_NCHITTEST,
            None,
            Some(lparam(Point { x: 300, y: 200 })),
        );
        assert_eq!(hit.0, HTCLIENT as isize);

        let mid = Point {
            x: (r.right - r.left) / 2,
            y: (r.bottom - r.top) / 2,
        };
        SendMessageW(badge, WM_MOUSEMOVE, None, Some(lparam(mid)));
        // The rest's timer, sent.
        SendMessageW(hwnd, WM_TIMER, Some(WPARAM(4)), Some(LPARAM(0)));
    }
    assert!(
        pins.take_events()
            .iter()
            .any(|e| matches!(e, PinEvent::ThroughTip { id: i, .. } if *i == id))
    );
    // SAFETY: messages to our own hidden window, on its thread.
    unsafe {
        SendMessageW(
            badge,
            WM_LBUTTONDOWN,
            Some(WPARAM(1)),
            Some(lparam(Point { x: 3, y: 3 })),
        );
        SendMessageW(
            badge,
            WM_LBUTTONUP,
            Some(WPARAM(0)),
            Some(lparam(Point { x: 3, y: 3 })),
        );
    }
    assert!(!pins.is_click_through(id));
    assert_eq!(
        pins.take_events(),
        vec![PinEvent::ClickThrough { id, on: false }]
    );
    assert!(!pins.take_failed());
}

/// A zoom while the pin is dragged comes at once, the window the pin's own, and the drag
/// keeps holding the same point of the picture: no jump at the next move, no snap back.
#[test]
fn a_zoom_during_a_drag_neither_jumps_nor_snaps_back() {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(true),
    });
    pins.prepare_spare(&renderer);
    let id = pins
        .pin_bitmap(&renderer, &pattern(200, 100), Point { x: 300, y: 200 })
        .unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    let window = || {
        let mut r = RECT::default();
        // SAFETY: a plain query of our own window.
        unsafe { GetWindowRect(hwnd, &mut r) }.unwrap();
        rect(r.left, r.top, r.right - r.left, r.bottom - r.top)
    };
    let grab = Point { x: 50, y: 50 };
    // SAFETY: messages to our own hidden window, on its thread.
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lparam(grab)));
        let moved = Point { x: 60, y: 50 };
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(lparam(moved)));
    }
    assert_eq!(window(), rect(310, 200, 200, 100));
    // The pointer is at (360, 250) on the desktop; a notch out there.
    let pointer = Point { x: 360, y: 250 };
    wheel(hwnd, -1, true, pointer);
    let zoomed = pins.rect(id).unwrap();
    assert!(zoomed.width() < 200);
    assert_eq!(window(), zoomed, "the window is the pin's own");
    // SAFETY: messages to our own hidden window, on its thread.
    unsafe {
        let still = Point {
            x: pointer.x - zoomed.left,
            y: pointer.y - zoomed.top,
        };
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(lparam(still)));
        assert_eq!(
            window(),
            zoomed,
            "the pointer did not move: neither did the pin"
        );
        SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(lparam(still)));
    }
    assert!(!pins.take_failed());
}

/// "Hide pins" hides every pin, which then takes no mouse (no hover, no zone), keeping its
/// place; "Show pins" brings them back as they were; a new pin shows the hidden ones again;
/// "Close all" still closes hidden ones.
#[test]
fn pins_hide_and_show_again_as_they_were() {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, HTTRANSPARENT, WM_NCHITTEST, WS_EX_TRANSPARENT,
    };
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let a = pins
        .pin_bitmap(&renderer, &pattern(40, 30), Point { x: 0, y: 0 })
        .unwrap();
    let b = pins
        .pin_bitmap(&renderer, &pattern(40, 30), Point { x: 100, y: 0 })
        .unwrap();
    pins.set_click_through(b, true);
    let hwnd = HWND(pins.hwnd(a).unwrap() as *mut core::ffi::c_void);
    // SAFETY: plain queries and messages of our own window, on its thread.
    let style = || unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    // SAFETY: as above.
    let hit =
        || unsafe { SendMessageW(hwnd, WM_NCHITTEST, None, Some(lparam(Point { x: 5, y: 5 }))) }.0;
    let place = pins.rect(a);
    pins.take_events();

    pins.hide_all();
    assert_eq!(pins.hidden_count(), 2);
    assert!(pins.is_hidden(a) && pins.is_hidden(b));
    assert_eq!(style() & WS_EX_TRANSPARENT.0, WS_EX_TRANSPARENT.0);
    assert_eq!(hit(), HTTRANSPARENT as isize);
    assert_eq!(pins.count(), 2);

    pins.show_all();
    assert_eq!(pins.hidden_count(), 0);
    assert_eq!(style() & WS_EX_TRANSPARENT.0, 0, "takes the mouse again");
    assert_ne!(hit(), HTTRANSPARENT as isize);
    assert!(pins.is_click_through(b), "keeps its click-through");
    assert_eq!(pins.rect(a), place);

    // A new pin while they are hidden shows them all.
    pins.hide_all();
    let c = pins
        .pin_bitmap(&renderer, &pattern(40, 30), Point { x: 200, y: 0 })
        .unwrap();
    assert_eq!(pins.hidden_count(), 0);
    assert!(!pins.is_hidden(c));
    // So does a pin from the clipboard.
    pins.hide_all();
    let d = pins
        .pin_bitmap_zoomed(&renderer, &pattern(40, 30), Point { x: 300, y: 0 }, 1.0)
        .unwrap();
    assert_eq!(pins.hidden_count(), 0);
    assert!(!pins.is_hidden(d));

    // Close all closes hidden ones too.
    pins.hide_all();
    pins.close_all();
    let closed = pins
        .take_events()
        .into_iter()
        .filter(|e| matches!(e, PinEvent::Closed(_)))
        .count();
    assert_eq!((closed, pins.count()), (4, 0));
    assert!(!pins.take_failed());
}

/// A clipboard pin never starts below its picture's own least zoom: a picture too thin to
/// zoom out shows at 100 %, as the wheel would take it there at once.
#[test]
fn a_clipboard_pin_starts_no_smaller_than_its_least_zoom() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let thin = pins
        .pin_bitmap_zoomed(&renderer, &pattern(4000, 40), Point { x: 0, y: 0 }, 0.5)
        .unwrap();
    assert_eq!(pins.zoom(thin), Some(1.0));
    let wide = pins
        .pin_bitmap_zoomed(&renderer, &pattern(4000, 1000), Point { x: 0, y: 0 }, 0.5)
        .unwrap();
    assert_eq!(pins.zoom(wide), Some(0.5));
    pins.drop_all();
}

/// Ctrl+drag past the threshold asks for the picture to be dragged out, the pin staying
/// where it is; a plain drag still moves it.
#[test]
fn ctrl_drag_drags_the_picture_out_and_a_plain_drag_moves_the_pin() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    let id = pins
        .pin_bitmap(&renderer, &pattern(80, 60), Point { x: 200, y: 180 })
        .unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    let place = pins.rect(id).unwrap();
    let grab = Point { x: 20, y: 15 };
    let far = Point { x: 60, y: 40 };
    pins.take_events();
    // `MK_LBUTTON`, with `MK_CONTROL`.
    let (left, ctrl) = (0x0001, CTRL);
    // SAFETY: messages to our own hidden window, on its thread.
    unsafe {
        SendMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            Some(WPARAM(left | ctrl)),
            Some(lparam(grab)),
        );
        SendMessageW(
            hwnd,
            WM_MOUSEMOVE,
            Some(WPARAM(left | ctrl)),
            Some(lparam(far)),
        );
        SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(ctrl)), Some(lparam(far)));
    }
    assert_eq!(pins.rect(id).unwrap(), place, "the pin stays");
    let events = pins.take_events();
    assert!(
        events.contains(&PinEvent::DragOut { id, at: grab }),
        "{events:?}"
    );

    // SAFETY: as above.
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(left)), Some(lparam(grab)));
        SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(left)), Some(lparam(far)));
        SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(lparam(far)));
    }
    assert_eq!(pins.rect(id).unwrap(), place.translate(40, 25), "moved");
    assert!(
        !pins
            .take_events()
            .iter()
            .any(|e| matches!(e, PinEvent::DragOut { .. }))
    );
}

/// A capture's overlay window, as the overlay makes it: a topmost tool popup, hidden.
fn overlay_window() -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    // SAFETY: a hidden window of a system class, on this thread.
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            windows::core::w!("STATIC"),
            windows::core::w!(""),
            WS_POPUP,
            0,
            0,
            100,
            100,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap()
}

/// The overlay's frozen picture leaves a pin's chrome out: lent to the overlay's window, the
/// chrome rides above it however the overlay is raised (so it can fade out there instead
/// of vanishing), and once the overlay has gone it is the pin's again, directly above it.
#[test]
fn a_pins_chrome_stays_above_the_overlay_until_it_goes() {
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GW_HWNDPREV, GW_OWNER, GetWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SetWindowPos,
    };
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    // Animated: the fades are the compositor's.
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(true),
    });
    let id = pins
        .pin_bitmap(&renderer, &pattern(40, 30), Point { x: 10, y: 10 })
        .unwrap();
    let pin = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    let chrome = HWND(pins.chrome_hwnd(id).unwrap() as *mut core::ffi::c_void);
    let overlay = overlay_window();
    // SAFETY: plain queries of our windows.
    let owner = |h: HWND| unsafe { GetWindow(h, GW_OWNER) }.ok();
    // SAFETY: as above.
    let above = |h: HWND| unsafe { GetWindow(h, GW_HWNDPREV) }.ok();
    assert_eq!(owner(chrome), Some(pin));

    pins.cover(&[(overlay.0 as isize, rect(0, 0, 100, 100))]);
    assert!(pins.is_covered());
    assert_eq!(owner(chrome), Some(overlay));
    // The overlay shows on top of every topmost window, as its show places it.
    // SAFETY: our window; plain values.
    unsafe {
        SetWindowPos(
            overlay,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }
    .unwrap();
    assert_eq!(
        above(overlay),
        Some(chrome),
        "the chrome rides above the overlay"
    );
    pins.fade_covered();
    pins.reveal();
    assert!(
        pins.is_covered(),
        "held until the overlay's windows are gone"
    );

    pins.uncover();
    assert!(!pins.is_covered());
    assert_eq!(owner(chrome), Some(pin));
    assert_eq!(above(pin), Some(chrome), "directly above its pin again");

    // At the capture key's prefix the overlay's hidden windows go to the top
    // (`Overlay::raise_ahead`), then the chromes are lent ahead: each stays where it is,
    // directly above its pin, not above every topmost window while the prefix is held.
    let raise = |h: HWND| {
        // SAFETY: our window; plain values. A hidden window stays hidden.
        unsafe {
            SetWindowPos(
                h,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        }
        .unwrap();
    };
    raise(overlay);
    let owners = [(overlay.0 as isize, rect(0, 0, 100, 100))];
    pins.lend_ahead(&owners);
    assert!(pins.lent_ahead());
    assert_eq!(owner(chrome), Some(overlay));
    assert_eq!(above(pin), Some(chrome), "left where it was");
    assert_ne!(above(overlay), Some(chrome));
    // The capture follows: its open finds the chrome lent, and the show, raising the
    // overlay already at the top, takes the chrome above it.
    pins.cover(&owners);
    assert!(pins.is_covered() && !pins.lent_ahead());
    assert_eq!(owner(chrome), Some(overlay));
    raise(overlay);
    assert_eq!(
        above(overlay),
        Some(chrome),
        "above the overlay as it shows"
    );
    pins.uncover();
    // No capture follows (Win+Shift starts other shortcuts too): undone.
    pins.lend_ahead(&owners);
    pins.uncover();
    assert!(!pins.is_covered());
    assert_eq!(owner(chrome), Some(pin));
    assert_eq!(above(pin), Some(chrome));
    // The overlay's windows could not be made for the capture (nothing to lend to): the
    // chromes lent ahead are their pins' again.
    pins.lend_ahead(&owners);
    pins.cover(&[]);
    assert!(!pins.is_covered());
    assert_eq!(owner(chrome), Some(pin));
    // SAFETY: our window, on this thread.
    unsafe { DestroyWindow(overlay) }.unwrap();
    assert!(!pins.take_failed());
}

/// A new pin's chrome is directly above it in the Z order from the start, under the closing
/// overlay of the capture it was made from too. The pin's own show moves the pin alone, above
/// the chrome made before it: left there, the picture covered the close button, the hint and
/// the badge's inner part until the pin was next activated.
#[test]
fn a_new_pins_chrome_is_directly_above_it() {
    use snip_geometry::Region;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GW_HWNDPREV, GetWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SetWindowPos,
    };
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = manager();
    // SAFETY: a plain query of our windows.
    let above = |h: HWND| unsafe { GetWindow(h, GW_HWNDPREV) }.ok();
    let windows = |pins: &PinManager, id| {
        (
            HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void),
            HWND(pins.chrome_hwnd(id).unwrap() as *mut core::ffi::c_void),
        )
    };

    // From a capture: the spare window, made before the overlay showed, goes under it.
    pins.prepare_spare(&renderer);
    let overlay = overlay_window();
    // SAFETY: our window; plain values. A hidden window stays hidden.
    unsafe {
        SetWindowPos(
            overlay,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }
    .unwrap();
    let image = renderer.image(&pattern(40, 30)).unwrap();
    let id = pins
        .pin(
            &renderer,
            &[(&image, Point { x: 10, y: 10 })],
            None,
            &Region::Rect(rect(10, 10, 40, 30)),
            &[overlay.0 as isize],
        )
        .unwrap();
    let (pin, chrome) = windows(&pins, id);
    assert_eq!(above(pin), Some(chrome), "under the overlay");
    assert_eq!(above(chrome), Some(overlay), "both under the overlay");

    // On top of every topmost window (the editor's and the clipboard's pins): from a
    // window made for it, then from the spare.
    for spare in [false, true] {
        if spare {
            pins.prepare_spare(&renderer);
        }
        let at = Point { x: 100, y: 100 };
        let id = pins.pin_bitmap(&renderer, &pattern(40, 30), at).unwrap();
        let (pin, chrome) = windows(&pins, id);
        assert_eq!(above(pin), Some(chrome), "on top, spare: {spare}");
    }
    // SAFETY: our window, on this thread.
    unsafe { DestroyWindow(overlay) }.unwrap();
}
