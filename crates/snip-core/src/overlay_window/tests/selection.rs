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
    overlay.state.borrow_mut().finish_cancelled();
    assert!(run_until(&mut overlay, Duration::from_millis(200), |o| {
        o.state.borrow().windows[0].fade.is_some()
    }));
    assert_eq!(paints(&overlay), before_exit);
    assert!(matches!(
        overlay.state.borrow().windows[0].stack.marks_set(),
        MarksSet::Fading { to: 0.0, .. }
    ));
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
    // The picture and the marks once each (a picture surface before the windows would
    // show, the rest once they do), the dim at once with no fade.
    assert_eq!(paints(&overlay), 2);
    assert_eq!(stage(&overlay), Some(Stage::Settled));
    assert!(overlay.state.borrow().windows[0].fade.is_none());
    assert!(overlay.frame_waits().is_none());
    // Closing hides at once.
    overlay.state.borrow_mut().finish_cancelled();
    assert!(!overlay.is_fading());
    assert_eq!(paints(&overlay), 2);
}

#[test]
fn magnetic_edges_off_by_default_does_not_snap() {
    let bounds = rect(0, 0, 1280, 720);
    let win = WindowInfo {
        id: 1,
        bounds: rect(200, 200, 500, 400),
        title: "Target".into(),
    };

    // Off by default: dragging 3 px inside the window border does not snap and triggers no readback.
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![win.clone()], Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(496, 396), true);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert!(matches!(s.magnetic.pixels, MagneticPixels::Idle));
        assert!(s.magnetic.guides.is_none());
        assert_eq!(s.selection.dragging_rect(), Some(rect(200, 200, 497, 397)));
    }
    overlay.state.borrow_mut().on_up(at(496, 396));
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(rect(200, 200, 497, 397)))
    );

    // Turned on: dragging within 6 DIP snaps to the window border and shows guides until release.
    let (mut magnetic, layout) = hidden_overlay(bounds, false);
    magnetic.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut magnetic, &layout);
    magnetic
        .show(frozen, vec![win], Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut magnetic);
    // Lazy read-back: nothing read before the first drag starts.
    assert!(matches!(
        magnetic
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .pixels,
        MagneticPixels::Idle
    ));
    magnetic.state.borrow_mut().on_down(at(200, 200));
    magnetic.state.borrow_mut().on_move(at(496, 396), true);
    {
        let state = magnetic.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.selection.dragging_rect(), Some(rect(200, 200, 500, 400)));
        assert_eq!(
            s.magnetic.guides,
            Some(SnapGuides {
                corner: at(499, 399),
                anchor: at(200, 200),
                x: Some(499),
                y: Some(399),
                pulse: 0,
                fade: 255,
                pos_qpx: None,
                dir: [0, 0],
                tether: None,
            })
        );
    }
    magnetic.state.borrow_mut().on_up(at(496, 396));
    assert_eq!(
        selection_and_strip(&magnetic).0,
        Some(Region::Rect(rect(200, 200, 500, 400)))
    );
    assert!(
        magnetic
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_none()
    );
}

#[test]
fn magnetic_edges_bypassed_while_ctrl_held() {
    let bounds = rect(0, 0, 1280, 720);
    let win = WindowInfo {
        id: 1,
        bounds: rect(200, 200, 500, 400),
        title: "Target".into(),
    };
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![win], Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);

    CTRL_HELD.set(true);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(496, 396), true);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.selection.dragging_rect(), Some(rect(200, 200, 497, 397)));
        assert!(s.magnetic.guides.is_none());
    }
    overlay.state.borrow_mut().on_up(at(496, 396));
    CTRL_HELD.set(false);
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(rect(200, 200, 497, 397)))
    );
}

