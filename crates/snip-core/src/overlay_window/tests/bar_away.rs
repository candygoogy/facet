//! The capture bar leaves during a selection drag.

use super::*;

#[test]
fn releasing_over_another_capture_button_never_activates_it() {
    let (mut overlay, _) = overlay_with_the_pen();
    draw_a_line(&mut overlay);
    let before = drawing_state(&overlay);
    let more = bar_point(&overlay, ControlId::MoreTools);
    let close = bar_point(&overlay, ControlId::Close);
    pointer_drag(&overlay, more, close);
    assert!(overlay.is_open() && overlay.take_result().is_none());
    assert_eq!(drawing_state(&overlay), before);

    let menu = bar_point(&overlay, ControlId::ModeMenu);
    click_at(&mut overlay, menu);
    let window = bar_point(&overlay, ControlId::ModeWindow);
    let full = bar_point(&overlay, ControlId::ModeFullScreen);
    pointer_drag(&overlay, window, full);
    assert_eq!(drawing_state(&overlay), before);
    let menu_open = |o: &Overlay| o.state.borrow().session.as_ref().unwrap().bar.menu_open();
    assert!(menu_open(&overlay));
    click_at(&mut overlay, menu);
    assert!(!menu_open(&overlay));

    // Leaving the button and coming back is still a click.
    overlay.state.borrow_mut().on_down(close);
    overlay.state.borrow_mut().on_move(more, true);
    overlay.state.borrow_mut().on_up(close);
    assert!(matches!(
        overlay.take_result(),
        Some((OverlayResult::Cancelled, _))
    ));
}

/// Rectangle mode, Quick markup and animations on, the entrance over.
fn bar_overlay() -> Overlay {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    end_fades(&mut overlay);
    settle_frames(&mut overlay);
    overlay
}

fn away(overlay: &Overlay) -> bool {
    let state = overlay.state.borrow();
    super::super::misclick::bar_away(state.session.as_ref().unwrap())
}

/// The capture bar as the next frame paints it: away, entering, or in place.
#[derive(Debug, PartialEq)]
enum Look {
    Away,
    Entering,
    Shown,
}

fn look(overlay: &mut Overlay) -> Look {
    // A frame tells the bar's animations what shows; looked at as it starts, so however
    // long it takes, nothing has run its course meanwhile.
    let now = Instant::now();
    overlay.state.borrow_mut().redraw();
    let state = overlay.state.borrow();
    let m = state.session.as_ref().unwrap().motion.motion(now);
    match (m.bar_away, m.bar_entrance) {
        (true, _) => Look::Away,
        (false, Some(_)) => Look::Entering,
        (false, None) => Look::Shown,
    }
}

/// The button comes up at `p` a few frames into the drag, as a hand's does: the bar has
/// begun to fade out by then (one told to come back before any of it was seen to go is
/// still in place, and has nothing to enter from).
fn release_after_frames(overlay: &Overlay, p: Point) {
    std::thread::sleep(Duration::from_millis(20));
    overlay.state.borrow_mut().on_up(p);
}

#[test]
fn a_click_never_moves_the_bar() {
    let mut overlay = bar_overlay();
    overlay.state.borrow_mut().on_down(at(600, 400));
    overlay.state.borrow_mut().on_move(at(601, 401), true);
    assert!(!away(&overlay), "below the minimum size");
    assert_eq!(look(&mut overlay), Look::Shown);
    overlay.state.borrow_mut().on_up(at(601, 401));
    assert!(!away(&overlay));
    assert_eq!(look(&mut overlay), Look::Shown);
}

#[test]
fn with_quick_markup_on_it_comes_back_on_release_with_the_toolbar() {
    let mut overlay = bar_overlay();
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    assert!(away(&overlay), "past the minimum size");
    assert_eq!(look(&mut overlay), Look::Away);
    // Gone for input at once: the crosshair over its spot.
    let bar = overlay.state.borrow().session.as_ref().unwrap().bar.rect;
    assert_eq!(
        overlay.state.borrow().shape_at(Some(centre_of(bar))),
        Some(Shape::Cross)
    );
    // Released: the bar enters again together with
    // Quick markup's toolbar.
    release_after_frames(&overlay, at(700, 500));
    assert!(!away(&overlay));
    assert_eq!(look(&mut overlay), Look::Entering);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .markup
            .toolbar
            .is_some()
    );
    settle_frames(&mut overlay);
    assert_eq!(look(&mut overlay), Look::Shown);
}

#[test]
fn resizing_or_moving_the_selection_sends_it_away_until_the_release() {
    // Quick markup on: with it off the release copies and the overlay closes.
    let mut overlay = bar_overlay();
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    assert_eq!(look(&mut overlay), Look::Away);
    release_after_frames(&overlay, at(700, 500));
    assert!(!away(&overlay));
    assert_eq!(look(&mut overlay), Look::Entering);
    settle_frames(&mut overlay);
    // Resizing by the right edge: away during the drag, back with its entrance on release.
    overlay.state.borrow_mut().on_down(at(700, 400));
    overlay.state.borrow_mut().on_move(at(800, 400), true);
    assert!(away(&overlay));
    assert_eq!(look(&mut overlay), Look::Away);
    release_after_frames(&overlay, at(800, 400));
    assert!(!away(&overlay));
    assert_eq!(look(&mut overlay), Look::Entering);
    settle_frames(&mut overlay);
    // Moving the whole selection: the same.
    overlay.state.borrow_mut().on_down(at(500, 400));
    overlay.state.borrow_mut().on_move(at(450, 350), true);
    assert!(away(&overlay));
    assert_eq!(look(&mut overlay), Look::Away);
    release_after_frames(&overlay, at(450, 350));
    assert!(!away(&overlay));
    assert_eq!(look(&mut overlay), Look::Entering);
}

#[test]
fn window_mode_keeps_the_bar() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    show_grey(&mut overlay, &layout, Mode::Window, true);
    end_fades(&mut overlay);
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    assert!(!away(&overlay));
}

#[test]
fn a_menu_opened_by_keys_closes_when_the_bar_goes_away() {
    let overlay = bar_overlay();
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(301, 301), true);
    // Alt+Down on the focused mode button while the press is held, below the minimum size.
    overlay.state.borrow_mut().session.as_mut().unwrap().focus = Some(ControlId::ModeMenu);
    overlay.state.borrow_mut().on_key(VK_DOWN.0, ALT);
    let menu_open = |o: &Overlay| o.state.borrow().session.as_ref().unwrap().bar.menu_open();
    assert!(menu_open(&overlay));
    // Past the minimum: the bar goes, its menu with it.
    overlay.state.borrow_mut().on_move(at(700, 500), true);
    assert!(away(&overlay));
    assert!(!menu_open(&overlay));
    overlay.state.borrow_mut().on_up(at(700, 500));
    // The next click is the screen's, not swallowed by the menu.
    overlay.state.borrow_mut().on_down(at(100, 600));
    let press = overlay.state.borrow().session.as_ref().unwrap().press;
    assert_eq!(press, Some(Press::Selection));
}
