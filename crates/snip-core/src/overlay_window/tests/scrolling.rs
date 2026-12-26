//! Scrolling: the pick and the result the overlay ends with. The mode menu doesn't offer
//! the row yet, so the tests add it.

use super::*;

fn turn_scrolling_on(overlay: &Overlay) {
    let mut state = overlay.state.borrow_mut();
    let session = state.session.as_mut().unwrap();
    session.bar.offer_scrolling(ControlState::Normal);
    state.activate(ControlId::ModeScrolling);
}

/// With Scrolling on, the release of a drawn rectangle ends the overlay at once with the
/// rectangle to scroll, also with Quick markup on (which would otherwise show its toolbar),
/// and without a fade: the windows must be gone before the page's first frame is taken.
#[test]
fn a_part_picked_with_scrolling_on_ends_the_overlay_with_its_rectangle() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), true);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    turn_scrolling_on(&overlay);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.bar.scrolling());
        assert_eq!(s.selection.mode(), Mode::Rectangle);
    }
    overlay.state.borrow_mut().on_down(at(30, 100));
    overlay.state.borrow_mut().on_move(at(130, 140), true);
    overlay.state.borrow_mut().on_up(at(229, 189));
    assert!(!overlay.is_fading());
    let (result, _) = overlay.take_result().expect("a result");
    assert!(
        matches!(result, OverlayResult::Scroll(r) if r == rect(30, 100, 230, 190)),
        "{result:?}"
    );
}

/// Picking Rectangle again ends Scrolling: the same drag is a plain capture.
#[test]
fn picking_another_mode_ends_scrolling() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, false);
    turn_scrolling_on(&overlay);
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeRectangle);
    assert!(
        !overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .bar
            .scrolling()
    );
    overlay.state.borrow_mut().on_down(at(30, 100));
    overlay.state.borrow_mut().on_move(at(130, 140), true);
    overlay.state.borrow_mut().on_up(at(229, 189));
    let (result, _) = overlay.take_result().expect("a result");
    assert!(
        matches!(result, OverlayResult::Copy(Region::Rect(r), None) if r == rect(30, 100, 230, 190)),
        "{result:?}"
    );
    // A plain capture's mode is what the next one starts with.
    assert_eq!(overlay.last_choices(), Some((Mode::Rectangle, false)));
}

/// Scrolling is picked for one capture: what the next capture starts with stays as it was
/// (here: nothing remembered yet, though this one began in Window mode), not the rectangle
/// a scrolling part is picked as.
#[test]
fn picking_scrolling_does_not_change_the_remembered_mode() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), false);
    show_grey(&mut overlay, &layout, Mode::Window, false);
    turn_scrolling_on(&overlay);
    overlay.state.borrow_mut().on_down(at(30, 100));
    overlay.state.borrow_mut().on_move(at(130, 140), true);
    overlay.state.borrow_mut().on_up(at(229, 189));
    let (result, _) = overlay.take_result().expect("a result");
    assert!(matches!(result, OverlayResult::Scroll(_)), "{result:?}");
    assert_eq!(overlay.last_choices(), None);
}
