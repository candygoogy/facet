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
        assert!(s.is_recording());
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
    {
        let state = overlay.state.borrow();
        let log = &state.session.as_ref().unwrap().zone_log;
        assert!(log.hit.is_some() && log.lit.is_some() && log.eligible.is_some());
    }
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

/// A window partly off the screen is recorded whole, so its own size decides whether it can
/// be: here only 100 pixels of its 600 show (found in review).
#[test]
fn a_window_partly_off_the_screen_is_judged_by_its_whole_size() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    let window = WindowInfo {
        id: 0x5_0a2c,
        bounds: rect(-500, 80, 100, 500),
        title: "pattern".to_owned(),
    };
    overlay.set_video(true, true);
    overlay
        .show(frozen, vec![window.clone()], Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(50, 300), false);
    overlay.state.borrow_mut().on_down(at(50, 300));
    overlay.state.borrow_mut().on_up(at(50, 300));
    settle_frames(&mut overlay);
    // The Start bar shows the size recorded, the whole window's.
    let shown = {
        let state = overlay.state.borrow();
        let strip = state
            .session
            .as_ref()
            .unwrap()
            .markup
            .toolbar
            .as_ref()
            .unwrap();
        strip.bar.controls.iter().find_map(|c| match c.id {
            ControlId::RecZoneSize(size) => Some(size),
            _ => None,
        })
    };
    assert_eq!(shown, Some(snip_geometry::Size { w: 600, h: 420 }));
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
        other => panic!("Start records the whole window, not {other:?}"),
    }
}

