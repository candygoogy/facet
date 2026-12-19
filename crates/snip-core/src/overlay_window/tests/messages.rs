//! The overlay's messages give way, the Windows way: a flyout, a menu or a drop-down that
//! opens takes the toast's place at once. Window mode's "There are no windows to select"
//! is the toast's look in the toast's place, and stays while there are no windows; a
//! window that hides itself from screenshots is told there first.

use snip_render::{BarToast, NO_WINDOWS_TEXT, ToastKind, ToastMessage, ToastSide};

use super::super::extractor::{ToastOn, notice_view, session_toast};
use super::*;

/// Whether the toast was dismissed; `None` without one.
fn toast_dismissed(overlay: &Overlay) -> Option<bool> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref()?;
    s.toast.as_ref().map(|t| t.dismissed.is_some())
}

/// Whether the toast shows now (coming in, held or fading out).
fn toast_showing(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    session_toast(s, &state.layout, Instant::now()).is_some()
}

/// Shows a toast beside the bar `on` and lets it come in.
fn show_a_toast(overlay: &mut Overlay, on: ToastOn) {
    overlay
        .state
        .borrow_mut()
        .show_toast(ToastKind::Done, "Text copied".into(), on);
    settle_frames(overlay);
    assert_eq!(toast_dismissed(overlay), Some(false));
    assert!(toast_showing(overlay));
}

#[test]
fn a_tool_flyout_opening_takes_the_toast_s_place_at_once() {
    let (mut overlay, _) = overlay_with_the_pen();
    show_a_toast(&mut overlay, ToastOn::Toolbar);
    // The pen is chosen: a click on it opens its flyout.
    click_button(&mut overlay, ControlId::Pen);
    assert!(menu_of(&overlay).is_some(), "the pen's flyout opened");
    turn(&mut overlay);
    assert_eq!(toast_dismissed(&overlay), Some(true));
    // Without "Animation effects" it is gone at once.
    assert!(!toast_showing(&overlay));
}

#[test]
fn the_mode_menu_opening_fades_the_toast_out_over_167_ms() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    end_fades(&mut overlay);
    show_a_toast(&mut overlay, ToastOn::Bar);
    let menu = bar_point(&overlay, ControlId::ModeMenu);
    click_at(&mut overlay, menu);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .menu_open()
    );
    turn(&mut overlay);
    assert_eq!(toast_dismissed(&overlay), Some(true));
    // It fades out from now, where it is, and asks for frames meanwhile; 167 ms on it has
    // gone, long before its hold would end.
    assert!(toast_showing(&overlay));
    assert!(overlay.frame_waits().is_some());
    {
        let mut state = overlay.state.borrow_mut();
        let t = state.session.as_mut().unwrap().toast.as_mut().unwrap();
        let back = Duration::from_millis(168);
        t.since -= back;
        t.dismissed = t.dismissed.map(|d| d - back);
    }
    assert!(!toast_showing(&overlay));
    // A toast that comes while the menu stays open is not dismissed again.
    show_a_toast(&mut overlay, ToastOn::Bar);
    turn(&mut overlay);
    assert_eq!(toast_dismissed(&overlay), Some(false));
}

/// A hidden overlay in Window mode with no window to pick, with Windows' "Animation
/// effects" as `animations`.
fn no_windows(animations: bool) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), animations);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay
}

/// The notice as it shows now (its text kept for the test's run).
fn notice(overlay: &Overlay) -> Option<BarToast<'static>> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    notice_view(
        s.notice.as_ref(),
        s.bar.rect,
        s.animations,
        &state.layout,
        Instant::now(),
    )
    .map(|n| BarToast {
        message: ToastMessage {
            kind: n.message.kind,
            text: String::leak(n.message.text.to_owned()),
        },
        anchor: n.anchor,
        rest: n.rest,
        offset: n.offset,
        opacity: n.opacity,
        scale: n.scale,
    })
}

