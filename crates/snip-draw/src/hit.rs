//! Which object is under a point, and how far objects reach.

use snip_geometry::{PointF, RectF};

use crate::arrow::arrow_head;
use crate::document::{Document, Stamped};
use crate::object::{Blur, BlurLook, Object, ObjectId, Shape, ShapeKind, blur_feather, blur_reach};
use crate::rotate::rotate_about;

/// The front-most object within `tolerance` picture pixels of `p`.
pub fn hit_test(doc: &Document, p: PointF, tolerance: f32) -> Option<ObjectId> {
    doc.for_hit_test()
        .rev()
        .find(|(_, o)| hits(o, p, tolerance))
        .map(|(id, _)| id)
}

/// The area an object paints on, including half its line width and an arrow's head.
pub fn bounds(o: &Object) -> RectF {
    match o {
        Object::Stroke(s) => ink_area(&s.points, s.width),
        // A turned rectangle or oval: the box round its outline's outer corners.
        Object::Shape(s) if s.carries_angle() && s.angle != 0.0 => {
            around(s.corners_grown(s.width / 2.0))
        }
        Object::Shape(s) => {
            let line = around([s.a, s.b]).grow(s.width / 2.0);
            if s.kind == ShapeKind::Arrow {
                line.union(&around(arrow_head(s.a, s.b, s.width)))
            } else {
                line
            }
        }
        Object::Text(t) => upright(t.rect),
        Object::Redaction(r) => r.rect,
        // A blur paints its feather band too, outside its box.
        Object::Blur(b) => upright(b.rect).grow(feather(b)),
    }
}

/// How far outside its box a blur paints: its feather band, none for a pixelation.
fn feather(b: &Blur) -> f32 {
    match b.look {
        BlurLook::Blur => blur_feather(b.strength),
        BlurLook::Pixelate => 0.0,
    }
}

/// What a blur's pixels are made from: its box, and for a blur what lies within its reach
/// around it.
fn reads(b: &Blur) -> RectF {
    match b.look {
        BlurLook::Blur => upright(b.rect).grow(blur_reach(b.strength).max(feather(b))),
        BlurLook::Pixelate => upright(b.rect),
    }
}

/// `area` grown by every blur in front of object `id` that it touches, and by the blurs in
/// front of those: what to repaint when `area` changed behind them, as a blur's pixels
/// anywhere in it can depend on what is under it.
pub fn covered_reach(doc: &Document, id: ObjectId, area: RectF) -> RectF {
    doc.objects()
        .filter(|(o, _)| *o > id)
        .fold(area, |acc, (_, o)| match o {
            Object::Blur(b) if overlap(acc, reads(b)) => acc.union(&bounds(o)),
            _ => acc,
        })
}

fn overlap(a: RectF, b: RectF) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// Squared distance from `p` to the segment from `a` to `b`.
#[inline]
fn distance_sq_to_segment(p: PointF, a: PointF, b: PointF) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 < f32::EPSILON {
        0.0
    } else {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0)
    };
    let (cx, cy) = (a.x + t * dx, a.y + t * dy);
    let (ex, ey) = (p.x - cx, p.y - cy);
    ex * ex + ey * ey
}

/// The distance from `p` to the segment from `a` to `b`.
pub fn distance_to_segment(p: PointF, a: PointF, b: PointF) -> f32 {
    distance_sq_to_segment(p, a, b).sqrt()
}