/// Win+Shift+R in combined mode, Window mode: a click on a window too small to record says
/// so, and the next click still picks another window (found in review).
#[test]
fn instant_record_picks_a_window_after_one_too_small() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_unified_overlay(true);
    overlay.set_video(true, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    let small = WindowInfo {
        id: 0x5_0a2d,
        bounds: rect(50, 50, 90, 90),
        title: "small".to_owned(),
    };
    let big = WindowInfo {
        id: 0x5_0a2e,
        bounds: rect(300, 200, 900, 600),
        title: "big".to_owned(),
    };
    overlay
        .show(frozen, vec![small, big.clone()], Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    let click = |overlay: &mut Overlay, p: Point| {
        overlay.state.borrow_mut().on_move(p, false);
        overlay.state.borrow_mut().on_down(p);
        overlay.state.borrow_mut().on_up(p);
        settle_frames(overlay);
    };
    click(&mut overlay, at(70, 70));
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    assert_eq!(
        toast_says(&overlay).as_deref(),
        Some("Select a bigger area")
    );
    click(&mut overlay, at(600, 400));
    match overlay.take_result() {
        Some((OverlayResult::Record(selection), _)) => assert_eq!(
            selection,
            crate::record_flow::RecordSelection::Window {
                hwnd: big.id,
                bounds: big.bounds,
            }
        ),
        other => panic!("the second click records the big window, not {other:?}"),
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

#[test]
fn unified_overlay_record_button_starts_recording_selected_zone() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_unified_overlay(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    assert!(!overlay.on_record_side());
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);
    let record_btn = toolbar_button(&overlay, ControlId::RecordSelection);
    click_at(&mut overlay, record_btn);
    match overlay.take_result() {
        Some((OverlayResult::Record(selection), _)) => assert_eq!(
            selection,
            crate::record_flow::RecordSelection::Zone {
                zone: rect(200, 200, 801, 601),
                monitors: vec![rect(0, 0, 1280, 720)],
            }
        ),
        other => panic!("RecordSelection records the zone, not {other:?}"),
    }

    // Window mode: keyboard activation of RecordSelection records the picked window.
    let window = WindowInfo {
        id: 0x5_0a2c,
        bounds: rect(100, 80, 700, 500),
        title: "pattern".to_owned(),
    };
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![window.clone()], Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(300, 300), false);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_up(at(300, 300));
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().session.as_mut().unwrap().focus = Some(ControlId::RecordSelection);
    assert!(overlay.state.borrow_mut().on_key(
        windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN.0,
        NO_MODS
    ));
    match overlay.take_result() {
        Some((OverlayResult::Record(selection), _)) => assert_eq!(
            selection,
            crate::record_flow::RecordSelection::Window {
                hwnd: window.id,
                bounds: window.bounds,
            }
        ),
        other => panic!("Enter on focused RecordSelection records the window, not {other:?}"),
    }
}

#[test]
fn unified_overlay_hides_record_for_freeform_and_when_recording_disabled() {
    let has_record = |overlay: &Overlay| {
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .and_then(|s| s.markup.shown_toolbar())
            .is_some_and(|bar| {
                bar.controls
                    .iter()
                    .any(|c| c.id == ControlId::RecordSelection)
            })
    };

    // Freeform mode with unified_overlay + video_available: keeps standing selection, hides record.
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_unified_overlay(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Freeform, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(400, 200), true);
    overlay.state.borrow_mut().on_move(at(350, 400), true);
    overlay.state.borrow_mut().on_up(at(200, 350));
    settle_frames(&mut overlay);
    assert!(overlay.is_open());
    assert!(!has_record(&overlay));
    let _ = toolbar_button(&overlay, ControlId::Copy);
    overlay.cancel(CloseReason::DisplayChanged);
    let _ = overlay.take_result();
    settle_frames(&mut overlay);

    // Rectangle mode with unified_overlay on but recording disabled: keeps standing selection, hides record.
    overlay.set_video(false, false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);
    assert!(overlay.is_open());
    assert!(!has_record(&overlay));
    let _ = toolbar_button(&overlay, ControlId::Copy);
}

#[test]
fn unified_overlay_tiny_selection_record_shows_select_bigger_toast() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_unified_overlay(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    // 11 x 401 pixels: below the minimum recording size.
    overlay.state.borrow_mut().on_down(at(100, 100));
    overlay.state.borrow_mut().on_move(at(110, 500), true);
    overlay.state.borrow_mut().on_up(at(110, 500));
    settle_frames(&mut overlay);
    assert!(overlay.is_open());
    let record_btn = toolbar_button(&overlay, ControlId::RecordSelection);
    click_at(&mut overlay, record_btn);
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    assert_eq!(
        toast_says(&overlay).as_deref(),
        Some("Select a bigger area")
    );
}

#[test]
fn unified_overlay_hides_photo_video_switch_and_blocks_switching() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_unified_overlay(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    {
        let state = overlay.state.borrow();
        let bar = &state.session.as_ref().unwrap().bar;
        assert!(
            !bar.controls
                .iter()
                .any(|c| matches!(c.id, ControlId::Photo | ControlId::Video)),
            "combined capture mode must not show the Photo/Video switch"
        );
    }
    overlay.state.borrow_mut().switch_video(true);
    assert!(!overlay.on_record_side());
    overlay.cancel(CloseReason::DisplayChanged);
    let _ = overlay.take_result();
    settle_frames(&mut overlay);

    // Explicit Win+Shift+R in combined mode opens instant-record: shows the red-dot Record
    // badge (no Photo/Video switch), and releasing a drag immediately starts recording.
    overlay.set_video(true, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    assert!(overlay.on_record_side());
    {
        let state = overlay.state.borrow();
        let bar = &state.session.as_ref().unwrap().bar;
        assert!(
            !bar.controls
                .iter()
                .any(|c| matches!(c.id, ControlId::Photo | ControlId::Video))
        );
        assert!(
            bar.controls
                .iter()
                .any(|c| c.id == ControlId::InstantRecordBadge),
            "combined mode Win+Shift+R must show the instant-record indicator badge"
        );
    }
    // Too-small drag in instant-record mode shows the toast and stays open for another drag.
    overlay.state.borrow_mut().on_down(at(100, 100));
    overlay.state.borrow_mut().on_move(at(108, 200), true);
    overlay.state.borrow_mut().on_up(at(108, 200));
    settle_frames(&mut overlay);
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    assert_eq!(
        toast_says(&overlay).as_deref(),
        Some("Select a bigger area")
    );
    // Valid drag starts recording immediately on release (no Start bar click needed).
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    overlay.state.borrow_mut().on_up(at(700, 500));
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Record(_), _))
    ));
    assert!(!overlay.take_record_from_start_bar());
    assert_eq!(overlay.take_record_bar_reveal_delay_ms(), 0);
}