#[test]
fn magnetic_edges_bypassed_after_arrow_nudge_until_mouse_moves_3_dip() {
    thread_local! {
        static NUDGE_PTR: Cell<Option<Point>> = const { Cell::new(None) };
    }
    let bounds = rect(0, 0, 1280, 720);
    let win = WindowInfo {
        id: 1,
        bounds: rect(200, 200, 500, 400),
        title: "Target".into(),
    };
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![win], Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().pointer_now = || NUDGE_PTR.get();

    // Start dragging near the window's bottom-right edge: snaps to (499, 399).
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(496, 396), true);
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .dragging_rect(),
        Some(rect(200, 200, 500, 400))
    );

    // Arrow nudge left by 1 px from (496, 396) -> (495, 396): suppresses snapping and clears guides.
    NUDGE_PTR.set(Some(at(496, 396)));
    assert!(overlay.state.borrow_mut().on_key(VK_LEFT.0, NO_MODS));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_none()
    );
    // Windows delivers the move to (495, 396): must not snap back to (499, 399).
    overlay.state.borrow_mut().on_move(at(495, 396), true);
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .dragging_rect(),
        Some(rect(200, 200, 496, 397))
    );
    // A small mouse move of 2 DIP (< 3 DIP) stays unsnapped.
    overlay.state.borrow_mut().on_move(at(497, 396), true);
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .dragging_rect(),
        Some(rect(200, 200, 498, 397))
    );
    // Moving 3 DIP from (495, 396) to (498, 396) re-engages snapping -> lands on (499, 399).
    overlay.state.borrow_mut().on_move(at(498, 396), true);
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .dragging_rect(),
        Some(rect(200, 200, 500, 400))
    );
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_some()
    );
    // Nudge again and release while still suppressed: release keeps the exact nudged corner.
    NUDGE_PTR.set(Some(at(498, 396)));
    assert!(overlay.state.borrow_mut().on_key(VK_LEFT.0, NO_MODS));
    overlay.state.borrow_mut().on_move(at(497, 396), true);
    overlay.state.borrow_mut().on_up(at(497, 396));
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(rect(200, 200, 498, 397)))
    );
}

#[test]
fn magnetic_edges_ctrl_mid_drag_immediately_unsnaps_and_resnaps() {
    let bounds = rect(0, 0, 1280, 720);
    let win = WindowInfo {
        id: 1,
        bounds: rect(200, 200, 500, 400),
        title: "Target".into(),
    };
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![win], Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);

    // Drag near window border and settle past the 32 ms speed window so speed is slow:
    // snaps to (499, 399) with guides visible.
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_move(at(496, 396), true);
    std::thread::sleep(Duration::from_millis(40));
    overlay.state.borrow_mut().on_move(at(496, 396), true);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.selection.dragging_rect(), Some(rect(200, 200, 500, 400)));
        assert!(s.magnetic.guides.is_some());
    }

    // Pressing Ctrl mid-drag without moving the mouse immediately unsnaps to raw (496, 396).
    CTRL_HELD.set(true);
    overlay.state.borrow_mut().on_ctrl(true);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.selection.dragging_rect(), Some(rect(200, 200, 497, 397)));
        assert!(s.magnetic.guides.is_none());
    }

    // Releasing Ctrl mid-drag without moving the mouse immediately re-snaps to (499, 399).
    CTRL_HELD.set(false);
    overlay.state.borrow_mut().on_ctrl(false);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.selection.dragging_rect(), Some(rect(200, 200, 500, 400)));
        assert!(s.magnetic.guides.is_some());
    }
    overlay.state.borrow_mut().on_up(at(496, 396));
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(rect(200, 200, 500, 400)))
    );
}

/// Recheck bypasses speed sampling while retaining the real guide hysteresis.
#[test]
fn magnetic_replay_matches_both_axes_through_anchor_crossing() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), false);
    overlay.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay.show(frozen, vec![], Mode::Rectangle, true).unwrap();
    settle_frames(&mut overlay);
    let mut state = overlay.state.borrow_mut();
    let mut replay = |both| {
        let mut frames = Vec::new();
        let mut samples = 0;
        for start in [
            None,
            Some(at(400, 200)),
            Some(at(400, 400)),
            Some(at(300, 300)),
            Some(at(500, 300)),
            Some(at(300, 200)),
            Some(at(300, 400)),
            Some(at(500, 200)),
            Some(at(500, 400)),
        ] {
            let s = state.session.as_mut().unwrap();
            s.selection = Selection::new(Mode::Rectangle, layout.clone(), vec![], 6);
            s.magnetic = MagneticState {
                search_both: both,
                window_rects: vec![rect(300, 200, 500, 400)],
                ..Default::default()
            };
            let _ = s.selection.on_pointer(Pointer::Down(at(300, 200)));
            if let Some(p) = start {
                let _ = s.selection.on_pointer(Pointer::Up(at(499, 399)));
                let _ = s.selection.on_pointer(Pointer::Down(p));
                assert!(s.selection.adjusting().is_some_and(|h| h != Handle::Body));
            }
            for raw in [
                at(302, 202),
                at(305, 205),
                at(497, 397),
                at(491, 393),
                at(469, 373),
                at(301, 201),
                at(275, 175),
                at(520, 420),
                at(502, 401),
                at(494, 390),
            ] {
                let (p, changed) = state.magnetic_snap_point(raw, SnapTrigger::Recheck);
                let s = state.session.as_mut().unwrap();
                let _ = s.selection.on_pointer(Pointer::Move(p));
                frames.push((p, changed, s.magnetic.guides));
            }
            let (p, changed) = state.magnetic_snap_point(at(497, 397), SnapTrigger::Release);
            let s = state.session.as_ref().unwrap();
            assert!(s.magnetic.guides.is_none());
            frames.push((p, changed, s.magnetic.guides));
            samples += s.magnetic.samples.get();
        }
        (frames, samples)
    };
    let (reference, all) = replay(true);
    let (actual, used) = replay(false);
    assert_eq!(actual, reference);
    assert!(actual.iter().any(|frame| frame.2.is_some()));
    assert!(used * 100 < all * 99, "{used} vs {all}");
}

