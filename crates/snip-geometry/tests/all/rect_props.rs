//! Property tests for `Rect`.

use proptest::prelude::*;
use snip_geometry::{Point, Rect};

fn point() -> impl Strategy<Value = Point> {
    (-5000i32..5000, -5000i32..5000).prop_map(|(x, y)| Point { x, y })
}

/// Any rectangle, including empty ones (right <= left or bottom <= top).
fn rect() -> impl Strategy<Value = Rect> {
    (-5000i32..5000, -5000i32..5000, -100i32..5000, -100i32..5000).prop_map(|(l, t, w, h)| Rect {
        left: l,
        top: t,
        right: l + w,
        bottom: t + h,
    })
}

fn inside(inner: &Rect, outer: &Rect) -> bool {
    inner.left >= outer.left
        && inner.top >= outer.top
        && inner.right <= outer.right
        && inner.bottom <= outer.bottom
}

proptest! {
    #[test]
    fn intersect_is_commutative(a in rect(), b in rect()) {
        prop_assert_eq!(a.intersect(&b), b.intersect(&a));
    }

    #[test]
    fn intersection_is_inside_both(a in rect(), b in rect()) {
        if let Some(i) = a.intersect(&b) {
            prop_assert!(!i.is_empty());
            prop_assert!(inside(&i, &a));
            prop_assert!(inside(&i, &b));
        }
    }

    #[test]
    fn from_points_is_symmetric(a in point(), b in point()) {
        prop_assert_eq!(Rect::from_points(a, b), Rect::from_points(b, a));
        let r = Rect::from_points(a, b);
        prop_assert!(r.contains(a) && r.contains(b));
    }

    #[test]
    fn clamp_result_is_inside_non_empty_bounds(r in rect(), bounds in rect()) {
        prop_assume!(!bounds.is_empty());
        prop_assert!(inside(&r.clamp_to(&bounds), &bounds));
    }
}
