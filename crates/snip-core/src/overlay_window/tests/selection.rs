//! Presses, drags and right-clicks on the selection.

use super::*;
use snip_render::MarksSet;

#[test]
fn a_rectangle_press_and_release_at_one_point_leaves_the_overlay_usable() {
    let bounds = rect(0, 0, 1280, 720);
    for frame_between in [false, true] {
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show(frozen, Vec::new(), Mode::Rectangle, false)
            .unwrap();
        settle_frames(&mut overlay);
        let painted = paints(&overlay);
        overlay.state.borrow_mut().on_down(at(200, 200));
        if frame_between {
            turn(&mut overlay);
        }
        {
            // The press left a frame to paint, the swap chain's signal taken with nothing
            // presented since (as by a frame that found nothing to paint; hidden windows
            // may never get there by themselves).
            let mut state = overlay.state.borrow_mut();
            assert!(state.frame_driven());
            for w in &mut state.windows {
                w.stale = true;
                w.signal_taken = true;
            }
        }
        overlay.state.borrow_mut().on_up(at(200, 200));
        // Nothing selected, the press is over, the overlay stays open, and the frame the
        // press left for its signal is shown with the release: no window waits for a
        // swap chain signal it took itself, which would not come again.
        assert!(overlay.take_result().is_none());
        assert!(overlay.is_open());
        {
            let state = overlay.state.borrow();
            assert!(!state.frame_driven());
            assert!(
                state.windows.iter().all(|w| !(w.stale && w.signal_taken)),
                "a frame of the press still waits, a frame between: {frame_between}"
            );
        }
        assert!(run_until(&mut overlay, Duration::from_millis(300), |o| {
            o.frame_waits().is_none()
        }));
        assert!(paints(&overlay) >= painted);
        // A drag after it still selects at once.
        overlay.state.borrow_mut().on_down(at(200, 200));
        overlay.state.borrow_mut().on_move(at(400, 300), true);
        overlay.state.borrow_mut().on_up(at(400, 300));
        assert_eq!(
            copied(&mut overlay),
            Some(Region::Rect(rect(200, 200, 401, 301))),
            "a frame between: {frame_between}"
        );
    }
}

#[test]
fn a_drag_outside_the_selection_replaces_it_and_a_right_click_clears_it() {
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    let first = rect(200, 200, 401, 301);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(400, 300), true);
    overlay.state.borrow_mut().on_up(at(400, 300));
    let selected = (Some(Region::Rect(first)), Some(first), false);
    assert_eq!(selection_and_strip(&overlay), selected);

    // A tiny drag outside it changes nothing.
    overlay.state.borrow_mut().on_down(at(700, 500));
    overlay.state.borrow_mut().on_move(at(702, 502), true);
    assert_eq!(
        selection_and_strip(&overlay),
        (Some(Region::Rect(first)), Some(first), true)
    );
    overlay.state.borrow_mut().on_up(at(702, 502));
    assert_eq!(selection_and_strip(&overlay), selected);

    // A real one: the old selection and its strip go, then the strip comes for the new.
    overlay.state.borrow_mut().on_down(at(700, 500));
    overlay.state.borrow_mut().on_move(at(900, 600), true);
    assert_eq!(selection_and_strip(&overlay), (None, None, true));
    overlay.state.borrow_mut().on_up(at(900, 600));
    let second = rect(700, 500, 901, 601);
    assert_eq!(
        selection_and_strip(&overlay),
        (Some(Region::Rect(second)), Some(second), false)
    );

    // A right-click on the bar does nothing.
    let on_bar = {
        let state = overlay.state.borrow();
        let bar = state.session.as_ref().unwrap().bar.rect;
        at((bar.left + bar.right) / 2, (bar.top + bar.bottom) / 2)
    };
    overlay.state.borrow_mut().on_right_down(on_bar);
    assert_eq!(
        selection_and_strip(&overlay),
        (Some(Region::Rect(second)), Some(second), false)
    );

    // Elsewhere it clears the selection; the overlay stays open, the bar with it.
    overlay.state.borrow_mut().on_right_down(at(100, 600));
    assert_eq!(selection_and_strip(&overlay), (None, None, false));
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    settle_frames(&mut overlay);
}

