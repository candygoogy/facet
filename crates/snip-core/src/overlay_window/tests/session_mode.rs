//! Mode-transition invariants for [`SessionMode`]: Snip, Record, Extractor, and Picker are
//! mutually exclusive and never leave conflicting cross-mode state active.

use super::*;

fn assert_single_mode(s: &Session) {
    let active = usize::from(s.is_snip())
        + usize::from(s.is_recording())
        + usize::from(s.is_extractor())
        + usize::from(s.is_picker());
    assert_eq!(active, 1, "exactly one SessionMode variant must be active");
}

#[test]
fn mode_transitions_are_mutually_exclusive_and_reject_cross_mode_entry() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_video(true, false);
    overlay.set_text(true, TextSink::new(|_| {}));
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);

    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_single_mode(s);
        assert!(s.is_snip());
        assert!(s.quick_markup());
        assert!(s.keeps_selection());
    }

    // Snip -> Record: Quick markup / Picker / Extractor are inactive and cannot be entered.
    overlay.state.borrow_mut().switch_video(true);
    overlay.state.borrow_mut().open_picker();
    overlay.state.borrow_mut().open_extractor();
    overlay.state.borrow_mut().toggle_quick_markup();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_single_mode(s);
        assert!(s.is_recording());
        assert!(!s.quick_markup());
        assert!(!s.keeps_selection());
        assert!(s.picker().is_none());
        assert!(s.extractor_options().is_none());
    }

    // Record -> Snip restores Quick markup.
    overlay.state.borrow_mut().switch_video(false);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_single_mode(s);
        assert!(s.is_snip());
        assert!(s.quick_markup());
    }

    // Snip -> Picker: Record / Extractor / Quick markup / nested Picker are blocked.
    overlay.state.borrow_mut().open_picker();
    let saved_bar_rect = overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .picker()
        .unwrap()
        .capture_bar
        .rect;
    overlay.state.borrow_mut().switch_video(true);
    overlay.state.borrow_mut().open_extractor();
    overlay.state.borrow_mut().toggle_quick_markup();
    overlay.state.borrow_mut().open_picker();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_single_mode(s);
        assert!(s.is_picker());
        assert!(!s.keeps_selection());
        assert_eq!(
            s.picker().unwrap().capture_bar.rect,
            saved_bar_rect,
            "second open_picker must not overwrite saved capture_bar"
        );
    }

    // Picker -> Snip restores Quick markup.
    overlay.state.borrow_mut().close_picker();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_single_mode(s);
        assert!(s.is_snip());
        assert!(s.quick_markup());
    }

    // Snip -> Extractor: Record / Picker / Quick markup are blocked.
    overlay.state.borrow_mut().open_extractor();
    overlay.state.borrow_mut().switch_video(true);
    overlay.state.borrow_mut().open_picker();
    overlay.state.borrow_mut().toggle_quick_markup();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_single_mode(s);
        assert!(s.is_extractor());
        assert!(s.can_return_to_snip());
        assert!(!s.keeps_selection());
        assert!(!s.quick_markup());
    }

    // Extractor -> Snip restores Quick markup.
    overlay.state.borrow_mut().close_extractor();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_single_mode(s);
        assert!(s.is_snip());
        assert!(s.quick_markup());
        assert!(!s.can_return_to_snip());
    }

    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn unified_overlay_flags_survive_picker_and_extractor_round_trips() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_unified_overlay(true);
    overlay.set_video(true, false);
    overlay.set_text(true, TextSink::new(|_| {}));
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, false)
        .unwrap();
    settle_frames(&mut overlay);

    let assert_unified_snip = |o: &Overlay| {
        let state = o.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_single_mode(s);
        assert!(s.is_snip());
        assert!(!s.quick_markup());
        assert!(s.keeps_selection());
        assert_eq!(
            s.mode.record_action(true, Mode::Rectangle),
            RecordAction::Available
        );
    };

    assert_unified_snip(&overlay);

    // Picker hides standing selection & record action while open, then restores unified Snip.
    overlay.state.borrow_mut().open_picker();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.is_picker());
        assert!(!s.keeps_selection());
        assert_eq!(
            s.mode.record_action(true, Mode::Rectangle),
            RecordAction::Hidden
        );
    }
    overlay.state.borrow_mut().close_picker();
    assert_unified_snip(&overlay);

    // Extractor hides standing selection & record action while open, then restores unified Snip.
    overlay.state.borrow_mut().open_extractor();
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.is_extractor());
        assert!(!s.keeps_selection());
        assert_eq!(
            s.mode.record_action(true, Mode::Rectangle),
            RecordAction::Hidden
        );
    }
    overlay.state.borrow_mut().close_extractor();
    assert_unified_snip(&overlay);

    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}
