//! Property tests for `Rect`.

use proptest::prelude::*;
use snip_geometry::Rect;

/// Any rectangle, including empty ones (right <= left or bottom <= top).
fn rect() -> impl Strategy<Value = Rect> {
    (-5000i32..5000, -5000i32..5000, -100i32..5000, -100i32..5000).prop_map(|(l, t, w, h)| Rect {
        left: l,
        top: t,
        right: l + w,
        bottom: t + h,
    })
}

proptest! {
    #[test]
    fn intersect_is_commutative(a in rect(), b in rect()) {
        prop_assert_eq!(a.intersect(&b), b.intersect(&a));
    }
}

#[test]
fn pixel_round_trips_and_capped_damage_preserve_coverage() {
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
