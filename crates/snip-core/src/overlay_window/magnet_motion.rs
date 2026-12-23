//! The motion of the opt-in magnetic edges, on the shared motion table: the viewfinder and
//! a dragged edge's glow fade in and out over Fluent's "faster" (as the selection's marks
//! do), the lock-in pulse falls over "fast", and the viewfinder flies to the corner under
//! it on the spring the window line flies on ([`table::SPRING_PER_S`]): one motion for a
//! mark that flies to a target.

use snip_geometry::design::motion as table;

/// How long the viewfinder takes to close in and fade in, and to dissolve, in seconds.
pub(super) const HOVER_FADE_IN_S: f32 = table::FASTER_MS as f32 / 1000.0;
pub(super) const HOVER_FADE_OUT_S: f32 = table::FASTER_MS as f32 / 1000.0;
/// How long a dragged edge's glow takes to fade in, and to dissolve, in seconds.
pub(super) const DRAG_FADE_IN_S: f32 = table::FASTER_MS as f32 / 1000.0;
pub(super) const DRAG_FADE_OUT_S: f32 = table::FASTER_MS as f32 / 1000.0;
/// How long the lock-in pulse takes to fall away (quadratically), in milliseconds.
pub(super) const SNAP_PULSE_MS: f32 = table::FAST_MS as f32;

/// One step of `dt` seconds of the viewfinder's flight along one axis, from `pos` moving at
/// `vel` (pixels per second) towards `target`: the critically damped spring of
/// [`table::SPRING_PER_S`], worked out exactly, so it takes the same path at any frame
/// rate and never passes its target from rest.
pub(super) fn glide_step(pos: f32, vel: f32, target: f32, dt: f32) -> (f32, f32) {
    let w = table::SPRING_PER_S;
    let d = pos - target;
    let k = vel + w * d;
    let e = (-w * dt).exp();
    (target + (d + k * dt) * e, (vel - w * k * dt) * e)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The magnetic edges read the motion table: 83 ms fades, a 167 ms pulse.
    #[test]
    fn the_magnetic_edges_read_the_motion_table() {
        for s in [HOVER_FADE_IN_S, HOVER_FADE_OUT_S, DRAG_FADE_IN_S, DRAG_FADE_OUT_S] {
            assert!((s - 0.083).abs() < 1e-6, "{s}");
        }
        assert_eq!(SNAP_PULSE_MS, 167.0);
    }

    /// The viewfinder flies on the window line's spring, the same path at 60 and 240 Hz:
    /// never past its target, 95 % of a 100-pixel way by 85 ms, within half a pixel by
    /// 150 ms.
    #[test]
    fn the_viewfinder_flies_on_the_window_line_s_spring() {
        let path = |hz: u32| {
            let dt = 1.0 / hz as f32;
            let (mut x, mut v) = (0.0_f32, 0.0_f32);
            (0..=hz / 4)
                .map(|_| {
                    let at = x;
                    (x, v) = glide_step(x, v, 100.0, dt);
                    at
                })
                .collect::<Vec<f32>>()
        };
        let (slow, fast) = (path(60), path(240));
        for (n, x) in slow.iter().enumerate() {
            assert!((x - fast[n * 4]).abs() < 1e-2, "frame {n}: {x} vs {}", fast[n * 4]);
        }
        assert!(fast.windows(2).all(|w| w[1] >= w[0] && w[1] <= 100.0));
        let at = |ms: f32| fast[(ms * 0.24).round() as usize];
        assert!(at(85.0) >= 95.0, "{}", at(85.0));
        assert!(at(150.0) >= 99.5, "{}", at(150.0));
    }
}
