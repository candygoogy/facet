//! Which closes fade out, and the dim's curves.

use super::*;

/// Only the user's own closes fade out (Esc, Close, Discard, Alt+F4, a confirmed capture),
/// and only with Windows' "Animation effects" on. Save as hides at once for its dialog;
/// Start on the Record side fades only before a countdown; forced and broken closes hide
/// at once.
#[test]
fn which_closes_fade_out() {
    let cancelled = OverlayResult::Cancelled;
    let copy = OverlayResult::Copy(region(), None);
    let save_as = OverlayResult::SaveAs(region(), None);
    let record = OverlayResult::Record(crate::record_flow::RecordSelection::Zone {
        zone: rect(0, 0, 640, 360),
        monitors: vec![rect(0, 0, 1280, 720)],
    });
    let forced = Closing::Forced(CloseReason::DisplayChanged);
    let cases = [
        (Closing::User, &cancelled, true, true),
        (Closing::User, &copy, true, true),
        (Closing::User, &save_as, true, false),
        (forced, &cancelled, true, false),
        (Closing::Broken, &cancelled, true, false),
        (Closing::User, &cancelled, false, false),
        (Closing::User, &copy, false, false),
    ];
    for (how, result, animations, fades) in cases {
        for countdown in [true, false] {
            assert_eq!(
                fades_out(how, result, animations, countdown),
                fades,
                "{how:?} {result:?} animations {animations}"
            );
        }
    }
    // Start on the Record side: only before a countdown.
    assert!(fades_out(Closing::User, &record, true, true));
    assert!(!fades_out(Closing::User, &record, true, false));
    assert!(!fades_out(Closing::User, &record, false, true));
}

#[test]
fn the_dim_rises_on_the_measured_curve() {
    let since = Instant::now();
    let at = |ms| over_opacity(Stage::Entering { since }, since + Duration::from_millis(ms));
    assert_eq!(at(0), 0.0);
    assert!((at(171) - 0.9).abs() < 0.01);
    assert_eq!(at(341), 1.0);
    assert_eq!(over_opacity(Stage::Before, since), 0.0);
    assert_eq!(over_opacity(Stage::Settled, since), 1.0);
    let curve = entrance_curve();
    for ms in [0, 20, 85, 171, 300, 341, 400] {
        let t = Duration::from_millis(ms);
        assert!((curve.at(t.as_secs_f64()) - at(ms)).abs() < 1e-3, "{ms} ms");
    }
}

/// A hidden window keeps the last frame it showed (the last capture's
/// selection box showed as the next overlay appeared). An exit that runs to its end leaves
/// a transparent frame in the marks layer before the windows hide; one that a new capture
/// ends early does not wait for it.
#[test]
fn an_exit_that_runs_to_its_end_clears_the_marks_before_the_windows_hide() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), true);
    let presents = |o: &Overlay| {
        o.state.borrow().windows[0]
            .marks
            .target
            .last_present_count()
    };
    for early in [false, true] {
        let frozen = grey_frozen(&mut overlay, &layout);
        overlay
            .show(frozen, Vec::new(), Mode::Rectangle, true)
            .unwrap();
        settle_frames(&mut overlay);
        overlay.state.borrow_mut().finish(OverlayResult::Cancelled);
        assert!(overlay.is_fading());
        let before = presents(&overlay).unwrap();
        if early {
            overlay.end_exit();
        } else {
            end_fades(&mut overlay);
        }
        assert!(!overlay.is_fading());
        let cleared = u32::from(!early);
        assert_eq!(presents(&overlay), Some(before + cleared), "early: {early}");
    }
}

