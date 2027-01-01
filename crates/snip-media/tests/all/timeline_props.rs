//! Properties of the timeline maths and the marks.

use proptest::prelude::*;
use snip_geometry::Size;
use snip_media::marks::{MARKS_MIN, draw_marks, read_counter, read_stripe};
use snip_media::*;

proptest! {
    #[test]
    fn gif_frames_increase(total in 0u64..20_000, src in prop::sample::select(vec![24u8, 30, 60]), gif in prop::sample::select(vec![12u8, 24])) {
        prop_assume!(gif <= src);
        let f = gif_frames(total, src, gif);
        prop_assert!(f.windows(2).all(|p| p[0] < p[1]));
        prop_assert!(f.iter().all(|&x| x < total));
    }
}
