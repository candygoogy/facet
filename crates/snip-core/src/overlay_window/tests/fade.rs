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
