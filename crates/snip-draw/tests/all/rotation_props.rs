//! Turning a shape turns where it is hit: for any shape and angle, a
//! point hits the turned shape exactly when the point turned back hits the shape as it was.

use proptest::prelude::*;
use snip_draw::{Color, Document, Object, Shape, ShapeKind, hit_test, rotate_about};
use snip_geometry::{PointF, Size};

const TOLERANCE: f32 = 4.0;
/// Points closer than this to the edge of what hits are left out: there, rounding in the
/// turn may decide either way.
const BAND: f32 = 0.05;

fn point(range: std::ops::Range<f32>) -> impl Strategy<Value = PointF> {
    (range.clone(), range).prop_map(|(x, y)| PointF { x, y })
}

fn kind() -> impl Strategy<Value = ShapeKind> {
    prop_oneof![
        Just(ShapeKind::Rectangle),
        Just(ShapeKind::Oval),
        Just(ShapeKind::Line),
        Just(ShapeKind::Arrow),
    ]
}

fn shape() -> impl Strategy<Value = Shape> {
    (
        kind(),
        point(0.0..200.0),
        point(0.0..200.0),
        1.0f32..12.0,
        any::<bool>(),
    )
        .prop_map(|(kind, a, b, width, filled)| Shape {
            kind,
            a,
            b,
            outline: Color {
                r: 255,
                g: 0,
                b: 0,
                a: 255,
            },
            width,
            fill: filled.then_some(Color {
                r: 0,
                g: 0,
                b: 255,
                a: 255,
            }),
            angle: 0.0,
        })
}

fn hits(s: &Shape, p: PointF, tolerance: f32) -> bool {
    let mut d = Document::new(Size { w: 200, h: 200 });
    d.add(Object::Shape(*s));
    hit_test(&d, p, tolerance).is_some()
}

proptest! {
    #[test]
    fn a_turned_shape_is_hit_where_the_point_turned_back_hits_it(
        s in shape(),
        angle in -7.0f32..7.0,
        p in point(-60.0..260.0),
    ) {
        let back = rotate_about(p, s.centre(), -angle);
        let inner = hits(&s, back, TOLERANCE - BAND);
        let outer = hits(&s, back, TOLERANCE + BAND);
        // Near the edge either answer is right.
        prop_assume!(inner == outer);
        prop_assert_eq!(hits(&s.turned(angle), p, TOLERANCE), inner);
    }

    #[test]
    fn only_rectangles_and_ovals_carry_an_angle(s in shape(), angle in -7.0f32..7.0) {
        let t = s.turned(angle);
        match s.kind {
            ShapeKind::Rectangle | ShapeKind::Oval => {
                prop_assert!(t.angle.abs() <= std::f32::consts::PI + 1e-4);
                prop_assert_eq!((t.a, t.b), (s.a, s.b));
            }
            ShapeKind::Line | ShapeKind::Arrow => {
                prop_assert_eq!(t.angle, 0.0);
                let (c, ct) = (s.centre(), t.centre());
                prop_assert!((c.x - ct.x).abs() < 1e-3 && (c.y - ct.y).abs() < 1e-3);
            }
        }
    }
}