#[test]
fn magnetic_edges_never_snaps_valid_drag_below_min_drag_px() {
    let bounds = rect(0, 0, 1280, 720);
    // Window left edge at x = 202 (only 2 px from anchor x = 200, within 6 px reach of x = 205).
    let win = WindowInfo {
        id: 1,
        bounds: rect(202, 202, 500, 400),
        title: "NearAnchor".into(),
    };
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![win], Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);

    // Hold Ctrl on mouse-down so the anchor stays unsnapped at (200, 200), then release Ctrl
    // before dragging so only the moving-corner snap filter is exercised.
    overlay.state.borrow_mut().on_ctrl(true);
    overlay.state.borrow_mut().on_down(at(200, 200));
    overlay.state.borrow_mut().on_ctrl(false);
    overlay.state.borrow_mut().on_move(at(205, 205), true);
    overlay.state.borrow_mut().on_up(at(205, 205));
    // Must stay a valid selection (>= MIN_DRAG_PX) rather than collapsing to (202, 202) and cancelling.
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(rect(200, 200, 206, 206)))
    );
}

#[test]
fn magnetic_edges_snaps_start_corner_on_hover_and_mouse_down() {
    let bounds = rect(0, 0, 1280, 720);
    let win = WindowInfo {
        id: 1,
        bounds: rect(100, 120, 500, 400),
        title: "Card".into(),
    };
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![win], Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);

    // Track one-shot corner detent calls so we verify it pulls ONCE and never fights away.
    thread_local! {
        static DETENTS: std::cell::RefCell<Vec<Point>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    DETENTS.with(|d| d.borrow_mut().clear());
    overlay.state.borrow_mut().move_cursor = |p| DETENTS.with(|d| d.borrow_mut().push(p));

    // Hovering near top-left corner locks the L-corner viewfinder onto (100, 120) oriented
    // into (+1, +1), fires the one-shot detent onto (100, 120), and keeps native Cross.
    overlay.state.borrow_mut().on_move(at(103, 123), false);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(
            s.magnetic.guides,
            Some(SnapGuides {
                corner: at(100, 120),
                anchor: at(100, 120),
                x: Some(100),
                y: Some(120),
                pulse: 0,
                fade: 255,
                pos_qpx: None,
                dir: [1, 1],
                tether: None,
            })
        );
        assert_eq!(state.shape_at(Some(at(103, 123))), Some(Shape::Cross));
    }
    assert_eq!(DETENTS.with(|d| d.borrow().clone()), vec![at(100, 120)]);

    // Moving slowly 2 px off the corner does NOT fire a second detent (zero fighting), and
    // drifting 6 px away (past 5 px acquire, within 7 px release) stays logically locked;
    // pushing 9 px away breaks free cleanly.
    std::thread::sleep(Duration::from_millis(35));
    overlay.state.borrow_mut().on_move(at(102, 122), false);
    assert_eq!(DETENTS.with(|d| d.borrow().len()), 1);
    std::thread::sleep(Duration::from_millis(35));
    overlay.state.borrow_mut().on_move(at(106, 126), false);
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .map(|g| g.corner),
        Some(at(100, 120))
    );
    overlay.state.borrow_mut().on_move(at(109, 129), false);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_none()
    );
    assert_eq!(
        overlay.state.borrow().shape_at(Some(at(109, 129))),
        Some(Shape::Cross)
    );

    // Re-lock near (100, 120), then verify Ctrl immediately releases and restores the lock.
    overlay.state.borrow_mut().on_move(at(103, 123), false);
    overlay.state.borrow_mut().on_ctrl(true);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_none()
    );
    overlay.state.borrow_mut().on_ctrl(false);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_some()
    );

    // Even if the hand shifts 6 px inside the sticky zone right on mouse-down, clicking
    // locks the anchor directly onto (100, 120) and dragging near (499, 399) captures the
    // exact window rectangle in one pass.
    overlay.state.borrow_mut().on_down(at(106, 126));
    overlay.state.borrow_mut().on_move(at(496, 396), true);
    overlay.state.borrow_mut().on_up(at(496, 396));
    assert_eq!(
        selection_and_strip(&overlay).0,
        Some(Region::Rect(rect(100, 120, 500, 400)))
    );
}

