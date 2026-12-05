//! Arrow heads and the Shift constraint for shapes.

use snip_geometry::PointF;

use crate::object::ShapeKind;

/// The arrow head's length along the line for a line `width` wide.
pub fn head_length(width: f32) -> f32 {
    (4.0 * width).max(12.0)
}

/// The arrow head's half-width across the line for a line `width` wide.
pub fn head_half_width(width: f32) -> f32 {
    (2.0 * width).max(6.0)
}

/// The three corners of the head of an arrow from `a` to `b`: the tip at `b`, then the two
/// back corners. A zero-length arrow has all three at `b`.
pub fn arrow_head(a: PointF, b: PointF, width: f32) -> [PointF; 3] {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = (dx * dx + dy * dy).sqrt();
    if len < f32::EPSILON {
        return [b, b, b];
    }
    let (ux, uy) = (dx / len, dy / len);
    let (l, h) = (head_length(width), head_half_width(width));
    let back = PointF {
        x: b.x - ux * l,
        y: b.y - uy * l,
    };
    [
        b,
        PointF {
            x: back.x - uy * h,
            y: back.y + ux * h,
        },
        PointF {
            x: back.x + uy * h,
            y: back.y - ux * h,
        },
    ]
}

/// Where the drag's end goes with Shift held: rectangles and ovals become squares and
/// circles (the larger side wins), lines and arrows keep their length and snap to the
/// nearest 45° step.
pub fn constrain(a: PointF, b: PointF, kind: ShapeKind) -> PointF {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    match kind {
        ShapeKind::Rectangle | ShapeKind::Oval => {
            let side = dx.abs().max(dy.abs());
            PointF {
                x: a.x + side.copysign(dx),
                y: a.y + side.copysign(dy),
            }
        }
        ShapeKind::Line | ShapeKind::Arrow => {
            let len = (dx * dx + dy * dy).sqrt();
            let step = std::f32::consts::FRAC_PI_4;
            let angle = (dy.atan2(dx) / step).round() * step;
            PointF {
                x: a.x + len * angle.cos(),
                y: a.y + len * angle.sin(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> PointF {
        PointF { x, y }
    }

    fn near(a: PointF, b: PointF) -> bool {
        (a.x - b.x).abs() < 1.0 && (a.y - b.y).abs() < 1.0
    }

    #[test]
    fn arrow_head_points_along_the_line() {
        let [tip, l, r] = arrow_head(p(0.0, 0.0), p(100.0, 0.0), 4.0);
        assert!(near(tip, p(100.0, 0.0)));
        let backs = [l, r];
        assert!(backs.iter().any(|&q| near(q, p(84.0, 8.0))));
        assert!(backs.iter().any(|&q| near(q, p(84.0, -8.0))));
    }

    #[test]
    fn arrow_head_has_a_minimum_size() {
        let [_, l, _] = arrow_head(p(0.0, 0.0), p(0.0, 100.0), 1.0);
        assert!((l.y - 88.0).abs() < 0.01);
        assert!((l.x.abs() - 6.0).abs() < 0.01);
    }

    #[test]
    fn constrain_makes_squares_and_45_degree_lines() {
        assert!(near(
            constrain(p(0.0, 0.0), p(100.0, 60.0), ShapeKind::Rectangle),
            p(100.0, 100.0)
        ));
        assert!(near(
            constrain(p(0.0, 0.0), p(-30.0, 80.0), ShapeKind::Oval),
            p(-80.0, 80.0)
        ));
        assert!(near(
            constrain(p(0.0, 0.0), p(100.0, 10.0), ShapeKind::Line),
            p(100.5, 0.0)
        ));
        let d = constrain(p(0.0, 0.0), p(100.0, 90.0), ShapeKind::Arrow);
        assert!((d.x - d.y).abs() < 0.01);
        assert!(
            ((d.x * d.x + d.y * d.y).sqrt() - (100.0f32 * 100.0 + 90.0 * 90.0).sqrt()).abs() < 0.01
        );
    }

    #[test]
    fn zero_length_arrow_does_not_produce_nan() {
        let head = arrow_head(p(5.0, 5.0), p(5.0, 5.0), 4.0);
        assert!(head.iter().all(|q| q.x.is_finite() && q.y.is_finite()));
        let c = constrain(p(5.0, 5.0), p(5.0, 5.0), ShapeKind::Line);
        assert!(c.x.is_finite() && c.y.is_finite());
    }
}
