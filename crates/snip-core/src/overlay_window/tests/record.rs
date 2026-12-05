//! The overlay's Record side.

use super::*;

/// On the Record side, a released selection shows the Start bar where Quick markup's
/// toolbar goes (Quick markup off: no copy on release), a press inside it draws nothing,
/// Freeform opened as Rectangle, a zone too small is refused with the bar's note, and
/// Start closes with the zone.
#[test]
fn the_record_side_shows_start_and_closes_with_the_zone() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay.set_video(true, true);
    overlay
        .show(frozen, Vec::new(), Mode::Freeform, false)
        .unwrap();
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.video);
        assert_eq!(s.selection.mode(), Mode::Rectangle);
        let video = s.bar.controls.iter().find(|c| c.id == ControlId::Video);
        assert_eq!(video.map(|c| c.state), Some(ControlState::Checked));
    }
    // Too small: 11 x 401 stays open with the note.
    overlay.state.borrow_mut().on_down(at(100, 100));
    overlay.state.borrow_mut().on_move(at(110, 500), true);
    overlay.state.borrow_mut().on_up(at(110, 500));
    settle_frames(&mut overlay);
    assert!(overlay.take_result().is_none());
    let start = toolbar_button(&overlay, ControlId::RecStart);
    click_at(&mut overlay, start);
    assert!(overlay.is_open());
    assert_eq!(
        toast_says(&overlay).as_deref(),
        Some("Select a bigger area")
    );
    // A zone big enough.
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);
    let (region, strip, _) = selection_and_strip(&overlay);
    assert_eq!(region, Some(Region::Rect(rect(200, 200, 801, 601))));
    assert_eq!(strip, Some(rect(200, 200, 801, 601)));
    // A press inside moves the zone; nothing is drawn.
    overlay.state.borrow_mut().on_down(at(400, 400));
    overlay.state.borrow_mut().on_up(at(400, 400));
    assert_eq!(objects(&overlay), 0);
    let start = toolbar_button(&overlay, ControlId::RecStart);
    click_at(&mut overlay, start);
    match overlay.take_result() {
        Some((OverlayResult::Record(selection), _)) => assert_eq!(
            selection,
            crate::record_flow::RecordSelection::Zone {
                zone: rect(200, 200, 801, 601),
                monitors: vec![rect(0, 0, 1280, 720)],
            }
        ),
        other => panic!("Start records the zone, not {other:?}"),
    }
    // The Record side's forced Rectangle is not the Snip side's remembered mode.
    assert_eq!(overlay.last_choices(), None);
}

/// On the Record side in Window mode, the window clicked is what Start records (its
/// handle, so the recording and Facet's border and bar follow it as it moves), not a
/// fixed zone where it was.
#[test]
fn start_in_window_mode_records_the_window_not_its_rectangle() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    let window = WindowInfo {
        id: 0x5_0a2c,
        bounds: rect(100, 80, 700, 500),
        title: "pattern".to_owned(),
    };
    overlay.set_video(true, true);
    overlay
        .show(frozen, vec![window.clone()], Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(300, 300), false);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_up(at(300, 300));
    settle_frames(&mut overlay);
    let start = toolbar_button(&overlay, ControlId::RecStart);
    click_at(&mut overlay, start);
    match overlay.take_result() {
        Some((OverlayResult::Record(selection), _)) => assert_eq!(
            selection,
            crate::record_flow::RecordSelection::Window {
                hwnd: window.id,
                bounds: window.bounds,
            }
        ),
        other => panic!("Start records the window, not {other:?}"),
    }
}