#[test]
fn combined_mode_prewarms_on_selection_and_uses_animated_handoff() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_unified_overlay(true);
    overlay.set_record_countdown(true);
    overlay.state.borrow_mut().animations_override = Some(true);

    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    // Before selecting a region, helper is not pre-warmed yet.
    assert!(!overlay.can_record_selection());

    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);
    // Once a rectangle selection stands in combined mode, helper pre-warm is signalled.
    assert!(overlay.can_record_selection());

    let record_btn = toolbar_button(&overlay, ControlId::RecordSelection);
    click_at(&mut overlay, record_btn);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Record(_), _))
    ));
    // Combined mode marks from_start_bar = false and delays facet-video's settled Record bar
    // so it lands pixel-for-pixel as the 220 ms pill morph finishes.
    assert!(!overlay.take_record_from_start_bar());
    assert!(overlay.take_record_bar_reveal_delay_ms() > 0);
    // With countdown + animations on, the overlay holds while the standing mark-up toolbar
    // morphs into the counting record bar and the selection frame fades out.
    {
        let state = overlay.state.borrow();
        let exit = state.exit.as_ref().expect("record hand-off exit");
        assert!(exit.record_handoff);
        assert!(exit.held.is_some());
        assert!(exit.record_morph.is_some());
        assert!(exit.marks_exit.is_some());
    }
    // Releasing the hold (simulating RecState::Countdown from facet-video) clamps/ends it cleanly.
    overlay.release_record_hold();
    overlay.end_exit();
}

#[test]
fn cancel_record_hold_ends_morph_immediately_without_waiting_min_hold() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_unified_overlay(true);
    overlay.set_record_countdown(true);
    overlay.state.borrow_mut().animations_override = Some(true);

    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);

    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);

    let record_btn = toolbar_button(&overlay, ControlId::RecordSelection);
    click_at(&mut overlay, record_btn);
    {
        let state = overlay.state.borrow();
        let exit = state.exit.as_ref().expect("record hand-off exit");
        assert!(exit.record_handoff);
        assert!(exit.held.is_some());
        assert!(exit.record_morph.is_some());
    }

    // On failure to start recording, cancel_record_hold skips min_hold (220 ms) and clears
    // the morph immediately instead of finishing a fake 00:00 Record bar.
    overlay.cancel_record_hold();
    if let Some(exit) = overlay.state.borrow().exit.as_ref() {
        assert!(exit.held.is_none());
        assert!(exit.record_morph.is_none());
    }
    overlay.end_exit();
}

