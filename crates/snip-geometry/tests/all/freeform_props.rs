//! Property tests for freeform paths.

use proptest::prelude::*;
use snip_geometry::{Bitmap, FreeformPath, Point};

proptest! {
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
