//! Property tests for freeform paths.

use proptest::prelude::*;
use snip_geometry::{Bitmap, FreeformPath, Point};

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
        let mut mask = Bitmap::new(b.size());
        path.for_each_span(|row, from, to| {
            let start = row * b.width() as usize;
            mask.bgra[(start + from) * 4..(start + to) * 4].fill(255);
        });
        prop_assert_eq!(mask.size, b.size());
        for y in b.top..b.bottom {
            for x in b.left..b.right {
                let alpha = mask.pixel((x - b.left) as u32, (y - b.top) as u32).map(|px| px[3]);
                let expected = if path.contains(Point { x, y }) { 255 } else { 0 };
                prop_assert_eq!(alpha, Some(expected), "pixel {},{}", x, y);
            }
        }
    }

    /// Many edges cross a row at once here, and the runs outside are cleared whole: the
    /// pixels kept are still just those `contains` finds, in a buffer of any length.
    #[test]
    fn clear_outside_keeps_just_the_pixels_inside(
        points in prop::collection::vec((-40i32..40, -40i32..40), 0..48),
        extra in 0usize..9,
        short in 0usize..9,
    ) {
        let mut f = FreeformPath::new();
        for &(x, y) in &points {
            f.push(Point { x, y });
        }
        let Some(path) = f.close() else { return Ok(()) };
        let b = path.bounds();
        let width = b.width() as usize;
        let whole = width * b.height() as usize * 4;
        for len in [whole, whole + extra, whole.saturating_sub(short)] {
            let mut bgra = vec![0xabu8; len];
            path.clear_outside(&mut bgra);
            for (i, px) in bgra.chunks(4).enumerate() {
                let at = Point {
                    x: b.left + (i % width) as i32,
                    y: b.top + (i / width) as i32,
                };
                // Past the pixels of the bounds, and a pixel cut short, stay as they were.
                let kept = i * 4 + 4 > whole || px.len() < 4 || path.contains(at);
                let expected = if kept { 0xab } else { 0 };
                prop_assert!(px.iter().all(|&v| v == expected), "pixel {:?}, length {}", at, len);
            }
        }
    }
}

#[test]
fn for_each_span_does_not_overflow_on_wide_negative_to_positive_shape() {
    let mut f = FreeformPath::new();
    f.push(Point {
        x: -1_500_000_000,
        y: 0,
    });
    f.push(Point {
        x: 1_500_000_000,
        y: 0,
    });
    f.push(Point { x: 0, y: 4 });
    let path = f.close().expect("valid triangle");
    let mut spans = 0usize;
    path.for_each_span(|row, from, to| {
        assert!(row < 5);
        assert!(from < to);
        assert!(to <= path.bounds().width() as usize);
        spans += 1;
    });
    assert!(spans > 0);
}
