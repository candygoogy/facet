//! Turning shapes: rectangles and ovals carry an angle, lines
//! and arrows turn their ends about their middle. Angles are radians, clockwise on screen
//! (picture y grows downwards).

use std::f32::consts::{PI, TAU};

use snip_geometry::PointF;

use crate::object::{Shape, ShapeKind};

/// How far the rotation handle stands off a shape's outline, in DIPs: above the middle of
/// its top edge, in the shape's own turned frame. TODO(F8 observe): Snipping Tool's.
pub const ROTATION_HANDLE_DIP: f32 = 20.0;

/// How far from the rotation handle's centre a press still takes it, in DIPs, on top of
/// the tools' [`crate::HIT_TOLERANCE`]: about the painted handle's radius.
pub const ROTATION_HANDLE_REACH_DIP: f32 = 6.0;

/// The step Shift snaps a rotation to: 15°.
pub const ROTATION_SNAP: f32 = PI / 12.0;

/// `p` turned by `angle` about `centre`.
pub fn rotate_about(p: PointF, centre: PointF, angle: f32) -> PointF {
    let (sin, cos) = angle.sin_cos();
    let (dx, dy) = (p.x - centre.x, p.y - centre.y);
    PointF {
        x: centre.x + dx * cos - dy * sin,
        y: centre.y + dx * sin + dy * cos,
    }
}

/// `angle` brought into -π..π.
pub(crate) fn normalised(angle: f32) -> f32 {
    angle - TAU * ((angle + PI) / TAU).floor()
}

/// `angle` to the nearest multiple of [`ROTATION_SNAP`].
pub(crate) fn snapped(angle: f32) -> f32 {
    (angle / ROTATION_SNAP).round() * ROTATION_SNAP
}

/// The direction of `v` as an angle clockwise from straight up.
pub(crate) fn bearing(v: PointF) -> f32 {
    v.x.atan2(-v.y)
}

impl Shape {
    /// Whether the shape turns by its angle (a rectangle or an oval), rather than by its
    /// ends.
    pub fn carries_angle(&self) -> bool {
        matches!(self.kind, ShapeKind::Rectangle | ShapeKind::Oval)
    }

    /// The middle of `a`-`b`: what the shape turns about.
    pub fn centre(&self) -> PointF {
        PointF {
            x: (self.a.x + self.b.x) / 2.0,
            y: (self.a.y + self.b.y) / 2.0,
        }
    }

    /// The shape turned by `by` more: a rectangle's or oval's angle grows, a line's or
    /// arrow's ends turn about their middle.
    pub fn turned(&self, by: f32) -> Shape {
        if self.carries_angle() {
            Shape {
                angle: normalised(self.angle + by),
                ..*self
            }
        } else {
            let c = self.centre();
            Shape {
                a: rotate_about(self.a, c, by),
                b: rotate_about(self.b, c, by),
                angle: 0.0,
                ..*self
            }
        }
    }

    /// The corners of the upright box from `a` to `b` as they lie in the picture once
    /// turned: top left, top right, bottom right, bottom left of the box before turning.
    pub fn corners(&self) -> [PointF; 4] {
        self.corners_grown(0.0)
    }

    /// [`Shape::corners`] of the box grown by `by` on every side before turning.
    pub(crate) fn corners_grown(&self, by: f32) -> [PointF; 4] {
        let (l, r) = (self.a.x.min(self.b.x) - by, self.a.x.max(self.b.x) + by);
        let (t, b) = (self.a.y.min(self.b.y) - by, self.a.y.max(self.b.y) + by);
        let c = self.centre();
        let angle = if self.carries_angle() {
            self.angle
        } else {
            0.0
        };
        [
            PointF { x: l, y: t },
            PointF { x: r, y: t },
            PointF { x: r, y: b },
            PointF { x: l, y: b },
        ]
        // Unturned corners stay exactly where they are.
        .map(|q| {
            if angle == 0.0 {
                q
            } else {
                rotate_about(q, c, angle)
            }
        })
    }

    /// The "up" of the shape's own frame: for a rectangle or oval, its top edge's outward
    /// direction once turned; for a line or arrow, the side on the left of `a` to `b`
    /// (above a line drawn rightwards).
    fn up(&self) -> PointF {
        if self.carries_angle() {
            let (sin, cos) = self.angle.sin_cos();
            return PointF { x: sin, y: -cos };
        }
        let (dx, dy) = (self.b.x - self.a.x, self.b.y - self.a.y);
        let len = (dx * dx + dy * dy).sqrt();
        if len < f32::EPSILON {
            return PointF { x: 0.0, y: -1.0 };
        }
        PointF {
            x: dy / len,
            y: -dx / len,
        }
    }
}

/// Where the rotation handle of `s` is, and the foot of the line that joins it to the
/// shape (the middle of the top edge, a line's middle): `(handle, foot)`, in picture
/// pixels. The handle stands [`ROTATION_HANDLE_DIP`] off the outline's outer side, with
/// `px_per_dip` picture pixels to a DIP.
pub fn rotation_handle(s: &Shape, px_per_dip: f32) -> (PointF, PointF) {
    let up = s.up();
    let half = if s.carries_angle() {
        (s.a.y - s.b.y).abs() / 2.0
    } else {
        0.0
    };
    let c = s.centre();
    let foot = PointF {
        x: c.x + up.x * half,
        y: c.y + up.y * half,
    };
    let off = s.width / 2.0 + ROTATION_HANDLE_DIP * px_per_dip;
    (
        PointF {
            x: foot.x + up.x * off,
            y: foot.y + up.y * off,
        },
        foot,
    )
}

/// `s` after its rotation handle, taken at `grab`, was dragged to `p`: the shape turns by
/// the angle the pointer went round its centre; with `snap` (Shift) to a multiple of 15°
/// (a line's or arrow's direction).
pub(crate) fn rotated_by_drag(s: &Shape, grab: PointF, p: PointF, snap: bool) -> Shape {
    let c = s.centre();
    let rel = |q: PointF| PointF {
        x: q.x - c.x,
        y: q.y - c.y,
    };
    let by = bearing(rel(p)) - bearing(rel(grab));
    if !snap {
        return s.turned(by);
    }
    let now = if s.carries_angle() {
        s.angle
    } else {
        (s.b.y - s.a.y).atan2(s.b.x - s.a.x)
    };
    s.turned(snapped(now + by) - now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> PointF {
        PointF { x, y }
    }

    #[test]
    fn rotate_about_turns_clockwise_on_screen() {
        let q = rotate_about(p(10.0, 0.0), p(0.0, 0.0), std::f32::consts::FRAC_PI_2);
        assert!((q.x).abs() < 1e-5 && (q.y - 10.0).abs() < 1e-5, "{q:?}");
    }

    #[test]
    fn angles_normalise_and_snap() {
        assert!((normalised(3.0 * PI / 2.0) + PI / 2.0).abs() < 1e-5);
        assert!((snapped(37f32.to_radians()) - 30f32.to_radians()).abs() < 1e-5);
        assert!((snapped(-8f32.to_radians()) + 15f32.to_radians()).abs() < 1e-5);
        assert!((bearing(p(1.0, 0.0)) - PI / 2.0).abs() < 1e-5);
        assert!(bearing(p(0.0, -1.0)).abs() < 1e-5);
    }
}