#[test]
fn no_windows_to_select_is_a_note_in_the_toast_s_place_and_stays_while_there_are_none() {
    let mut overlay = no_windows(false);
    let n = notice(&overlay).expect("the notice shows");
    let bar = overlay.state.borrow().session.as_ref().unwrap().bar.rect;
    // The shared toast: a note (the blue "i"), one line, 8 DIPs under the capture bar,
    // centred on it, 40 DIPs high.
    assert_eq!(n.message.kind, ToastKind::Note);
    assert_eq!(n.message.text, NO_WINDOWS_TEXT);
    assert_eq!((n.anchor.bar, n.anchor.side), (bar, ToastSide::Below));
    assert_eq!(n.rest.top, bar.bottom + 8);
    assert_eq!(n.rest.height(), 40);
    assert!((n.rest.left + n.rest.right - bar.left - bar.right).abs() <= 1);
    assert_eq!((n.offset, n.opacity), (0, 255));
    // It stays while there are no windows, long past a toast's hold, and wants no frames.
    overlay
        .state
        .borrow_mut()
        .session
        .as_mut()
        .unwrap()
        .notice
        .as_mut()
        .unwrap()
        .since -= Duration::from_secs(60);
    settle_frames(&mut overlay);
    assert_eq!(notice(&overlay).map(|n| n.rest), Some(n.rest));
    // The mode menu opening takes its place; closing it brings it back.
    let menu = bar_point(&overlay, ControlId::ModeMenu);
    click_at(&mut overlay, menu);
    settle_frames(&mut overlay);
    assert_eq!(notice(&overlay), None);
    click_at(&mut overlay, menu);
    settle_frames(&mut overlay);
    assert_eq!(notice(&overlay).map(|n| n.rest), Some(n.rest));
    // Another mode: it goes.
    click_at(&mut overlay, menu);
    let rectangle = bar_point(&overlay, ControlId::ModeRectangle);
    click_at(&mut overlay, rectangle);
    settle_frames(&mut overlay);
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .mode(),
        Mode::Rectangle
    );
    assert_eq!(notice(&overlay), None);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .notice
            .is_none()
    );
}

#[test]
fn the_notice_comes_in_and_leaves_as_the_toast_does() {
    let mut overlay = no_windows(true);
    end_fades(&mut overlay);
    let n = notice(&overlay).expect("the notice shows");
    assert_eq!((n.offset, n.opacity), (0, 255), "in after its entrance");
    let menu = bar_point(&overlay, ControlId::ModeMenu);
    click_at(&mut overlay, menu);
    turn(&mut overlay);
    // Leaving: it fades out in place over 167 ms, with frames.
    let leaving = notice(&overlay).expect("still fading out");
    assert_eq!(leaving.now(), n.now());
    assert!(overlay.frame_waits().is_some());
    let gone = run_until(&mut overlay, Duration::from_secs(1), |o| {
        o.state.borrow().session.as_ref().unwrap().notice.is_none()
    });
    assert!(gone, "forgotten once faded out");
}

/// A hidden overlay in `mode` (no windows to pick), shown, without "Animation effects".
fn shown_in(mode: Mode) -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay.show(frozen, Vec::new(), mode, false).unwrap();
    settle_frames(&mut overlay);
    overlay
}

#[test]
fn unfocused_input_logs_no_location_or_handle() {
    let events = crate::logging::events(|| {
        log_unfocused_button(HWND(7654321usize as *mut _), WM_LBUTTONDOWN);
    });
    assert!(events.contains("button=") && events.contains("captured="));
    assert!(!events.contains("7654321") && !events.contains(" x=") && !events.contains(" y="));
}

/// What the scan at the open finds: a game that hides itself from screenshots.
fn a_game_hides_itself(overlay: &mut Overlay) {
    overlay
        .state
        .borrow_mut()
        .hidden_found(Some(snip_win::HiddenWindow {
            name: "Battlefield\u{2122} 6".to_owned(),
            pid: 7,
            hides: snip_win::Hides::Excluded,
        }));
    settle_frames(overlay);
}

/// A window over the screen that hides itself from screenshots, as the scan at the open
/// found it, is named in the notice under the capture bar, a problem, ahead of "There are
/// no windows to select". A drag that starts on it captures as anywhere else.
#[test]
fn a_window_hiding_itself_is_named_under_the_capture_bar_and_takes_no_clicks() {
    let mut overlay = shown_in(Mode::Window);
    assert_eq!(notice(&overlay).unwrap().message.text, NO_WINDOWS_TEXT);
    let lines = crate::logging::events(|| a_game_hides_itself(&mut overlay));
    assert!(lines.contains("hides itself") && !lines.contains("Battlefield"));
    let n = notice(&overlay).expect("the notice shows");
    let bar = overlay.state.borrow().session.as_ref().unwrap().bar.rect;
    assert_eq!(n.message.kind, ToastKind::Problem);
    assert_eq!(
        n.message.text,
        "Battlefield\u{2122} 6 hides itself from screenshots, so what\u{2019}s behind it shows \
         instead"
    );
    assert_eq!((n.anchor.bar, n.anchor.side), (bar, ToastSide::Below));
    assert_eq!((n.offset, n.opacity), (0, 255));

    let mut overlay = shown_in(Mode::Rectangle);
    assert_eq!(notice(&overlay), None);
    a_game_hides_itself(&mut overlay);
    let on = centre_of(notice(&overlay).expect("the notice shows").rest);
    let to = at(on.x + 300, on.y + 200);
    overlay.state.borrow_mut().on_move(on, false);
    overlay.state.borrow_mut().on_down(on);
    overlay.state.borrow_mut().on_move(to, true);
    overlay.state.borrow_mut().on_up(to);
    let captured = copied(&mut overlay).map(|r| region_bounds(&r));
    // The pixel under the pointer at the release is in.
    assert_eq!(captured, Some(rect(on.x, on.y, to.x + 1, to.y + 1)));
}
