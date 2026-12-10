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
    wheel(hwnd, 1, false, at);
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

/// The wheel zooms by every unit it moves (a smooth wheel, a touchpad), no notch needed;
/// Ctrl+wheel (a touchpad pinch) zooms the same; a notch glides (animations on) to the same
/// place, with nothing failing.
#[test]
fn a_pin_zooms_by_every_wheel_unit_with_or_without_ctrl() {
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(true),
    });
    pins.prepare_spare(&renderer);
    let at = Point { x: 100, y: 100 };
    let id = pins.pin_bitmap(&renderer, &pattern(200, 100), at).unwrap();
    let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    // A notch out of 100 %, gliding.
    wheel(hwnd, 1, false, at);
    assert_eq!(pins.zoom(id), Some(1.1));
    assert_eq!(pins.rect(id), Some(rect(100, 100, 220, 110)));
    // A quarter notch: a quarter step at once, with Ctrl as without.
    for keys in [0, CTRL] {
        let before = pins.zoom(id).unwrap();
        wheel_units(hwnd, WM_MOUSEWHEEL, 30, keys, at);
        let after = pins.zoom(id).unwrap();
        assert!(
            (after / before - 1.1f32.powf(0.25)).abs() < 1e-4,
            "{before} to {after}"
        );
    }
    // The corner under the pointer stays; the chrome follows; nothing failed.
    let r = pins.rect(id).unwrap();
    assert_eq!((r.left, r.top), (100, 100));
    assert_eq!(r.width(), (200.0 * pins.zoom(id).unwrap()).round() as u32);
    let chrome = pins.chrome_rect(id).unwrap();
    assert_eq!(r.left - chrome.left, chrome.right - r.right);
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
    wheel(hwnd, 3, false, at);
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

/// A zoom out glides without cutting the picture: the window (and its chrome) stays as large
/// as it was until the glide's end, then takes the pin's size in one batch; a zoom in grows
/// the window at once.
#[test]
fn a_pin_zooming_out_keeps_its_window_until_the_glide_ends() {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, WM_TIMER};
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
    let centre = Point { x: 400, y: 250 };
    // In: the window grows at once.
    wheel(hwnd, 1, false, centre);
    assert_eq!(window(), pins.rect(id).unwrap());
    let big = window();
    // Out: the pin is smaller, its window held at the larger size, its chrome round it.
    wheel(hwnd, -1, false, centre);
    let pin = pins.rect(id).unwrap();
    assert_eq!(pin.size(), Size { w: 200, h: 100 });
    assert_eq!(window(), big);
    let chrome = pins.chrome_rect(id).unwrap();
    assert_eq!(big.left - chrome.left, chrome.right - big.right);
    // The glide's end (its timer, sent): the window takes the pin's rect, the chrome too.
    // SAFETY: a message to our own window, on its thread.
    unsafe { SendMessageW(hwnd, WM_TIMER, Some(WPARAM(3)), Some(LPARAM(0))) };
    assert_eq!(window(), pin);
    let chrome = pins.chrome_rect(id).unwrap();
    assert_eq!(pin.left - chrome.left, chrome.right - pin.right);
    assert_eq!(pin.top - chrome.top, chrome.bottom - pin.bottom);
    pins.take_events();
    assert!(!pins.take_failed());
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
    pins.set_png(id, snip_output::encode_png(&picture));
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

/// The timer that settles a window held larger for a zoom's glide goes whenever the hold
/// does, here a zoom back in before the glide's end: it never keeps firing with nothing
/// to settle.
#[test]
fn a_glide_hold_cut_short_leaves_no_timer() {
    use windows::Win32::UI::WindowsAndMessaging::KillTimer;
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
    let centre = Point { x: 400, y: 250 };
    // Out (held, its timer set), then in past the start: the window grows, nothing held.
    wheel(hwnd, -1, false, centre);
    wheel(hwnd, 1, false, centre);
    wheel(hwnd, 1, false, centre);
    // SAFETY: our own window's timer, on its thread.
    let settle_timer = unsafe { KillTimer(Some(hwnd), 3) };
    assert!(settle_timer.is_err(), "the settle timer was left running");
    pins.take_events();
    assert!(!pins.take_failed());
}

/// A zoom while the pin is dragged comes at once, the window the pin's own, and the drag
/// keeps holding the same point of the picture: no jump at the next move, no snap back.
#[test]
fn a_zoom_during_a_drag_neither_jumps_nor_snaps_back() {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, WM_TIMER};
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
    wheel(hwnd, -1, false, pointer);
    let zoomed = pins.rect(id).unwrap();
    assert!(zoomed.width() < 200);
    assert_eq!(window(), zoomed, "no window held larger while dragged");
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
        SendMessageW(hwnd, WM_TIMER, Some(WPARAM(3)), Some(LPARAM(0)));
        assert_eq!(window(), zoomed, "no settle back");
        SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(lparam(still)));
    }
    assert!(!pins.take_failed());
}
