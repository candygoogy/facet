//! Which closes fade out, and the dim's curves.

use super::super::fade::fade_deadline;
use super::*;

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
        show_grey(&mut overlay, &layout, Mode::Rectangle, true);
        settle_frames(&mut overlay);
        overlay.state.borrow_mut().finish_cancelled();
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