/// A picked window's rectangle changed by a handle is a zone again: Start records the
/// rectangle as it now is, not the window (found in review).
#[test]
fn a_picked_window_resized_by_a_handle_records_the_zone() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    let window = WindowInfo {
        id: 0x5_0a2c,
        bounds: rect(100, 80, 700, 500),
        title: "pattern".to_owned(),
    };
    overlay.set_video(true, true);
    overlay
        .show(frozen, vec![window], Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(300, 300), false);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_up(at(300, 300));
    settle_frames(&mut overlay);
    // The bottom-right handle, pulled in.
    overlay.state.borrow_mut().on_down(at(699, 499));
    overlay.state.borrow_mut().on_move(at(600, 400), true);
    overlay.state.borrow_mut().on_up(at(600, 400));
    settle_frames(&mut overlay);
    let (region, _, _) = selection_and_strip(&overlay);
    assert_ne!(region, Some(Region::Rect(rect(100, 80, 700, 500))));
    let start = toolbar_button(&overlay, ControlId::RecStart);
    click_at(&mut overlay, start);
    match overlay.take_result() {
        Some((OverlayResult::Record(selection), _)) => assert!(
            matches!(selection, crate::record_flow::RecordSelection::Zone { .. }),
            "{selection:?}"
        ),
        other => panic!("Start records the zone, not {other:?}"),
    }
}

/// Start never sets the windows' capture exclusion: set on the shown overlay
/// and back to `WDA_NONE` once it had hidden, it left other programs' XAML pop-ups unable
/// to open until Facet ended. Before a countdown the dim fades out (the recording's first
/// frame comes seconds later); without one the overlay hides at once, so no recorded frame
/// holds it.
#[test]
fn start_leaves_the_capture_exclusion_alone() {
    for countdown in [true, false] {
        let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay.set_video(true, true);
        overlay.set_record_countdown(countdown);
        overlay
            .show(frozen, Vec::new(), Mode::Rectangle, false)
            .unwrap();
        settle_frames(&mut overlay);
        overlay.state.borrow_mut().on_down(at(200, 200));
        overlay.state.borrow_mut().on_move(at(800, 600), true);
        overlay.state.borrow_mut().on_up(at(800, 600));
        settle_frames(&mut overlay);
        let start = toolbar_button(&overlay, ControlId::RecStart);
        click_at(&mut overlay, start);
        assert!(
            matches!(overlay.take_result(), Some((OverlayResult::Record(_), _))),
            "countdown {countdown}"
        );
        let state = overlay.state.borrow();
        assert!(!state.capture_excluded, "countdown {countdown}");
        for w in &state.windows {
            assert_eq!(affinity(w.hwnd), WDA_NONE.0, "countdown {countdown}");
        }
        assert_eq!(
            state.exit.is_some(),
            countdown,
            "fades out only before a countdown"
        );
    }
}

/// The Start bar's sound switches start as the settings have them, turn over on a click
/// in place, and are handed to Core for the settings, which the recording's job is made
/// from.
#[test]
fn the_start_bar_s_sound_switches_turn_over_for_the_job() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay.set_video(true, true);
    overlay.set_record_sound(true, false);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);
    let switch = |overlay: &Overlay, id| {
        let state = overlay.state.borrow();
        let bar = state
            .session
            .as_ref()
            .unwrap()
            .markup
            .shown_toolbar()
            .unwrap();
        let c = bar.controls.iter().find(|c| c.id == id).unwrap();
        (c.state == ControlState::Checked, c.rect)
    };
    let (sound_on, sound_at) = switch(&overlay, ControlId::RecSystemSound);
    let (mic_on, mic_at) = switch(&overlay, ControlId::RecMicrophone);
    assert!(sound_on && !mic_on);
    let start_at = toolbar_button(&overlay, ControlId::RecStart);
    assert_eq!(overlay.take_record_sound_change(), None);
    let mic = toolbar_button(&overlay, ControlId::RecMicrophone);
    click_at(&mut overlay, mic);
    settle_frames(&mut overlay);
    assert!(overlay.is_open());
    assert_eq!(switch(&overlay, ControlId::RecMicrophone), (true, mic_at));
    assert_eq!(
        switch(&overlay, ControlId::RecSystemSound),
        (true, sound_at)
    );
    assert_eq!(toolbar_button(&overlay, ControlId::RecStart), start_at);
    assert_eq!(overlay.take_record_sound_change(), Some((true, true)));
    assert_eq!(overlay.take_record_sound_change(), None);
}
