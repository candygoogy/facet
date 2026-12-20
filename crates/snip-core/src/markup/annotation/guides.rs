//! Caption alignment is in capture coordinates. The hit tolerance stays in
//! screen DIPs, so a zoomed-in editor still allows precise placement.
use super::{Drag, PointF, Rect, RectF, TextBox};
use snip_draw::{ROTATION_SNAP, TextFeedback};
use std::f32::consts::FRAC_PI_2;

/// Clamp the visible box, not its unrotated layout rectangle. A quarter turn
/// can put the layout origin outside the crop while all the text still fits.
pub(super) fn place(t: &mut TextBox, anchor: PointF, clip: Rect, width: f32, height: f32) {
    // Rotation preserves the centre. Project each half-axis onto the picture
    // axes and account for just the difference from the original half-size.
    let (dx, dy) = if t.angle == 0. {
        (0., 0.)
    } else {
        let (sin, cos) = t.angle.sin_cos();
        (
            (width * cos.abs() + height * sin.abs() - width) * 0.5,
            (height * cos.abs() + width * sin.abs() - height) * 0.5,
        )
    };
    let left = anchor
        .x
        .min(clip.right as f32 - width - dx)
        .max(clip.left as f32 + dx);
    let top = anchor
        .y
        .min(clip.bottom as f32 - height - dy)
        .max(clip.top as f32 + dy);
    t.rect = RectF {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
}

/// (Correction, guide) for the closest matching edge or centre of one axis.
fn nearest(low: f32, high: f32, from: i32, to: i32) -> (f32, f32) {
    let (a, b) = (from as f32, to as f32);
    let left = a - low;
    let right = b - high;
    let centre = (left + right) * 0.5;
    if centre.abs() <= left.abs().min(right.abs()) {
        (centre, (a + b) * 0.5)
    } else if left.abs() <= right.abs() {
        (left, a)
    } else {
        (right, b)
    }
}

pub(super) fn align(anchor: &mut PointF, t: &TextBox, clip: Rect, scale: f32, original: RectF) {
    let bounds = t.bounds();
    let dx = anchor.x - t.rect.left;
    let dy = anchor.y - t.rect.top;
    let (x, _) = nearest(bounds.left + dx, bounds.right + dx, clip.left, clip.right);
    let (y, _) = nearest(bounds.top + dy, bounds.bottom + dy, clip.top, clip.bottom);
    // A click without movement, or a drag along just one axis, must never
    // nudge the other axis. The caller derives each anchor from the press.
    let reach = 4. * scale;
    if anchor.x != original.left && x.abs() <= reach {
        anchor.x += x;
    }
    if anchor.y != original.top && y.abs() <= reach {
        anchor.y += y;
    }
}

pub(super) fn feedback(t: &mut TextBox, clip: Rect, drag: Option<&Drag>) {
    t.feedback = match drag {
        Some(Drag::Move { .. }) => {
            // Read the final bounds after clamping so the guide always agrees
            // with the actual painted position, including at a crop edge.
            let bounds = t.bounds();
            let guide = |(offset, at): (f32, f32)| (offset.abs() < 0.01).then_some(at);
            TextFeedback::Moving {
                x: guide(nearest(bounds.left, bounds.right, clip.left, clip.right)),
                y: guide(nearest(bounds.top, bounds.bottom, clip.top, clip.bottom)),
            }
        }
        Some(Drag::Rotate { .. }) => TextFeedback::Rotating { clip },
        Some(Drag::Resize(_)) => TextFeedback::Resizing,
        _ => TextFeedback::Idle,
    };
}

pub(super) fn turn(angle: f32, shift: bool) -> f32 {
    if shift {
        return (angle / ROTATION_SNAP).round() * ROTATION_SNAP;
    }
    // Settle within two degrees of a quarter turn, then progressively let
    // go over the next two degrees. No jump as the pointer crosses the edge.
    let target = (angle / FRAC_PI_2).round() * FRAC_PI_2;
    let delta = angle - target;
    let weight = ((delta.abs().to_degrees() - 2.) / 2.).clamp(0., 1.);
    target + delta * weight
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_guides_follow_rotated_bounds_and_leave_unmoved_axes_alone() {
        let clip = Rect {
            left: -320,
            top: 40,
            right: 80,
            bottom: 340,
        };
        let mut t = TextBox {
            rect: RectF {
                left: -157.,
                top: 110.,
                right: -77.,
                bottom: 150.,
            },
            angle: FRAC_PI_2,
            ..Default::default()
        };
        let original = t.rect;
        // The current centre is 3 px right of the target. A vertical drag
        // should only align the rotated top edge at 5 px distance on 150%.
        let mut at = PointF {
            x: original.left,
            y: 65.,
        };
        align(&mut at, &t, clip, 1.5, original);
        assert_eq!(
            at,
            PointF {
                x: original.left,
                y: 60.
            }
        );
        at = PointF { x: -155., y: 166. };
        align(&mut at, &t, clip, 1., original);
        assert_eq!(at, PointF { x: -155., y: 170. });
        align(&mut at, &t, clip, 1.5, original);
        assert_eq!(at, PointF { x: -160., y: 170. });
        place(&mut t, at, clip, 80., 40.);
        feedback(
            &mut t,
            clip,
            Some(&Drag::Move {
                start: at,
                rect: original,
            }),
        );
        assert_eq!(
            t.feedback,
            TextFeedback::Moving {
                x: Some(-120.),
                y: Some(190.)
            }
        );
        feedback(&mut t, clip, None);
        assert_eq!(t.feedback, TextFeedback::Idle);
        // The layout is wider than the visible box. Its left must be allowed
        // outside the crop so that the rotated edge actually reaches it.
        let mut edge = PointF { x: -338., y: 170. };
        align(&mut edge, &t, clip, 1., original);
        place(&mut t, edge, clip, 80., 40.);
        assert_eq!(t.bounds().left, clip.left as f32);
        assert_eq!(t.rect.left, -340.);
    }

    #[test]
    fn annotation_resize_at_an_angle_preserves_the_visible_opposite_corner() {
        use super::super::resize::{Edge, Resize};
        let clip = Rect {
            left: 0,
            top: 0,
            right: 320,
            bottom: 240,
        };
        let mut t = TextBox {
            angle: FRAC_PI_2,
            wrap: Some(96.),
            min_height: 60.,
            ..Default::default()
        };
        place(&mut t, PointF { x: -4., y: 72. }, clip, 96., 60.);
        let [fixed, _, start, _] = t.edit_frame(1.).corners();
        let resize = Resize::new(
            &t,
            Edge::Corner {
                right: true,
                bottom: true,
            },
            start,
            clip,
            1.,
        );
        // The visible width grows leftward and height downward at 90 degrees.
        let end = PointF {
            x: start.x - 20.,
            y: start.y + 40.,
        };
        let (at, w, h) = resize.update(&mut t, end, clip, false).unwrap();
        place(&mut t, at, clip, w, h);
        let [opposite, _, moving, _] = t.edit_frame(1.).corners();
        assert!((opposite.x - fixed.x).hypot(opposite.y - fixed.y) < 0.01);
        assert!((moving.x - 5.).abs() < 0.01);
        assert!((moving.y - end.y).abs() < 0.01);
    }

    #[test]
    fn annotation_rotation_has_soft_quarter_turns_and_exact_shift_steps() {
        for (input, shift, expected) in [
            (89., false, 90.),
            (-91., false, -90.),
            (3., false, 1.5),
            (85., false, 85.),
            (29., true, 30.),
            (-17., true, -15.),
        ] {
            let actual = turn(f32::to_radians(input), shift).to_degrees();
            assert!((actual - expected).abs() < 0.001, "{input} -> {actual}");
        }
    }
}
