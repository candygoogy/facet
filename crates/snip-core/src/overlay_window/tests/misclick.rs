//! Presses held back over a selection with work on it, the hint and starting over.

use super::*;

#[test]
fn with_a_drawing_a_press_outside_the_selection_changes_nothing_and_says_so() {
    // A misclick can't lose edits.
    let (mut overlay, _layout) = overlay_with_the_pen();
    draw_a_line(&mut overlay);
    let before = drawing_state(&overlay);
    assert!(!hint_shown(&overlay));
    // A drag that would have started a new selection.
    pointer_drag(&overlay, at(1000, 650), at(1200, 700));
    assert_eq!(drawing_state(&overlay), before);
    assert_eq!(objects(&overlay), 1);
    // It shows: the outline pulses and the hint is beside the pointer.
    assert!(flashing(&overlay));
    let hint = {
        let state = overlay.state.borrow();
        state.session.as_ref().unwrap().hint.clone().unwrap().0
    };
    assert_eq!(hint.text, "Right-click to start over");
    assert!(
        hint.rect.left > 1000 - 400 && hint.rect.top > 650 - 100,
        "{hint:?}"
    );
    // The middle button too.
    overlay.state.borrow_mut().hide_hint();
    overlay.state.borrow_mut().on_middle_down(at(1000, 100));
    assert!(hint_shown(&overlay));
    assert_eq!(drawing_state(&overlay), before);
    // Inside the selection, and on its handles, presses work as before.
    overlay.state.borrow_mut().on_down(at(400, 400));
    assert!(!hint_shown(&overlay));
    overlay.state.borrow_mut().on_move(at(450, 400), true);
    overlay.state.borrow_mut().on_up(at(450, 400));
    assert_eq!(objects(&overlay), 2);
    settle_frames(&mut overlay);
}

#[test]
fn a_right_click_starts_over_and_ctrl_z_right_after_brings_it_all_back() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    draw_a_line(&mut overlay);
    pointer_drag(&overlay, at(300, 400), at(500, 400));
    settle_frames(&mut overlay);
    let before = drawing_state(&overlay);
    assert_eq!(before.1, 2);
    start_over(&mut overlay, at(100, 650));
    assert_eq!(drawing_state(&overlay), (None, 0, false));
    assert_eq!(selection_and_strip(&overlay).1, None);
    // Ctrl down on its own first, as the keyboard sends it.
    overlay.state.borrow_mut().on_key(VK_CONTROL.0, CTRL);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert_eq!(drawing_state(&overlay), before);
    let region = before.0.clone().unwrap();
    let Region::Rect(r) = region else { panic!() };
    assert_eq!(selection_and_strip(&overlay).1, Some(r));
    // Its history came back too: two more undos empty the drawing.
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert_eq!(drawing_state(&overlay).1, 0);
    assert!(drawing_state(&overlay).0.is_some());
    settle_frames(&mut overlay);
}

#[test]
fn after_a_start_over_and_a_new_selection_ctrl_z_undoes_only_the_new_work() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    draw_a_line(&mut overlay);
    start_over(&mut overlay, at(100, 650));
    // A new selection, with a line of its own.
    pointer_drag(&overlay, at(250, 250), at(700, 550));
    settle_frames(&mut overlay);
    let new = Some(Region::Rect(rect(250, 250, 701, 551)));
    assert_eq!(drawing_state(&overlay), (new.clone(), 0, false));
    draw_a_line(&mut overlay);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert_eq!(drawing_state(&overlay), (new.clone(), 0, false));
    // Nothing more to undo: the old selection's drawing stays gone.
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert_eq!(drawing_state(&overlay), (new, 0, false));
    settle_frames(&mut overlay);
}

/// Starts over with a drawing: the first right-click asks, the second does it.
fn start_over(overlay: &mut Overlay, p: Point) {
    overlay.state.borrow_mut().on_right_down(p);
    overlay.state.borrow_mut().on_right_down(p);
}

