//! The overlay windows. The pictures shown are synthetic (`Frozen::from_pictures`): no test
//! here captures the screen.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use snip_capture::Frozen;
use snip_core::{Overlay, OverlayResult};
use snip_geometry::{Bitmap, Layout, Mode, Monitor, MonitorId, Rect, Size};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetWindowRect, IsWindowVisible, MSG, PM_REMOVE,
    PeekMessageW, TranslateMessage,
};

fn layout(bounds: Rect) -> Layout {
    Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds,
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap()
}

/// One grey picture per monitor of `layout`.
fn pictures(layout: &Layout) -> Vec<Bitmap> {
    layout
        .monitors()
        .iter()
        .map(|m| {
            let mut b = Bitmap::new(m.bounds.size());
            b.bgra.fill(0x80);
            b
        })
        .collect()
}

fn frozen(overlay: &mut Overlay, layout: &Layout) -> Frozen {
    let device = overlay.device().unwrap();
    Frozen::from_pictures(&device, layout, &pictures(layout)).unwrap()
}

/// Runs this thread's messages for up to `limit`, until `done` is true.
fn pump_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: `msg` came from PeekMessageW.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    done()
}

fn window_rect(hwnd: isize) -> Rect {
    let mut r = RECT::default();
    // SAFETY: `r` is a live local; the window belongs to this thread.
    unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r) }.unwrap();
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn press(vk: u16) {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    // SAFETY: `inputs` is a live array of complete keyboard inputs.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

#[test]
fn show_on_non_interactive_desktop_is_refused() {
    // On the lock screen nothing happens and nothing crashes.
    snip_win::set_dpi_awareness().unwrap();
    let l = layout(Rect {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    });
    let mut overlay = Overlay::prepare(&l).unwrap();
    overlay.set_desktop_check(|| false);
    let f = frozen(&mut overlay, &l);
    overlay.show(f, Vec::new(), Mode::Rectangle, true).unwrap();
    assert!(!overlay.is_open());
    assert!(overlay.take_result().is_none());
}

#[test]
fn rebuild_after_layout_change() {
    // The hidden windows follow a new layout. Nothing is shown.
    snip_win::set_dpi_awareness().unwrap();
    let a = Rect {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    };
    let b = Rect {
        left: 100,
        top: 50,
        right: 1124,
        bottom: 818,
    };
    let mut overlay = Overlay::prepare(&layout(a)).unwrap();
    let handles = overlay.window_handles();
    assert_eq!(handles.len(), 1);
    assert_eq!(window_rect(handles[0]), a);
    overlay.rebuild(&layout(b)).unwrap();
    let handles = overlay.window_handles();
    assert_eq!(handles.len(), 1);
    assert_eq!(window_rect(handles[0]), b);
    assert_eq!(overlay.window_size(0), Some(Size { w: 1024, h: 768 }));
}

/// At the capture key's prefix the hidden windows go to the top of the Z order, still
/// hidden, so the show moves nothing there; if no capture follows they go back under the
/// window that was above them. Nothing is shown.
#[test]
fn the_prefix_raises_the_hidden_windows_and_puts_them_back() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GW_HWNDPREV, GetWindow, HWND_TOPMOST, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    snip_win::set_dpi_awareness().unwrap();
    let mut overlay = Overlay::prepare(&layout(Rect {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    }))
    .unwrap();
    let window = HWND(overlay.window_handles()[0] as *mut _);
    // Another topmost window, hidden, above it.
    // SAFETY: a hidden window of a system class, on this thread.
    let other = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            windows::core::w!("STATIC"),
            windows::core::w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    // SAFETY: our window; plain values.
    unsafe { SetWindowPos(other, Some(HWND_TOPMOST), 0, 0, 0, 0, flags) }.unwrap();
    // SAFETY: a plain query of our window.
    let above = || unsafe { GetWindow(window, GW_HWNDPREV) }.ok();
    // Whether `other` is anywhere above the window.
    let under_other = || {
        let mut w = above();
        while let Some(h) = w {
            if h == other {
                return true;
            }
            // SAFETY: a plain query; none above gives an error.
            w = unsafe { GetWindow(h, GW_HWNDPREV) }.ok();
        }
        false
    };
    assert!(under_other());

    assert_eq!(overlay.raise_ahead(), 1);
    assert!(!under_other(), "over the other topmost window");
    // SAFETY: a plain query of our window.
    let shown = unsafe { IsWindowVisible(window) }.as_bool();
    assert!(!shown, "and still hidden");
    assert_eq!(overlay.undo_raise_ahead(), 1);
    assert!(under_other(), "back under the other topmost window");
    assert_eq!(overlay.undo_raise_ahead(), 0, "once");
    // SAFETY: our window, on this thread.
    unsafe { DestroyWindow(other) }.unwrap();
}

#[test]
#[ignore = "desktop: shows a window; run with --ignored when the user is away"]
fn show_takes_keyboard_focus_and_escape_closes() {
    snip_win::set_dpi_awareness().unwrap();
    // The real layout, covered by synthetic grey pictures: nothing is captured.
    let l = snip_win::monitors().unwrap();
    let mut overlay = Overlay::prepare(&l).unwrap();
    let f = frozen(&mut overlay, &l);
    overlay.show(f, Vec::new(), Mode::Rectangle, true).unwrap();
    assert!(overlay.is_open());
    let ours = overlay.window_handles();
    assert!(pump_until(Duration::from_millis(500), || {
        // SAFETY: a plain query.
        let fg = unsafe { GetForegroundWindow() };
        ours.contains(&(fg.0 as isize))
    }));
    press(VK_ESCAPE.0);
    assert!(pump_until(Duration::from_millis(200), || !overlay.is_open()));
    let (result, _frozen) = overlay.take_result().unwrap();
    assert!(matches!(result, OverlayResult::Cancelled), "{result:?}");
    // The dim fades out over 350 ms (at once with "Animation effects" off), then the
    // windows hide.
    assert!(pump_until(Duration::from_millis(1000), || {
        if overlay.frame_waits().is_some() {
            overlay.on_frame(None);
        }
        // SAFETY: a plain query on our own windows.
        ours.iter()
            .all(|h| !unsafe { IsWindowVisible(HWND(*h as *mut _)) }.as_bool())
    }));
}
