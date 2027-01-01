use super::*;

#[test]
fn a_failed_pin_is_reported_once() {
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    pins.notes.borrow_mut().push_back(Note::Failed);
    assert!(pins.take_events().is_empty());
    assert!(pins.take_failed());
    assert!(!pins.take_failed());
}

/// The overlay lets go of a pin's chrome before its window is destroyed, and of nothing
/// else it owns: it knows a chrome window by its class.
#[test]
fn a_chrome_window_is_known_by_its_class() {
    let chrome = window::create_chrome_window().unwrap();
    assert!(is_chrome_window(chrome));
    // SAFETY: a plain query of the desktop window.
    let desktop = unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() };
    assert!(!is_chrome_window(desktop));
    // SAFETY: our window, on this thread.
    unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(chrome) }.unwrap();
}

/// The pointer was over a pin, pressing it, as a capture's overlay covered it, so the pin
/// never heard it leave: when the overlay gives the chrome back, the hover ends as a
/// leave does with another window under the pointer, and the press with it, so the pin
/// is neither left lifted nor dragged by the next move. With the pin under the pointer it
/// stays hovered and is checked until settled; either way the check stops, so the pin
/// wakes no more.
#[test]
fn the_give_back_ends_a_hover_and_press_the_overlay_cut_short() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, KillTimer, SendMessageW, WM_LBUTTONDOWN, WM_MOUSEMOVE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    let mut picture = Bitmap::new(Size { w: 40, h: 30 });
    picture.bgra.fill(0xff);
    let id = pins
        .pin_bitmap(&renderer, &picture, Point { x: 300, y: 200 })
        .unwrap();
    let pin = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
    let send = |msg: u32, x: i32, y: i32| {
        let lp = LPARAM(((y as u16 as isize) << 16) | x as u16 as isize);
        // SAFETY: our window, on this thread: a direct call.
        unsafe { SendMessageW(pin, msg, Some(WPARAM(0)), Some(lp)) };
    };
    // SAFETY: a hidden window of a system class, on this thread.
    let overlay = unsafe {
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
    .unwrap();
    let owners = [(overlay.0 as isize, pins.rect(id).unwrap())];
    let leaves = |pins: &mut PinManager| {
        pins.take_events()
            .iter()
            .filter(|e| **e == PinEvent::HoverLeave(id))
            .count()
    };

    send(WM_MOUSEMOVE, 5, 5);
    send(WM_LBUTTONDOWN, 5, 5);
    pins.cover(&owners);
    pins.uncover_at(Some(Point { x: 900, y: 900 }));
    assert_eq!(leaves(&mut pins), 1, "the hover ends at the give-back");
    let at = pins.rect(id);
    send(WM_MOUSEMOVE, 200, 150);
    assert_eq!(pins.rect(id), at, "the press ended: the move drags nothing");

    // The check after a give-back that found the pin under the pointer.
    let s = Rc::clone(&pins.find(id).unwrap().window.state);
    let settles = |under: window::Under| {
        window::start_settle(pin, &s);
        let looks = (0..8)
            .position(|_| window::settle_hover(pin, &s, under))
            .map(|i| i + 1);
        // SAFETY: our window's timer, on this thread: none left to kill.
        let left = unsafe { KillTimer(Some(pin), window::TIMER_SETTLE) }.is_ok();
        (looks, s.settle_ticks.get(), left)
    };
    let (looks, ticks, left) = settles(window::Under::Pin);
    assert!(
        looks.is_some_and(|n| n <= 2),
        "settled over the pin: {looks:?}"
    );
    assert_eq!((ticks, left), (0, false), "the check stopped");
    assert_eq!(
        leaves(&mut pins),
        0,
        "still under the pointer: still hovered"
    );
    // The pointer turns out to be elsewhere (an overlay's window still over the pin).
    assert_eq!(settles(window::Under::Other), (Some(1), 0, false));
    assert_eq!(leaves(&mut pins), 1, "the hover ends as a leave does");
    // SAFETY: our window, on this thread.
    unsafe { DestroyWindow(overlay) }.unwrap();
}

