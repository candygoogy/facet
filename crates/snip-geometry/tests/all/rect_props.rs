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

#[test]
fn add_part_does_not_overflow_on_near_limit_rectangles() {
    let mut parts = Vec::new();
    let rects = [
        Rect {
            left: i32::MIN,
            top: i32::MIN,
            right: i32::MAX - 10,
            bottom: i32::MAX - 10,
        },
        Rect {
            left: i32::MIN + 5,
            top: i32::MIN + 5,
            right: i32::MAX - 5,
            bottom: i32::MAX - 5,
        },
        Rect {
            left: i32::MIN + 10,
            top: i32::MIN + 10,
            right: i32::MAX,
            bottom: i32::MAX,
        },
    ];
    for r in rects {
        snip_geometry::add_part(&mut parts, r, 2);
    }
    assert!(parts.len() <= 2);
    let covered = parts.iter().fold(Rect::default(), |acc, r| acc.union(r));
    for r in rects {
        assert_eq!(covered.intersect(&r), Some(r));
    }
}

#[test]
fn seeded_dip_roundtrip_rectf_whole_pixels_and_rect_edge_invariants() {
    use snip_geometry::{RectF, add_part, dip_to_px};

    let seed: u64 = 0xD190_5CA1_2026_1229;
    let mut state = seed;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let scales = [100u32, 125, 150, 175, 200, 225, 250, 300];

    for case in 0..500usize {
        let scale = scales[case % scales.len()];
        let px = -100_000i32 + (next_u64() as i32).rem_euclid(200_001);
        // Round-trip: screen px -> DIP -> screen px stays exact across 100..=300%.
        let dip = (f64::from(px) * 100.0 / f64::from(scale)) as f32;
        assert_eq!(
            dip_to_px(dip, scale),
            px,
            "seed={seed:#x} case={case}: dip_to_px roundtrip failed for px={px} scale={scale}"
        );
        // Symmetry around zero.
        let dip_val = ((next_u64() as i32).rem_euclid(40_001) - 20_000) as f32 * 0.25;
        assert_eq!(
            dip_to_px(-dip_val, scale),
            -dip_to_px(dip_val, scale),
            "seed={seed:#x} case={case}: dip_to_px symmetry failed for dip={dip_val} scale={scale}"
        );
        // Monotonicity in scale for non-negative DIPs.
        let pos_dip = dip_val.abs();
        let next_scale = scales[(case % (scales.len() - 1)) + 1];
        let prev_scale = scales[case % (scales.len() - 1)];
        assert!(
            dip_to_px(pos_dip, prev_scale) <= dip_to_px(pos_dip, next_scale),
            "seed={seed:#x} case={case}: dip_to_px not monotonic for {pos_dip}"
        );

        // RectF::from(Rect).whole_pixels() == r for non-reversed rects within +/-2^24.
        let l = -500_000i32 + (next_u64() as i32).rem_euclid(1_000_000);
        let t = -500_000i32 + (next_u64() as i32).rem_euclid(1_000_000);
        let w = (next_u64() as i32).rem_euclid(50_000);
        let h = (next_u64() as i32).rem_euclid(50_000);
        let r = Rect {
            left: l,
            top: t,
            right: l + w,
            bottom: t + h,
        };
        assert_eq!(
            RectF::from(r).whole_pixels(),
            r,
            "seed={seed:#x} case={case}: RectF roundtrip failed for {r:?}"
        );

        // Reversed RectF normalizes via whole_pixels and covers all corners.
        let rf = RectF {
            left: (l + w) as f32 + 0.3,
            top: (t + h) as f32 + 0.7,
            right: l as f32 - 0.2,
            bottom: t as f32 - 0.6,
        };
        let wp = rf.whole_pixels();
        assert!(wp.left <= wp.right && wp.top <= wp.bottom);
        assert!(f64::from(wp.left) <= f64::from(rf.left.min(rf.right)));
        assert!(f64::from(wp.right) >= f64::from(rf.left.max(rf.right)));
        assert!(f64::from(wp.top) <= f64::from(rf.top.min(rf.bottom)));
        assert!(f64::from(wp.bottom) >= f64::from(rf.top.max(rf.bottom)));
    }

    // Seeded add_part coverage and cap invariant including reversed/empty and negative rects.
    for case in 0..80usize {
        let cap = (case % 5) + 1;
        let mut parts = Vec::new();
        let mut added = Vec::new();
        for _ in 0..12 {
            let l = -10_000i32 + (next_u64() as i32).rem_euclid(20_000);
            let t = -10_000i32 + (next_u64() as i32).rem_euclid(20_000);
            let w = -50i32 + (next_u64() as i32).rem_euclid(500);
            let h = -50i32 + (next_u64() as i32).rem_euclid(500);
            let r = Rect {
                left: l,
                top: t,
                right: l + w,
                bottom: t + h,
            };
            add_part(&mut parts, r, cap);
            if !r.is_empty() {
                added.push(r);
            }
            assert!(
                parts.len() <= cap,
                "seed={seed:#x} case={case}: len {} > cap {cap}",
                parts.len()
            );
        }
        for r in added {
            assert!(
                parts.iter().any(|p| p.intersect(&r) == Some(r)),
                "seed={seed:#x} case={case}: added rect {r:?} not wholly covered by any part {parts:?}"
            );
        }
    }
}