#[test]
fn with_a_drawing_it_takes_two_right_clicks_to_start_over() {
    // A lone right-click can't lose the edits.
    let (mut overlay, _layout) = overlay_with_the_pen();
    draw_a_line(&mut overlay);
    let before = drawing_state(&overlay);
    overlay.state.borrow_mut().on_right_down(at(100, 650));
    assert_eq!(drawing_state(&overlay), before);
    // The outline glows, as for a held-back press.
    assert!(flashing(&overlay));
    assert_eq!(
        hint_text(&overlay).as_deref(),
        Some("Right-click again to start over")
    );
    // The second one starts over, still undoable with Ctrl+Z.
    overlay.state.borrow_mut().on_right_down(at(120, 640));
    assert_eq!(drawing_state(&overlay), (None, 0, false));
    assert!(!hint_shown(&overlay));
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert_eq!(drawing_state(&overlay), before);
    // Its time running out lets the first one go: the next right-click asks again.
    overlay.state.borrow_mut().on_right_down(at(100, 650));
    overlay
        .state
        .borrow_mut()
        .expire_hint(Instant::now() + HINT_SHOWS);
    overlay.state.borrow_mut().on_right_down(at(100, 650));
    assert_eq!(drawing_state(&overlay), before);
    assert!(hint_shown(&overlay));
    // So does any other input in between: a key, a press.
    overlay.state.borrow_mut().on_key(VK_TAB.0, NO_MODS);
    overlay.state.borrow_mut().on_right_down(at(100, 650));
    assert_eq!(drawing_state(&overlay), before);
    overlay.state.borrow_mut().on_down(at(400, 400));
    overlay.state.borrow_mut().on_up(at(400, 400));
    overlay.state.borrow_mut().on_right_down(at(100, 650));
    assert_eq!(drawing_state(&overlay).1, 2);
    // A held-back press's hint asks for a right-click: one then starts over.
    overlay.state.borrow_mut().on_down(at(1000, 650));
    overlay.state.borrow_mut().on_up(at(1000, 650));
    overlay.state.borrow_mut().on_right_down(at(1000, 650));
    assert_eq!(drawing_state(&overlay), (None, 0, false));
    // With nothing drawn, one right-click starts over as before.
    pointer_drag(&overlay, at(250, 250), at(700, 550));
    assert!(drawing_state(&overlay).0.is_some());
    overlay.state.borrow_mut().on_right_down(at(100, 650));
    assert_eq!(drawing_state(&overlay).0, None);
    settle_frames(&mut overlay);
}

fn shape_at(overlay: &Overlay, x: i32, y: i32) -> Option<Shape> {
    overlay.state.borrow().shape_at(Some(at(x, y)))
}

#[test]
fn the_cross_shows_where_a_press_starts_a_selection() {
    // Windows' cross as Snipping Tool's.
    let bounds = rect(0, 0, 1280, 720);
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    show_grey(&mut overlay, &layout, Mode::Rectangle, true);
    settle_frames(&mut overlay);
    // Nothing selected: the cross everywhere but on the capture bar.
    assert_eq!(shape_at(&overlay, 600, 400), Some(Shape::Cross));
    let bar = bar_point(&overlay, ControlId::Close);
    assert_eq!(shape_at(&overlay, bar.x, bar.y), Some(Shape::Arrow));
    for (mode, shape) in [
        (Mode::Freeform, Shape::Cross),
        (Mode::Window, Shape::Cross),
        (Mode::FullScreen, Shape::Arrow),
    ] {
        {
            let mut state = overlay.state.borrow_mut();
            let s = state.session.as_mut().unwrap();
            let _ = s.selection.set_mode(mode);
        }
        assert_eq!(shape_at(&overlay, 600, 400), Some(shape), "{mode:?}");
    }
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
}

#[test]
fn right_click_cancels_only_the_resize_of_a_selection_with_ink() {
    let (mut overlay, _layout) = overlay_with_the_pen();
    draw_a_line(&mut overlay);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'W'), CTRL));
    let before = drawing_state(&overlay);
    let Some(Region::Rect(r)) = before.0 else {
        panic!()
    };
    let revision = || {
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .markup
            .doc
            .revision()
    };
    let ink = revision();
    for (start, end) in [
        (
            at(r.right - 1, r.bottom - 1),
            at(r.right + 49, r.bottom + 49),
        ),
        (at(r.left, 400), at(r.left + 130, 400)),
    ] {
        overlay.state.borrow_mut().on_down(start);
        overlay.state.borrow_mut().on_move(end, true);
        assert_ne!(drawing_state(&overlay).0, before.0);
        overlay.state.borrow_mut().on_right_down(end);
        assert_eq!(drawing_state(&overlay), before);
        assert_eq!(revision(), ink);
        assert!(!hint_shown(&overlay));
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(s.press.is_none());
        assert!(s.selection.adjusting().is_none());
        drop(state);
        overlay.state.borrow_mut().on_move(end, true);
        overlay.state.borrow_mut().on_up(end);
        assert_eq!(drawing_state(&overlay), before);
        assert_eq!(revision(), ink);
        assert!(overlay.is_open());
    }
    assert!(overlay.take_result().is_none());
    // Undo still reaches the stroke. Cancelling the resize added no history.
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert_eq!(objects(&overlay), 0);
    assert_eq!(drawing_state(&overlay).0, before.0);
    settle_frames(&mut overlay);
}