fn hits(entry: &Stamped, p: PointF, tolerance: f32) -> bool {
    match &entry.object {
        Object::Stroke(s) => {
            let reach = s.width / 2.0 + tolerance;
            if reach < 0.0 {
                return false;
            }
            if s.points.len() > 16 {
                let area = entry
                    .point_bounds
                    .get_or_init(|| around(s.points.iter().copied()));
                if !inside(area.grow(reach + 1.0), p) {
                    return false;
                }
            }
            let reach_sq = reach * reach;
            match s.points.as_slice() {
                [] => false,
                [only] => distance_sq_to_segment(p, *only, *only) <= reach_sq,
                points => points
                    .windows(2)
                    .any(|w| distance_sq_to_segment(p, w[0], w[1]) <= reach_sq),
            }
        }
        // A turned rectangle or oval is hit where the point turned back hits it upright.
        Object::Shape(s) if s.carries_angle() && s.angle != 0.0 => {
            shape_hit(s, rotate_about(p, s.centre(), -s.angle), tolerance)
        }
        Object::Shape(s) => shape_hit(s, p, tolerance),
        Object::Text(t) => inside(upright(t.rect).grow(tolerance), p),
        Object::Redaction(r) => inside(upright(r.rect), p),
        Object::Blur(b) => inside(upright(b.rect).grow(tolerance), p),
    }
}

fn shape_hit(s: &Shape, p: PointF, tolerance: f32) -> bool {
    let reach = s.width / 2.0 + tolerance;
    let reach_sq = if reach >= 0.0 { reach * reach } else { -1.0 };
    let tol_sq = if tolerance >= 0.0 {
        tolerance * tolerance
    } else {
        -1.0
    };
    let r = around([s.a, s.b]);
    match s.kind {
        ShapeKind::Line => distance_sq_to_segment(p, s.a, s.b) <= reach_sq,
        ShapeKind::Arrow => {
            let [tip, l, rr] = arrow_head(s.a, s.b, s.width);
            distance_sq_to_segment(p, s.a, s.b) <= reach_sq
                || in_triangle(p, tip, l, rr)
                || [(tip, l), (l, rr), (rr, tip)]
                    .iter()
                    .any(|&(u, v)| distance_sq_to_segment(p, u, v) <= tol_sq)
        }
        ShapeKind::Rectangle => {
            let corners = [
                PointF {
                    x: r.left,
                    y: r.top,
                },
                PointF {
                    x: r.right,
                    y: r.top,
                },
                PointF {
                    x: r.right,
                    y: r.bottom,
                },
                PointF {
                    x: r.left,
                    y: r.bottom,
                },
            ];
            (s.fill.is_some() && inside(r, p))
                || (0..4).any(|i| {
                    distance_sq_to_segment(p, corners[i], corners[(i + 1) % 4]) <= reach_sq
                })
        }
        ShapeKind::Oval => {
            let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
            let (rx, ry) = ((r.right - r.left) / 2.0, (r.bottom - r.top) / 2.0);
            if rx < f32::EPSILON || ry < f32::EPSILON {
                // A flat oval is a line.
                return distance_sq_to_segment(
                    p,
                    PointF {
                        x: r.left,
                        y: r.top,
                    },
                    PointF {
                        x: r.right,
                        y: r.bottom,
                    },
                ) <= reach_sq;
            }
            let (dx, dy) = (p.x - cx, p.y - cy);
            let f = ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt();
            if s.fill.is_some() && f <= 1.0 {
                return true;
            }
            // Along the ray from the centre, the outline sits at distance |p - c| / f.
            let d = (dx * dx + dy * dy).sqrt();
            let to_outline = if f < f32::EPSILON {
                rx.min(ry)
            } else {
                (d - d / f).abs()
            };
            to_outline <= reach
        }
    }
}

fn in_triangle(p: PointF, a: PointF, b: PointF, c: PointF) -> bool {
    let side = |u: PointF, v: PointF| (v.x - u.x) * (p.y - u.y) - (v.y - u.y) * (p.x - u.x);
    let (s1, s2, s3) = (side(a, b), side(b, c), side(c, a));
    (s1 >= 0.0 && s2 >= 0.0 && s3 >= 0.0) || (s1 <= 0.0 && s2 <= 0.0 && s3 <= 0.0)
}

fn inside(r: RectF, p: PointF) -> bool {
    p.x >= r.left && p.x <= r.right && p.y >= r.top && p.y <= r.bottom
}

/// The smallest rectangle holding every point; an empty rectangle at 0,0 for none.
/// What ink through `points`, `width` wide, covers.
pub(crate) fn ink_area(points: &[PointF], width: f32) -> RectF {
    around(points.iter().copied()).grow(width / 2.0)
}

