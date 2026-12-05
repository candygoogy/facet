//! Property tests for freeform paths.

use proptest::prelude::*;
use snip_geometry::{FreeformPath, Point};

proptest! {
    #[test]
    fn mask_matches_contains_for_any_shape(
        points in prop::collection::vec((-40i32..40, -40i32..40), 0..12),
    ) {
        let mut f = FreeformPath::new();
        for &(x, y) in &points {
            f.push(Point { x, y });
        }
        let Some(path) = f.close() else { return Ok(()) };
        let b = path.bounds();
        let mask = path.mask();
        prop_assert_eq!(mask.size, b.size());
        for y in b.top..b.bottom {
            for x in b.left..b.right {
                let alpha = mask.pixel((x - b.left) as u32, (y - b.top) as u32).map(|px| px[3]);
                let expected = if path.contains(Point { x, y }) { 255 } else { 0 };
                prop_assert_eq!(alpha, Some(expected), "pixel {},{}", x, y);
            }
        }
    }
}