#[test]
fn standard_mode_start_bar_uses_record_morph_and_reveal_delay() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, true);
    overlay.set_unified_overlay(false);
    overlay.set_record_countdown(true);
    overlay.state.borrow_mut().animations_override = Some(true);

    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    assert!(overlay.on_record_side());

    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);

    let start_btn = toolbar_button(&overlay, ControlId::RecStart);
    click_at(&mut overlay, start_btn);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Record(_), _))
    ));
    assert!(overlay.take_record_from_start_bar());
    assert_eq!(overlay.take_record_bar_reveal_delay_ms(), 195);
    {
        let state = overlay.state.borrow();
        let exit = state.exit.as_ref().expect("record hand-off exit");
        assert!(exit.record_handoff);
        assert!(exit.held.is_some());
        assert!(exit.min_hold.is_some());
        let morph = exit.record_morph.as_ref().expect("Start bar pill morph");
        assert!(
            morph
                .from
                .controls
                .iter()
                .any(|c| c.id == ControlId::RecStart)
        );
        assert!(morph.to.controls.iter().any(|c| c.id == ControlId::RecStop));
        assert!(exit.marks_exit.is_some());
    }

    // Countdown arriving early clamps held to min_hold (220 ms) rather than cutting off
    // exiting_marks_fade (167 ms) or the pill morph.
    overlay.release_record_hold();
    {
        let state = overlay.state.borrow();
        let exit = state.exit.as_ref().expect("still holding through morph");
        assert!(exit.held.is_some());
        assert_eq!(exit.held, exit.min_hold);
    }

    // On failure, cancel_record_hold clears the morph immediately.
    overlay.cancel_record_hold();
    if let Some(exit) = overlay.state.borrow().exit.as_ref() {
        assert!(exit.held.is_none());
        assert!(exit.record_morph.is_none());
    }
    overlay.end_exit();

    // With animations off, Start hides immediately with reveal delay 0 and leaves WDA alone.
    overlay.state.borrow_mut().animations_override = Some(false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(800, 600), true);
    overlay.state.borrow_mut().on_up(at(800, 600));
    settle_frames(&mut overlay);
    let start_btn = toolbar_button(&overlay, ControlId::RecStart);
    click_at(&mut overlay, start_btn);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Record(_), _))
    ));
    assert_eq!(overlay.take_record_bar_reveal_delay_ms(), 0);
    let state = overlay.state.borrow();
    assert!(state.exit.is_none());
    for w in &state.windows {
        assert_eq!(affinity(w.hwnd), WDA_NONE.0);
    }
}

#[test]
fn standard_mode_window_record_bar_target_matches_unclipped_bounds() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, true);
    overlay.set_unified_overlay(false);
    overlay.set_record_countdown(true);
    overlay.state.borrow_mut().animations_override = Some(true);

    // Overhanging window (extends slightly past monitor's left edge, e.g. maximized frame).
    let overhang = rect(-8, 80, 700, 500);
    let window = WindowInfo {
        id: 0x5_0a2c,
        bounds: overhang,
        title: "overhanging".to_owned(),
    };
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![window], Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(300, 300), false);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_up(at(300, 300));
    settle_frames(&mut overlay);

    let start_btn = toolbar_button(&overlay, ControlId::RecStart);
    click_at(&mut overlay, start_btn);
    assert!(matches!(
        overlay.take_result(),
        Some((
            OverlayResult::Record(crate::record_flow::RecordSelection::Window { .. }),
            _
        ))
    ));
    let expected = snip_render::record_bar_counting(
        overhang,
        rect(0, 0, 1280, 720),
        100,
        &snip_render::RecordBarState {
            paused: false,
            elapsed_ms: 0,
            system_sound: true,
            mic: snip_render::RecMic::Off,
        },
    );
    {
        let state = overlay.state.borrow();
        let morph = state
            .exit
            .as_ref()
            .and_then(|e| e.record_morph.as_ref())
            .expect("window recording morph");
        assert_eq!(
            morph.to.rect, expected.rect,
            "Window morph target must use unclipped bounds matching facet-video's geo_of"
        );
    }
    overlay.end_exit();
}

