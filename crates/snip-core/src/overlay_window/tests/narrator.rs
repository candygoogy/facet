//! Narrator: a UI Automation client finds the capture bar's
//! controls on an overlay window.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, TreeScope_Descendants, UIA_ButtonControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use super::*;

/// The names and control types a UI Automation client finds below window `hwnd`, read on
/// a thread of its own (a client must not call into its own thread's windows).
fn client_names(hwnd: isize) -> windows::core::Result<Vec<(String, i32)>> {
    // SAFETY: COM on this thread, released at the end; the window's handle is only passed
    // on.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let found = (|| {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let window = uia.ElementFromHandle(HWND(hwnd as *mut _))?;
            let all = window.FindAll(TreeScope_Descendants, &uia.CreateTrueCondition()?)?;
            let mut out = Vec::new();
            for i in 0..all.Length()? {
                let e = all.GetElement(i)?;
                out.push((e.CurrentName()?.to_string(), e.CurrentControlType()?.0));
            }
            Ok(out)
        })();
        CoUninitialize();
        found
    }
}

#[test]
#[ignore = "desktop: reads the overlay through UI Automation. When the user is away, run `cargo test -p snip-core --lib overlay_window::tests::narrator::a_ui_automation_client_finds_the_close_button_on_the_overlay -- --ignored --exact`"]
fn a_ui_automation_client_finds_the_close_button_on_the_overlay() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    end_fades(&mut overlay);
    let hwnd = {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        state.windows[s.bar_window].hwnd.0 as isize
    };
    let (tx, rx) = mpsc::channel();
    let client = std::thread::spawn(move || {
        let _ = tx.send(client_names(hwnd));
    });
    // The overlay's thread answers the client's WM_GETOBJECT and the provider's calls.
    let deadline = Instant::now() + Duration::from_secs(20);
    let found = loop {
        let mut msg = MSG::default();
        // SAFETY: this thread's own message queue.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Ok(found) = rx.try_recv() {
            break found.unwrap();
        }
        assert!(Instant::now() < deadline, "the client got no answer");
        std::thread::sleep(Duration::from_millis(5));
    };
    client.join().unwrap();
    assert!(
        found
            .iter()
            .any(|(name, kind)| name == "Close" && *kind == UIA_ButtonControlTypeId.0),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|(name, _)| name == crate::uia::OVERLAY_TOOLBAR)
    );
}

/// The high-frequency and paint messages that never rebuild the UI Automation element tree
/// do not trigger a full model sync; interactive state-changing messages still do.
#[test]
fn raw_input_and_the_pointer_shape_do_not_sync_ui_automation() {
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_GETOBJECT, WM_INPUT, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_TIMER,
    };
    for msg in [
        WM_INPUT,
        WM_SETCURSOR,
        WM_GETOBJECT,
        WM_MOUSEMOVE,
        WM_TIMER,
        WM_PAINT,
        WM_NCHITTEST,
    ] {
        assert!(!uia_may_change(msg), "{msg:#x}");
    }
    for msg in [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_KEYDOWN, WM_KEYUP] {
        assert!(uia_may_change(msg), "{msg:#x}");
    }
}