#[cfg(test)]
thread_local! {
    /// Points [`around`] has read on this thread: tests bound a stroke's work with it.
    pub(crate) static POINTS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn around(points: impl IntoIterator<Item = PointF>) -> RectF {
    let it = points.into_iter();
    #[cfg(test)]
    let it = it.inspect(|_| POINTS_READ.with(|n| n.set(n.get() + 1)));
    let mut it = it;
    let Some(first) = it.next() else {
        return RectF::default();
    };
    it.fold(
        RectF {
            left: first.x,
            top: first.y,
            right: first.x,
            bottom: first.y,
        },
        |r, q| RectF {
            left: r.left.min(q.x),
            top: r.top.min(q.y),
            right: r.right.max(q.x),
            bottom: r.bottom.max(q.y),
        },
    )
}

/// `r` with left above right and top above bottom.
pub(crate) fn upright(r: RectF) -> RectF {
    RectF {
        left: r.left.min(r.right),
        top: r.top.min(r.bottom),
        right: r.left.max(r.right),
        bottom: r.top.max(r.bottom),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{Blur, BlurLook, Color, Redaction, Shape, ShapeKind, Stroke};
    use snip_geometry::Size;

    fn p(x: f32, y: f32) -> PointF {
        PointF { x, y }
    }

    const RED: Color = Color {
        r: 255,
        g: 0,
        b: 0,
        a: 255,
    };

    fn doc_with(objects: Vec<Object>) -> (Document, Vec<ObjectId>) {
        let mut d = Document::new(Size { w: 1000, h: 1000 });
        let ids = objects.into_iter().map(|o| d.add(o)).collect();
        (d, ids)
    }

    fn shape(kind: ShapeKind, a: PointF, b: PointF, fill: Option<Color>) -> Object {
        Object::Shape(Shape {
            kind,
            a,
            b,
            outline: RED,
            width: 4.0,
            fill,
            angle: 0.0,
        })
    }

    #[test]
    fn distance_to_a_segment_and_its_ends() {
        assert!((distance_to_segment(p(5.0, 3.0), p(0.0, 0.0), p(10.0, 0.0)) - 3.0).abs() < 1e-4);
        assert!((distance_to_segment(p(13.0, 4.0), p(0.0, 0.0), p(10.0, 0.0)) - 5.0).abs() < 1e-4);
        assert!((distance_to_segment(p(3.0, 4.0), p(0.0, 0.0), p(0.0, 0.0)) - 5.0).abs() < 1e-4);
    }

    #[test]
    fn stroke_hit_within_half_width_plus_tolerance() {
        let stroke = Object::Stroke(Stroke {
            points: vec![p(0.0, 10.0), p(20.0, 10.0)],
            color: RED,
            width: 4.0,
            highlighter: false,
        });
        let (d, ids) = doc_with(vec![stroke]);
        assert_eq!(hit_test(&d, p(5.0, 13.0), 2.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(5.0, 15.0), 2.0), None);
    }

    #[test]
    fn unfilled_rectangle_is_hit_only_on_outline() {
        let (d, ids) = doc_with(vec![shape(
            ShapeKind::Rectangle,
            p(10.0, 10.0),
            p(110.0, 60.0),
            None,
        )]);
        assert_eq!(hit_test(&d, p(60.0, 35.0), 2.0), None);
        assert_eq!(hit_test(&d, p(60.0, 11.0), 2.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(109.0, 35.0), 2.0), Some(ids[0]));
    }

    #[test]
    fn filled_oval_is_hit_inside() {
        let (d, ids) = doc_with(vec![shape(
            ShapeKind::Oval,
            p(0.0, 0.0),
            p(100.0, 50.0),
            Some(RED),
        )]);
        assert_eq!(hit_test(&d, p(50.0, 25.0), 2.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(2.0, 2.0), 2.0), None);
    }

    #[test]
    fn unfilled_oval_is_hit_on_its_outline() {
        let (d, ids) = doc_with(vec![shape(
            ShapeKind::Oval,
            p(0.0, 0.0),
            p(100.0, 50.0),
            None,
        )]);
        assert_eq!(hit_test(&d, p(50.0, 25.0), 2.0), None);
        assert_eq!(hit_test(&d, p(100.0, 25.0), 2.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(50.0, 1.0), 2.0), Some(ids[0]));
    }

    #[test]
    fn redaction_is_hit_inside() {
        let r = Object::Redaction(Redaction {
            rect: RectF {
                left: 0.0,
                top: 0.0,
                right: 10.0,
                bottom: 10.0,
            },
        });
        let (d, ids) = doc_with(vec![r]);
        assert_eq!(hit_test(&d, p(5.0, 5.0), 0.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(15.0, 5.0), 0.0), None);
    }

    #[test]
    fn blur_is_hit_inside_and_bounded_by_its_rect() {
        let rect = RectF {
            left: 10.0,
            top: 10.0,
            right: 50.0,
            bottom: 30.0,
        };
        let b = Object::Blur(Blur {
            rect,
            look: BlurLook::Pixelate,
            strength: 3,
        });
        assert_eq!(bounds(&b), rect);
        let (d, ids) = doc_with(vec![b]);
        assert_eq!(hit_test(&d, p(30.0, 20.0), 0.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(52.0, 20.0), 2.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(55.0, 20.0), 2.0), None);
    }

    #[test]
    fn a_blur_paints_its_feather_band_but_is_hit_on_its_box() {
        // Strength 4: sigma 6.4, a 7-pixel band, a reach of 20.
        let rect = RectF {
            left: 100.0,
            top: 100.0,
            right: 200.0,
            bottom: 150.0,
        };
        let b = Object::Blur(Blur {
            rect,
            look: BlurLook::Blur,
            strength: 4,
        });
        assert_eq!(
            bounds(&b),
            RectF {
                left: 93.0,
                top: 93.0,
                right: 207.0,
                bottom: 157.0,
            }
        );
        let (d, ids) = doc_with(vec![b]);
        assert_eq!(hit_test(&d, p(150.0, 120.0), 0.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(204.0, 120.0), 0.0), None);
        // A line under it, 15 px left of its box: inside its reach, outside its band; a
        // change there repaints the blur with its band.
        let mut d = Document::new(snip_geometry::Size { w: 400, h: 300 });
        let line = d.add(shape(ShapeKind::Line, p(80.0, 100.0), p(85.0, 140.0), None));
        d.add(Object::Blur(Blur {
            rect,
            look: BlurLook::Blur,
            strength: 4,
        }));
        let near = RectF {
            left: 80.0,
            top: 100.0,
            right: 85.0,
            bottom: 140.0,
        };
        let reach = covered_reach(&d, line, near);
        assert_eq!((reach.left, reach.right), (80.0, 207.0));
    }

    #[test]
    fn front_object_wins() {
        let (d, ids) = doc_with(vec![
            shape(
                ShapeKind::Rectangle,
                p(0.0, 0.0),
                p(100.0, 100.0),
                Some(RED),
            ),
            shape(
                ShapeKind::Rectangle,
                p(50.0, 50.0),
                p(150.0, 150.0),
                Some(RED),
            ),
        ]);
        assert_eq!(hit_test(&d, p(75.0, 75.0), 2.0), Some(ids[1]));
        assert_eq!(hit_test(&d, p(25.0, 25.0), 2.0), Some(ids[0]));
    }

    #[test]
    fn rotated_hit_testing() {
        // 100 x 10, centre 50,50, turned 90 deg: now 10 wide and 100 high.
        let turned = Object::Shape(Shape {
            kind: ShapeKind::Rectangle,
            a: p(0.0, 45.0),
            b: p(100.0, 55.0),
            outline: RED,
            width: 4.0,
            fill: Some(RED),
            angle: std::f32::consts::FRAC_PI_2,
        });
        let (d, ids) = doc_with(vec![turned.clone()]);
        assert_eq!(hit_test(&d, p(50.0, 10.0), 2.0), Some(ids[0]));
        assert_eq!(hit_test(&d, p(90.0, 50.0), 2.0), None);
        // Its bounds turn with it.
        let b = bounds(&turned);
        assert!(b.top <= -2.0 + 1e-3 && b.bottom >= 102.0 - 1e-3, "{b:?}");
        assert!(b.left >= 42.0 && b.right <= 58.0, "{b:?}");
    }

    #[test]
    fn bounds_include_half_the_width_and_the_arrow_head() {
        let b = bounds(&shape(ShapeKind::Line, p(10.0, 10.0), p(50.0, 10.0), None));
        assert_eq!((b.left, b.top, b.right, b.bottom), (8.0, 8.0, 52.0, 12.0));
        let a = bounds(&shape(ShapeKind::Arrow, p(0.0, 0.0), p(100.0, 0.0), None));
        assert!(a.top <= -8.0 && a.bottom >= 8.0);
    }

    #[test]
    fn negative_tolerance_does_not_false_hit_and_inverted_redaction_hits() {
        let stroke = Object::Stroke(Stroke {
            points: vec![p(0.0, 10.0), p(20.0, 10.0)],
            color: RED,
            width: 2.0,
            highlighter: false,
        });
        let (d, _) = doc_with(vec![stroke]);
        assert_eq!(hit_test(&d, p(10.0, 10.0), -5.0), None);

        let inverted = Object::Redaction(Redaction {
            rect: RectF {
                left: 50.0,
                top: 40.0,
                right: 10.0,
                bottom: 20.0,
            },
        });
        let (d2, ids) = doc_with(vec![inverted]);
        assert_eq!(hit_test(&d2, p(30.0, 30.0), 0.0), Some(ids[0]));
        assert_eq!(hit_test(&d2, p(5.0, 30.0), 0.0), None);
    }

    #[test]
    fn stroke_bounds_follow_the_object_version_through_edits_and_undo() {
        let stroke = |y| {
            Object::Stroke(Stroke {
                points: (0..40).map(|i| p(i as f32, y)).collect(),
                color: RED,
                width: 4.0,
                highlighter: false,
            })
        };
        let (mut d, ids) = doc_with(vec![stroke(10.0)]);
        let id = ids[0];
        let hit = |doc: &Document, y| hit_test(doc, p(20.0, y), 0.0);
        assert_eq!(hit(&d, 10.0), Some(id));
        assert!(d.replace(id, stroke(40.0)));
        assert_eq!(hit(&d, 40.0), Some(id));
        assert!(d.replace_again(id, stroke(70.0)));
        assert_eq!(hit(&d, 70.0), Some(id));
        assert!(d.undo());
        assert_eq!(hit(&d, 10.0), Some(id));
        assert_eq!(hit(&d, 70.0), None);
        assert!(d.redo());
        assert_eq!(hit(&d, 70.0), Some(id));
    }

    #[test]
    fn long_stroke_bbox_prereject_matches_segment_distance() {
        let points: Vec<PointF> = (0..40)
            .map(|i| p(100.0 + i as f32 * 5.0, 200.0 + (i % 5) as f32 * 3.0))
            .collect();
        let stroke = Object::Stroke(Stroke {
            points: points.clone(),
            color: RED,
            width: 6.0,
            highlighter: false,
        });
        let (d, ids) = doc_with(vec![stroke]);
        let tol = 4.0;
        let reach_sq = (3.0 + tol) * (3.0 + tol);
        for probe in [
            p(10.0, 10.0),
            p(500.0, 500.0),
            p(93.1, 200.0),
            p(92.9, 200.0),
            p(150.0, 205.0),
            p(150.0, 230.0),
            p(295.0, 212.0),
        ] {
            let expected = points
                .windows(2)
                .any(|w| distance_sq_to_segment(probe, w[0], w[1]) <= reach_sq);
            assert_eq!(
                hit_test(&d, probe, tol) == Some(ids[0]),
                expected,
                "mismatch at {probe:?}"
            );
        }
    }
}