#[test]
fn magnetic_edges_clears_on_picker_mode_switch_and_holds_back() {
    let bounds = rect(0, 0, 1280, 720);
    let win = WindowInfo {
        id: 1,
        bounds: rect(100, 120, 500, 400),
        title: "Card".into(),
    };
    let (mut overlay, layout) = hidden_overlay(bounds, false);
    overlay.set_magnetic_edges(true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, vec![win], Mode::Rectangle, true)
        .unwrap();
    settle_frames(&mut overlay);

    thread_local! {
        static DETENTS: std::cell::RefCell<Vec<Point>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    DETENTS.with(|d| d.borrow_mut().clear());
    overlay.state.borrow_mut().move_cursor = |p| DETENTS.with(|d| d.borrow_mut().push(p));

    // Lock start-corner guides, then open Color Picker: guides clear and Ctrl toggle does
    // not restore them or fire detents over the picker.
    overlay.state.borrow_mut().on_move(at(103, 123), false);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_some()
    );
    let detents_before_picker = DETENTS.with(|d| d.borrow().len());
    overlay.state.borrow_mut().open_picker();
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_none()
    );
    overlay.state.borrow_mut().on_ctrl(true);
    overlay.state.borrow_mut().on_ctrl(false);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_none()
    );
    assert_eq!(DETENTS.with(|d| d.borrow().len()), detents_before_picker);
    overlay.state.borrow_mut().close_picker();

    // Switching away from Rectangle mode clears any visible start-corner guides. The detent
    // put the pointer on the corner (the recorder stands in for `move_cursor`), so the hover
    // resumes there: a move back to (103, 123) would be timed from the detent across the
    // picker's few milliseconds and read as a fast sweep about half the time.
    assert_eq!(
        DETENTS.with(|d| d.borrow().last().copied()),
        Some(at(100, 120))
    );
    overlay.state.borrow_mut().on_move(at(100, 120), false);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_some()
    );
    overlay.state.borrow_mut().activate(ControlId::ModeFreeform);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_none()
    );
    overlay
        .state
        .borrow_mut()
        .activate(ControlId::ModeRectangle);

    // Mismatched move after a detent clears `synthetic_move` instead of leaving it stuck.
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        s.magnetic.synthetic_move = Some(at(100, 120));
    }
    overlay.state.borrow_mut().on_move(at(700, 500), false);
    assert_eq!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .synthetic_move,
        None
    );

    // Draw inside a Quick markup selection so outside clicks are held back (`holds_back`):
    // hovering an outside window corner and toggling Ctrl must not show guides or detent.
    overlay.state.borrow_mut().on_down(at(600, 200));
    overlay.state.borrow_mut().on_move(at(900, 500), true);
    overlay.state.borrow_mut().on_up(at(900, 500));
    settle_frames(&mut overlay);
    let pen_btn = toolbar_button(&overlay, ControlId::Pen);
    click_at(&mut overlay, pen_btn);
    overlay.state.borrow_mut().on_down(at(650, 250));
    overlay.state.borrow_mut().on_move(at(750, 350), true);
    overlay.state.borrow_mut().on_up(at(750, 350));
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .markup
            .has_drawing()
    );

    DETENTS.with(|d| d.borrow_mut().clear());
    overlay.state.borrow_mut().on_move(at(103, 123), false);
    overlay.state.borrow_mut().on_ctrl(true);
    overlay.state.borrow_mut().on_ctrl(false);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .magnetic
            .guides
            .is_none(),
        "protected selection must not show magnetic hover guides outside it"
    );
    assert!(
        DETENTS.with(|d| d.borrow().is_empty()),
        "protected selection must not fire magnetic corner detent outside it"
    );
}