#[test]
fn a_right_click_during_a_drag_cancels_it_and_the_overlay_stays_open() {
    let bounds = rect(0, 0, 1280, 720);
    for quick_markup in [false, true] {
        let (mut overlay, layout) = hidden_overlay(bounds, false);
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show(frozen, Vec::new(), Mode::Rectangle, quick_markup)
            .unwrap();
        settle_frames(&mut overlay);
        overlay.state.borrow_mut().on_down(at(200, 200));
        overlay.state.borrow_mut().on_move(at(400, 300), true);
        assert!(overlay.state.borrow().frame_driven());
        overlay.state.borrow_mut().on_right_down(at(400, 300));
        assert!(!overlay.state.borrow().frame_driven());
        // The rest of the drag and its release select nothing.
        overlay.state.borrow_mut().on_move(at(500, 400), true);
        overlay.state.borrow_mut().on_up(at(500, 400));
        assert_eq!(
            selection_and_strip(&overlay),
            (None, None, false),
            "quick markup {quick_markup}"
        );
        assert!(overlay.take_result().is_none());
        assert!(overlay.is_open());
        assert!(run_until(&mut overlay, Duration::from_millis(300), |o| {
            o.frame_waits().is_none()
        }));
        // A drag after it selects as usual.
        overlay.state.borrow_mut().on_down(at(200, 200));
        overlay.state.borrow_mut().on_move(at(400, 300), true);
        overlay.state.borrow_mut().on_up(at(400, 300));
        let expected = Region::Rect(rect(200, 200, 401, 301));
        if quick_markup {
            assert_eq!(selection_and_strip(&overlay).0, Some(expected));
        } else {
            assert_eq!(copied(&mut overlay), Some(expected));
        }
        settle_frames(&mut overlay);
    }
}

#[test]
fn a_freeform_shape_selected_while_the_dim_rises_paints_its_dim_as_it_rises() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 480), true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Freeform, true)
        .unwrap();
    // Drawn and selected at once (Quick markup on: the overlay stays open), while the
    // compositor still fades the dim in.
    let shape = [at(100, 100), at(400, 90), at(450, 350), at(120, 380)];
    overlay.state.borrow_mut().on_down(shape[0]);
    for p in &shape[1..] {
        overlay.state.borrow_mut().on_move(*p, true);
        turn(&mut overlay);
    }
    overlay.state.borrow_mut().on_up(shape[3]);
    assert!(matches!(stage(&overlay), Some(Stage::Entering { .. })));
    // The bands change with the marks layer's next frame.
    assert!(run_until(&mut overlay, Duration::from_millis(100), |o| {
        o.state.borrow().windows[0].stack.bands() == [None; 4]
    }));
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(matches!(s.selection.region(), Some(Region::Path(_))));
        // Its hole is no rectangle: no band shows, the marks layer paints the dim.
        assert_eq!(state.windows[0].stack.bands(), [None; 4]);
    }
    // The marks layer is there at once (the capture bar, as Snipping Tool's), so the
    // painted dim follows the rising dim: until it has risen, each frame paints it a
    // little darker.
    assert_eq!(
        overlay.state.borrow().windows[0].stack.marks_set(),
        MarksSet::Held(1.0)
    );
    let selected = paints(&overlay);
    assert!(overlay.frame_waits().is_some());
    turn(&mut overlay);
    end_fades(&mut overlay);
    assert_eq!(stage(&overlay), Some(Stage::Settled));
    settle_frames(&mut overlay);
    assert!(paints(&overlay) > selected + 1);
    assert!(overlay.frame_waits().is_none());
    // Closing: the marks layer keeps its frame and fades out with the dim.
    let before_exit = paints(&overlay);
    overlay.state.borrow_mut().finish(OverlayResult::Cancelled);
    assert!(run_until(&mut overlay, Duration::from_millis(200), |o| {
        o.state.borrow().windows[0].fade.is_some()
    }));
    assert_eq!(paints(&overlay), before_exit);
    assert_eq!(
        overlay.state.borrow().windows[0].stack.marks_set(),
        MarksSet::Fading
    );
    end_fades(&mut overlay);
    assert!(!overlay.is_fading());
}

#[test]
fn with_animation_effects_off_the_dim_shows_at_once_without_a_fade() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 480), false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    // Before the windows would show, and once they do: the picture and the marks (not the
    // picture again when it is a surface, which keeps it), the dim at once with no fade.
    let shown = if picture_layer() == PictureLayer::Surface {
        3
    } else {
        4
    };
    assert_eq!(paints(&overlay), shown);
    assert_eq!(stage(&overlay), Some(Stage::Settled));
    assert!(overlay.state.borrow().windows[0].fade.is_none());
    assert!(overlay.frame_waits().is_none());
    // Closing hides at once.
    overlay.state.borrow_mut().finish(OverlayResult::Cancelled);
    assert!(!overlay.is_fading());
    assert_eq!(paints(&overlay), shown);
}