#[test]
fn with_a_drawing_a_body_drag_moves_nothing_but_the_corners_still_resize() {
    // Once something is drawn,
    // the selection no longer moves (the drawing would leave the frame).
    let (mut overlay, _layout) = overlay_with_the_pen();
    draw_a_line(&mut overlay);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'W'), CTRL));
    // Select on empty space inside: the arrow, not the move pointer.
    assert_eq!(shape_at(&overlay, 400, 450), Some(Shape::Arrow));
    let before = drawing_state(&overlay);
    pointer_drag(&overlay, at(400, 450), at(500, 500));
    assert_eq!(drawing_state(&overlay), before);
    assert!(hint_shown(&overlay));
    assert!(flashing(&overlay));
    // A corner still resizes.
    overlay.state.borrow_mut().hide_hint();
    let Some(Region::Rect(r)) = before.0 else {
        panic!()
    };
    overlay
        .state
        .borrow_mut()
        .on_down(at(r.right - 1, r.bottom - 1));
    overlay
        .state
        .borrow_mut()
        .on_move(at(r.right + 49, r.bottom + 49), true);
    overlay
        .state
        .borrow_mut()
        .on_up(at(r.right + 49, r.bottom + 49));
    assert_eq!(
        drawing_state(&overlay).0,
        Some(Region::Rect(rect(
            r.left,
            r.top,
            r.right + 50,
            r.bottom + 50
        )))
    );
    assert!(!hint_shown(&overlay));
    settle_frames(&mut overlay);
}

#[test]
fn a_shape_still_being_dragged_goes_out_with_ctrl_c() {
    // Ctrl+C mid-drag finishes the shape where the pointer is,
    // as one undo step, and the copy holds it.
    let (mut overlay, _layout) = overlay_with_the_pen();
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'U'), CTRL));
    overlay.state.borrow_mut().on_down(at(300, 300));
    overlay.state.borrow_mut().on_move(at(500, 450), true);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    let result = overlay.take_result().map(|(r, _)| r);
    let Some(OverlayResult::Copy(_, Some(doc))) = &result else {
        panic!("{result:?}");
    };
    let objects: Vec<&snip_draw::Object> = doc.objects().map(|(_, o)| o).collect();
    assert!(
        matches!(
            objects[..],
            [snip_draw::Object::Blur(b)] if b.rect.right > 499.0 && b.rect.bottom > 449.0
        ),
        "{objects:?}"
    );
    assert!(doc.can_undo());
    settle_frames(&mut overlay);
}

#[test]
fn pointer_hint_on_another_dpi_monitor_matches_paint_scale_live_and_leaving() {
    let monitor = |id, bounds, scale_percent| Monitor {
        id: MonitorId(id),
        bounds,
        scale_percent,
        hdr: false,
    };
    let second = rect(1280, 0, 2560, 720);
    for (bar_scale, pointer_scale) in [(200, 100), (100, 200)] {
        let layout = Layout::new(vec![
            monitor(1, rect(0, 0, 1280, 720), bar_scale),
            monitor(2, second, pointer_scale),
        ])
        .unwrap();
        let (mut overlay, layout) = hidden_overlay_on(layout, true);
        overlay.state.borrow_mut().pointer_now = || Some(at(400, 300));
        show_grey(&mut overlay, &layout, Mode::Rectangle, true);
        settle_frames(&mut overlay);

        let target = at(1600, 300);
        let mut state = overlay.state.borrow_mut();
        let scale = state.session.as_ref().unwrap().bar.scale_percent;
        assert_eq!(scale, bar_scale);
        assert!(state.show_hint(START_OVER_HINT.into(), target, HINT_SHOWS));
        let text_px = state.hint_width(START_OVER_HINT, None, scale);
        let expected =
            snip_render::hint_beside(START_OVER_HINT, text_px, target, second, scale).rect;
        let s = state.session.as_ref().unwrap();
        assert_eq!(
            s.hint.as_ref().unwrap().0.rect,
            expected,
            "live scale {scale}"
        );
        state.expire_hint(Instant::now() + HINT_SHOWS);
        let s = state.session.as_ref().unwrap();
        assert_eq!(
            s.hint_leaving.as_ref().unwrap().rect,
            expected,
            "leaving scale {scale}"
        );
        drop(state);
        settle_frames(&mut overlay);
    }
}
