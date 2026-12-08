//! When a repainted window presents its frame.

use super::*;

/// When a repainted window presents: its first frame after showing at once, without
/// taking the signal; not paced, at once; the signal already taken with no frame since, at
/// once (it will not come again); during a drag, never by input on a paced window that has
/// shown a frame (the loop's wait takes the signal), nor are the statistics asked;
/// otherwise when the display can take a frame (the signal is there), or when the
/// statistics say the display has shown the last frame without a signal (a highlight
/// change presents now). The second item: which of `ready` and `displayed` were asked.
#[test]
fn when_a_repainted_window_presents() {
    // (shown, paced, frame_driven, taken, ready, displayed)
    let cases = [
        ((false, true, false, false, false, false), Go::First, ""),
        ((false, true, true, false, false, false), Go::First, ""),
        ((true, false, false, false, false, false), Go::Unpaced, ""),
        ((true, false, true, false, false, false), Go::Unpaced, ""),
        ((true, true, false, true, false, false), Go::Taken, ""),
        ((true, true, true, true, false, false), Go::Taken, ""),
        ((true, true, true, false, true, true), Go::Wait, ""),
        ((true, true, false, false, true, false), Go::Ready, "r"),
        ((true, true, false, false, true, true), Go::Ready, "r"),
        ((true, true, false, false, false, true), Go::Shown, "rd"),
        ((true, true, false, false, false, false), Go::Wait, "rd"),
    ];
    for ((shown, paced, frame_driven, taken, ready, displayed), go, asked) in cases {
        assert_eq!(
            decide(shown, paced, frame_driven, taken, ready, displayed),
            (go, asked.to_owned()),
            "{:?}",
            (shown, paced, frame_driven, taken, ready, displayed)
        );
    }
}

#[test]
fn the_exit_fades_the_dim_from_where_it_got_to() {
    let exit = |from: f32, t: Duration| exit_curve(from).at(t.as_secs_f64());
    assert_eq!(exit(1.0, Duration::ZERO), 1.0);
    // As Snipping Tool's: 90 % of the way out 171 ms in.
    let k = exit(1.0, Duration::from_millis(171));
    assert!((k - 0.1).abs() < 0.02, "{k}");
    assert!(exit(1.0, EXIT_TIME - Duration::from_millis(1)) > 0.0);
    assert_eq!(exit(1.0, EXIT_TIME), 0.0);
    // Closed while the dim was still rising: it fades from there.
    let from = 0.2 / snip_render::DIM_DARK_CENTER;
    assert!((exit(from, Duration::ZERO) - from).abs() < 1e-6);
    assert!(exit(from, EXIT_TIME / 2) < from);
    assert_eq!(exit(from, EXIT_TIME), 0.0);
}