#[test]
fn switch_video_preserves_hover_cancels_scan_hides_and_restores_ink_and_clears_orphan() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_unified_overlay(false);
    overlay.set_text(true, TextSink::new(|_| {}));
    overlay.state.borrow_mut().animations_override = Some(true);

    // 1. Quick markup ON: standing selection with drawn ink + Scan text active.
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);

    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    overlay.state.borrow_mut().on_up(at(700, 500));
    settle_frames(&mut overlay);

    // Draw a shape (stays selected) and record its corner + a handle point.
    let shapes = toolbar_button(&overlay, ControlId::Shapes);
    click_at(&mut overlay, shapes);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(500, 400), true);
    overlay.state.borrow_mut().on_up(at(500, 400));
    settle_frames(&mut overlay);
    assert_eq!(objects(&overlay), 1);
    let shape_origin = {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.markup.tools.selected().is_some());
        match s.markup.doc.objects().last() {
            Some((_, snip_draw::Object::Shape(sh))) => sh.a,
            other => panic!("expected drawn shape, got {other:?}"),
        }
    };
    let shape_handle = at(300, 300);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(
            s.markup.on_shape_handle(shape_handle),
            "shape handle is hit on the Photo side"
        );
        assert_eq!(
            state.shape_at(Some(at(450, 350))),
            Some(Shape::Arrow),
            "drawing tool shows Arrow inside selection on Photo"
        );
    }

    // Activate Scan text mode on the standing selection.
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        s.markup.set_scan_text(true);
        assert!(s.markup.scan_text_on());
        assert!(super::super::misclick::has_work(s));
    }

    // Hover and click the Video toggle on the capture bar.
    let video_btn = {
        let state = overlay.state.borrow();
        let c = state
            .session
            .as_ref()
            .unwrap()
            .bar
            .controls
            .iter()
            .find(|c| c.id == ControlId::Video)
            .unwrap();
        at(
            (c.rect.left + c.rect.right) / 2,
            (c.rect.top + c.rect.bottom) / 2,
        )
    };
    overlay.state.borrow_mut().on_move(video_btn, false);
    click_at(&mut overlay, video_btn);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.is_recording());
        assert!(
            !s.markup.scan_text_on(),
            "Scan text cancelled on Video side"
        );
        assert!(
            !super::super::misclick::has_work(s),
            "hidden ink must not block recording zone edits"
        );
        assert!(
            !s.markup.on_shape_handle(shape_handle),
            "hidden shape handles must not intercept presses on Video"
        );
        assert_eq!(
            state.shape_at(Some(at(450, 350))),
            Some(Shape::SizeAll),
            "cursor inside recording zone must be Move even with a drawing tool chosen"
        );
        // Hover preserved on the rebuilt capture bar at last_pointer.
        let hovered_any = s
            .bar
            .controls
            .iter()
            .any(|c| c.state == ControlState::Hovered);
        let video_checked = s
            .bar
            .controls
            .iter()
            .any(|c| c.id == ControlId::Video && c.state == ControlState::Checked);
        assert!(video_checked || hovered_any);
        // Standing toolbar morphed into Start bar rather than ghosting.
        let m = s.motion.motion(Instant::now());
        assert!(m.toolbar_ghost.is_none());
        assert!(m.toolbar_morph.is_some());
    }

    // On Video, arrows nudge the recording rectangle (not the hidden shape),
    // and Ctrl+Z / Ctrl+Y / Delete must not mutate or delete hidden ink.
    let before_sel = selection_and_strip(&overlay).0;
    assert_eq!(before_sel, Some(Region::Rect(rect(200, 200, 701, 501))));
    let no_mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
    };
    let ctrl_mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };
    assert!(overlay.state.borrow_mut().on_key(VK_RIGHT.0, no_mods));
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(rect(201, 200, 702, 501))),
        "Right arrow on Video must move the selection, not the hidden shape"
    );
    overlay
        .state
        .borrow_mut()
        .on_key(u16::from(b'Z'), ctrl_mods);
    overlay
        .state
        .borrow_mut()
        .on_key(u16::from(b'Y'), ctrl_mods);
    overlay.state.borrow_mut().on_key(VK_DELETE.0, no_mods);
    assert_eq!(
        objects(&overlay),
        1,
        "Ctrl+Z / Ctrl+Y / Delete on Video must not mutate hidden Photo ink"
    );
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        match s.markup.doc.objects().last() {
            Some((_, snip_draw::Object::Shape(sh))) => assert_eq!(
                sh.a, shape_origin,
                "hidden shape position must stay unchanged after Video arrow/undo/delete"
            ),
            other => panic!("expected hidden shape to remain intact, got {other:?}"),
        }
    }

    // Ink and shape handles are restored when switching back to Photo.
    overlay.state.borrow_mut().switch_video(false);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(!s.is_recording());
        assert!(
            super::super::misclick::has_work(s),
            "ink restored when returning to Photo"
        );
        assert!(
            s.markup.on_shape_handle(shape_handle),
            "shape handle active again on Photo"
        );
    }
    assert_eq!(objects(&overlay), 1);

    // Also verify Pen tool active on Photo -> Video keeps Move cursor and ignores Ctrl+Z.
    let pen = toolbar_button(&overlay, ControlId::Pen);
    click_at(&mut overlay, pen);
    overlay.state.borrow_mut().on_down(at(320, 320));
    overlay.state.borrow_mut().on_move(at(420, 360), true);
    overlay.state.borrow_mut().on_up(at(420, 360));
    settle_frames(&mut overlay);
    assert_eq!(objects(&overlay), 2);
    overlay.state.borrow_mut().switch_video(true);
    assert_eq!(
        overlay.state.borrow().shape_at(Some(at(450, 350))),
        Some(Shape::SizeAll),
        "cursor inside recording zone must be Move when Pen tool was active on Photo"
    );
    overlay
        .state
        .borrow_mut()
        .on_key(u16::from(b'Z'), ctrl_mods);
    assert_eq!(
        objects(&overlay),
        2,
        "Ctrl+Z on Video must not undo hidden Pen stroke"
    );
    overlay.state.borrow_mut().switch_video(false);
    assert_eq!(objects(&overlay), 2);
    overlay.cancel(CloseReason::DisplayChanged);
    let _ = overlay.take_result();
    settle_frames(&mut overlay);

    // 2. Quick markup OFF, Rectangle mode: Video -> Photo clears orphan standing selection.
    overlay.set_video(true, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    overlay.state.borrow_mut().on_up(at(700, 500));
    settle_frames(&mut overlay);
    assert!(selection_and_strip(&overlay).0.is_some());

    overlay.state.borrow_mut().switch_video(false);
    assert!(
        selection_and_strip(&overlay).0.is_none(),
        "orphan Rectangle selection cleared when returning to Quick-markup-off Photo"
    );
    assert!(selection_and_strip(&overlay).1.is_none());
    overlay.cancel(CloseReason::DisplayChanged);
    let _ = overlay.take_result();
    settle_frames(&mut overlay);

    // 3. Quick markup OFF, Window mode: Video -> Photo clears orphan Window selection.
    let window = WindowInfo {
        id: 0x5_0a2c,
        bounds: rect(100, 80, 700, 500),
        title: "pattern".to_owned(),
    };
    overlay.set_video(true, true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![window], Mode::Window, false)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_move(at(300, 300), false);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_up(at(300, 300));
    settle_frames(&mut overlay);
    assert!(selection_and_strip(&overlay).0.is_some());

    overlay.state.borrow_mut().switch_video(false);
    assert!(
        selection_and_strip(&overlay).0.is_none(),
        "orphan Window selection cleared when returning to Quick-markup-off Photo"
    );
    assert!(selection_and_strip(&overlay).1.is_none());
}

#[test]
fn unified_overlay_win_shift_r_with_fullscreen_mode_skips_showing_overlay() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    {
        let mut state = overlay.state.borrow_mut();
        state.pointer_now = || Some(Point { x: 400, y: 300 });
        state.foreground = || GAME;
    }
    overlay.set_video(true, true);
    overlay.set_unified_overlay(true);
    overlay.set_full_screen_open_check(Some((GAME, true)));
    overlay.set_full_screen_app(Some(Some(bounds)));

    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::FullScreen, false)
        .unwrap();

    // Never leaves a half-initialized session or triggers mid-show teardown.
    assert!(!overlay.is_open());
    match overlay.take_result() {
        Some((
            OverlayResult::Record(crate::record_flow::RecordSelection::Zone { zone, monitors }),
            _,
        )) => {
            assert_eq!(zone, bounds);
            assert_eq!(monitors, vec![bounds]);
        }
        other => panic!("expected instant full-screen Record result, got {other:?}"),
    }
    assert!(!overlay.take_record_from_start_bar());
    assert!(overlay.take_record_quiet_game());
}
