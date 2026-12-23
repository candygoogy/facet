//! The motion of the opt-in magnetic edges, on the shared motion table: the viewfinder and
//! a dragged edge's glow fade in and out over Fluent's "faster" (as the selection's marks
//! do), the lock-in pulse falls over "fast", and the viewfinder flies to the corner under
//! it on the window line's own [`Spring`]: one motion for a mark that flies to a target.

use std::time::Instant;

use snip_geometry::design::motion as table;
use snip_geometry::{Point, PointF, RectF};
use snip_render::Spring;

/// How long the viewfinder takes to close in and fade in, and to dissolve, in seconds.
pub(super) const HOVER_FADE_IN_S: f32 = table::FASTER_MS as f32 / 1000.0;
pub(super) const HOVER_FADE_OUT_S: f32 = table::FASTER_MS as f32 / 1000.0;
/// How long a dragged edge's glow takes to fade in, and to dissolve, in seconds.
pub(super) const DRAG_FADE_IN_S: f32 = table::FASTER_MS as f32 / 1000.0;
pub(super) const DRAG_FADE_OUT_S: f32 = table::FASTER_MS as f32 / 1000.0;
/// How long the lock-in pulse takes to fall away (quadratically), in milliseconds.
pub(super) const SNAP_PULSE_MS: f32 = table::FAST_MS as f32;

/// The viewfinder's flight, each axis on the window line's own [`Spring`]: under way on the
/// first frame, the same path at any frame rate, never past its target and stopping on it
/// at a steady pace, with no late last pixel.
#[derive(Debug, Clone, Copy)]
pub(super) struct Flight {
    x: Spring,
    y: Spring,
}

impl Flight {
    /// At rest at `at` from `now`.
    pub(super) fn new(at: Point, now: Instant) -> Flight {
        Flight {
            x: resting(at.x, now),
            y: resting(at.y, now),
        }
    }

    /// Its target is `to` from `now`: a `locked` axis (across, down) flies there from where
    /// it is and with the speed it has, one that is not is there at once.
    pub(super) fn aim(&mut self, to: Point, locked: (bool, bool), now: Instant) {
        for (axis, to, locked) in [
            (&mut self.x, to.x, locked.0),
            (&mut self.y, to.y, locked.1),
        ] {
            if !locked {
                *axis = resting(to, now);
            } else if axis.target() != on_axis(to) {
                axis.retarget(on_axis(to), now);
            }
        }
    }

    /// Where it is at `now`.
    pub(super) fn at(&self, now: Instant) -> PointF {
        PointF {
            x: self.x.at(now).left,
            y: self.y.at(now).left,
        }
    }

    /// Whether both axes are in place by `now`.
    pub(super) fn landed(&self, now: Instant) -> bool {
        self.x.seated(now) && self.y.seated(now)
    }
}

fn resting(at: i32, now: Instant) -> Spring {
    Spring::new(table::SPRING_PER_S, on_axis(at), now)
}

/// A place along one axis as the rectangle a [`Spring`] moves: its four edges alike.
fn on_axis(at: i32) -> RectF {
    let at = at as f32;
    RectF {
        left: at,
        top: at,
        right: at,
        bottom: at,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// The magnetic edges read the motion table: 83 ms fades, a 167 ms pulse.
    #[test]
    fn the_magnetic_edges_read_the_motion_table() {
        for s in [
            HOVER_FADE_IN_S,
            HOVER_FADE_OUT_S,
            DRAG_FADE_IN_S,
            DRAG_FADE_OUT_S,
        ] {
            assert!((s - 0.083).abs() < 1e-6, "{s}");
        }
        assert_eq!(SNAP_PULSE_MS, 167.0);
    }

    /// The viewfinder flies on the window line's spring: frame by frame at 60 and 240 Hz it
    /// is where that line's edge is, under way on its first frame, never back or past its
    /// target, 95 % of a 100-pixel way by 85 ms (the table's word for the spring), and in
    /// place with its last steps on whole pixels at most 2 refreshes apart. A turn goes on
    /// from where it is; an axis that is not locked is on its target.
    #[test]
    fn the_viewfinder_flies_on_the_window_line_s_spring() {
        let at = |x, y| Point { x, y };
        for hz in [60_u32, 240] {
            let t0 = Instant::now();
            let frame = |n: u32| t0 + Duration::from_secs_f64(f64::from(n) / f64::from(hz));
            let mut f = Flight::new(at(0, 0), t0);
            f.aim(at(100, 7), (true, false), t0);
            let mut line = Spring::new(table::SPRING_PER_S, on_axis(0), t0);
            line.retarget(on_axis(100), t0);
            let (mut last, mut steps) = (0.0_f32, Vec::new());
            for n in 1..=hz / 4 {
                let p = f.at(frame(n));
                assert_eq!((p.x, p.y), (line.at(frame(n)).left, 7.0), "{hz} Hz {n}");
                assert!(
                    p.x >= last && p.x <= 100.0,
                    "{hz} Hz {n}: {last} then {}",
                    p.x
                );
                if p.x.round() != last.round() {
                    steps.push(n);
                }
                last = p.x;
            }
            assert_eq!(steps[0], 1, "{hz} Hz: under way at once");
            let late = steps.windows(2).rev().take(2).any(|w| w[1] - w[0] > 2);
            assert!(!late, "{hz} Hz: a late last step: {steps:?}");
            let by_85 = f.at(t0 + Duration::from_millis(85)).x;
            assert!(by_85 >= 95.0, "{hz} Hz: {by_85}");
            assert!(f.landed(frame(hz / 4)) && last == 100.0, "{hz} Hz: {last}");
            // Turned back in flight: from where it is.
            let turn = frame(hz / 30);
            let before = f.at(turn).x;
            f.aim(at(20, 7), (true, false), turn);
            assert!((f.at(turn).x - before).abs() < 1e-3, "{hz} Hz: {before}");
        }
    }
}
