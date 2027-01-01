//! Mode-transition invariants for [`SessionMode`]: Snip, Record, Extractor, and Picker are
//! mutually exclusive and never leave conflicting cross-mode state active.

use super::*;

#[test]
fn unified_overlay_flags_survive_picker_and_extractor_round_trips() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_unified_overlay(true);
    overlay.set_video(true, false);
    overlay.set_text(true, TextSink::new(|_| {}));
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    settle_frames(&mut overlay);

    let assert_unified_snip = |o: &Overlay| {
        let state = o.state.borrow();
        let s = state.session.as_ref().unwrap();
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