/// A capture's pin lands over the closing overlay: given no window to go under, it shows
/// above a topmost window already up, its chrome directly above it. So does one made
/// from a window whose chrome that overlay still holds (a pin closed under it): left
/// where the overlay keeps it, that chrome lay under the picture on top, the badge's
/// inner part out of sight until the give-back.
#[test]
fn a_captures_pin_lands_over_the_closing_overlay() {
    use snip_geometry::Region;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GW_HWNDNEXT, GW_HWNDPREV, GW_OWNER, GetWindow,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    snip_win::set_dpi_awareness().unwrap();
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    let mut picture = Bitmap::new(Size { w: 40, h: 30 });
    picture.bgra.fill(0xff);
    let image = renderer.image(&picture).unwrap();
    let at = Point { x: 300, y: 200 };
    let region = Region::Rect(Rect {
        left: at.x,
        top: at.y,
        right: at.x + 40,
        bottom: at.y + 30,
    });
    // SAFETY: a plain window of a system class, on this thread; never shown.
    let overlay = unsafe {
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
    .unwrap();
    // SAFETY: plain queries of our windows.
    let above = |h: HWND| unsafe { GetWindow(h, GW_HWNDPREV) }.ok();
    // SAFETY: a plain query of our window.
    let owner = |h: HWND| unsafe { GetWindow(h, GW_OWNER) }.ok();
    let over_overlay = |h: HWND| {
        let mut next = h;
        for _ in 0..4096 {
            // SAFETY: a plain query; the end of the Z order ends the walk.
            match unsafe { GetWindow(next, GW_HWNDNEXT) } {
                Ok(n) if n == overlay => return true,
                Ok(n) if !n.is_invalid() => next = n,
                _ => break,
            }
        }
        false
    };
    let land = |pins: &mut PinManager| {
        let id = pins
            .pin(&renderer, &[(&image, at)], None, &region, &[])
            .unwrap();
        let handle = |h: isize| HWND(h as *mut core::ffi::c_void);
        (
            id,
            handle(pins.hwnd(id).unwrap()),
            handle(pins.chrome_hwnd(id).unwrap()),
        )
    };

    let (first, pin, chrome) = land(&mut pins);
    assert!(over_overlay(pin), "over the overlay");
    assert_eq!(above(pin), Some(chrome), "its chrome directly above it");

    // Closed while the overlay holds its chrome: its window is the next pin's.
    pins.cover(&[(overlay.0 as isize, pins.rect(first).unwrap())]);
    pins.close(first);
    pins.take_events();
    let (_, again, lent) = land(&mut pins);
    assert_eq!((again, lent), (pin, chrome), "the window is used again");
    assert_eq!(owner(lent), Some(overlay), "its chrome still the overlay's");
    assert!(over_overlay(again), "over the overlay");
    assert_eq!(above(again), Some(lent), "the lent chrome over its pin too");
    pins.uncover_at(None);
    assert_eq!(owner(lent), Some(again), "given back");
    assert_eq!(above(again), Some(lent), "and left where it is");
    // SAFETY: our window, on this thread.
    unsafe { DestroyWindow(overlay) }.unwrap();
}

/// The hover's check after a give-back: a hover with the pointer elsewhere (or unknown)
/// ends; over the pin, a leave is asked for once and then it is settled; nothing while
/// not hovered or covered again.
#[test]
fn the_hover_check_trusts_the_window_under_the_pointer() {
    use window::{Settle, Under, hover_verdict};
    for under in [Under::Pin, Under::Other, Under::Unknown] {
        for tracked in [false, true] {
            assert_eq!(hover_verdict(false, false, tracked, under), Settle::Done);
            assert_eq!(hover_verdict(true, true, tracked, under), Settle::Done);
        }
    }
    assert_eq!(hover_verdict(true, false, false, Under::Pin), Settle::Arm);
    assert_eq!(hover_verdict(true, false, true, Under::Pin), Settle::Done);
    for tracked in [false, true] {
        assert_eq!(
            hover_verdict(true, false, tracked, Under::Other),
            Settle::Leave
        );
        assert_eq!(
            hover_verdict(true, false, tracked, Under::Unknown),
            Settle::Leave
        );
    }
}