/// During the entrance a frame an animation needs goes before the messages waiting, unless
/// input waits; not once the dim has risen.
#[test]
fn the_entrance_paints_its_frames_before_the_messages_unless_input_waits() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 640, 360), true);
    let frozen = grey_frozen(&mut overlay, &layout);
    overlay
        .show(frozen, Vec::new(), Mode::Rectangle, true)
        .unwrap();
    assert!(matches!(stage(&overlay), Some(Stage::Entering { .. })));
    // Nothing moves: no frame to put first.
    assert!(!overlay.entrance_paints_first());
    let stale = |o: &mut Overlay| o.state.borrow_mut().windows[0].stale = true;
    stale(&mut overlay);
    assert!(overlay.entrance_paints_first());
    overlay.state.borrow_mut().input_waiting = || true;
    assert!(!overlay.entrance_paints_first());
    overlay.state.borrow_mut().input_waiting = || false;
    end_fades(&mut overlay);
    stale(&mut overlay);
    assert!(!overlay.entrance_paints_first());
}

/// The entrance's frames (here a highlight coming in under the pointer) are counted with
/// what made up their gaps: the one after the frame that started the fade on its own, and
/// what the thread did meanwhile is watched only until the entrance is over.
#[test]
fn the_entrance_counts_its_gaps_and_watches_the_thread_only_meanwhile() {
    let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
    // The marks draw the highlight frame by frame, so there are frames to count.
    overlay.state.borrow_mut().entrance_compositor = false;
    let frozen = grey_frozen(&mut overlay, &layout);
    let window = WindowInfo {
        id: 1,
        bounds: rect(100, 100, 700, 500),
        title: "window".to_owned(),
    };
    overlay
        .show(frozen, vec![window], Mode::Window, true)
        .unwrap();
    assert!(crate::turn_watch::on());
    overlay.state.borrow_mut().on_move(at(300, 300), false);
    let counted = |o: &Overlay| {
        let state = o.state.borrow();
        let pacing = state.session.as_ref().and_then(|s| s.pacing.as_ref());
        pacing.and_then(FadeFrames::summary).map_or(0, |s| s.frames)
    };
    assert!(run_until(&mut overlay, Duration::from_millis(250), |o| {
        counted(o) >= 3
    }));
    {
        let state = overlay.state.borrow();
        let pacing = state.session.as_ref().unwrap().pacing.as_ref().unwrap();
        let first = pacing.first_gap().unwrap();
        assert_eq!(first.index, 1);
        assert!(first.since_show.is_some_and(|d| d >= first.gap.gap));
        let worst = pacing.worst_gap().unwrap();
        assert!(worst.index >= 2);
        assert_eq!(Some(worst.gap.gap), pacing.summary().map(|s| s.longest_gap));
    }
    end_fades(&mut overlay);
    assert!(!crate::turn_watch::on());
}

/// A highlight coming in under a still pointer is the compositor's
/// ([`ENTRANCE_COMPOSITOR_VAR`]): one frame puts it on the highlight layer, then no frame is
/// asked for while it fades and closes in; leaving the window hands the line back to the
/// marks, and the layer shows nothing. Without the switch the marks draw it frame by frame.
#[test]
fn a_highlight_coming_in_under_a_still_pointer_asks_for_no_frames() {
    let window = rect(100, 100, 700, 500);
    for compositor in [true, false] {
        let (mut overlay, layout) = hidden_overlay(rect(0, 0, 1280, 720), true);
        overlay.state.borrow_mut().entrance_compositor = compositor;
        let frozen = grey_frozen(&mut overlay, &layout);
        let info = WindowInfo {
            id: 1,
            bounds: window,
            title: "window".to_owned(),
        };
        overlay
            .show(frozen, vec![info], Mode::Window, true)
            .unwrap();
        overlay.state.borrow_mut().on_move(at(300, 300), false);
        let shown = |o: &Overlay| o.state.borrow().windows[0].highlight_shown.map(|(r, _)| r);
        if compositor {
            assert!(run_until(&mut overlay, Duration::from_millis(100), |o| {
                shown(o) == Some(window)
            }));
            assert!(overlay.frame_waits().is_none(), "frames asked for");
            overlay.state.borrow_mut().on_move(at(1000, 600), false);
            assert!(run_until(&mut overlay, Duration::from_millis(100), |o| {
                shown(o).is_none()
            }));
        } else {
            turn(&mut overlay);
            assert_eq!(shown(&overlay), None);
            assert!(overlay.frame_waits().is_some());
        }
    }
}
