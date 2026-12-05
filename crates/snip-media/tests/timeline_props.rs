//! Properties of the timeline maths and the marks.

use proptest::prelude::*;
use snip_geometry::Size;
use snip_media::marks::{MARKS_MIN, draw_marks, read_counter, read_stripe};
use snip_media::*;

proptest! {
    #[test]
    fn media_time_never_decreases(events in proptest::collection::vec((0u8..3, 0i64..50_000_000), 0..40)) {
        let mut c = PauseClock::start(0);
        let mut t = 0i64;
        let mut last = 0i64;
        for (kind, dt) in events {
            t += dt;
            match kind { 0 => c.pause(t), 1 => c.resume(t), _ => {} }
            if let Some(m) = c.media_time(t) {
                prop_assert!(m >= last);
                last = m;
            }
        }
    }

    #[test]
    fn frame_numbers_agree(t in 0i64..(4 * 3600 * TICKS_PER_SECOND), fps in 1u8..=255) {
        let n = nearest_frame(t, fps);
        // A time is within half a frame of its frame's start.
        prop_assert!((time_of(n, fps) - t).abs() <= frame_duration(fps) / 2 + 1);
        // `t` lies between the previous frame's last time and its own frame's.
        prop_assert!(t <= last_time_of(n, fps));
        prop_assert!(n == 0 || t > last_time_of(n - 1, fps));
        // So a clip `t` long counts the frames more than half in it: those numbered below `n`.
        prop_assert_eq!(frame_count(t, fps), n);
        // A clip of whole frames counts them all.
        prop_assert_eq!(frame_count(time_of(n, fps), fps), n);
    }

    #[test]
    fn fps_from_any_ratio(num: u32, den: u32) {
        match fps_from_ratio(num, den) {
            None => prop_assert!(num == 0 || den == 0),
            Some(f) => {
                prop_assert!(num > 0 && den > 0 && f >= 1);
                let exact = f64::from(num) / f64::from(den);
                prop_assert!(f == 255 || f == 1 || (f64::from(f) - exact).abs() <= 0.5);
            }
        }
    }

    #[test]
    fn gif_size_fits(w in 2u32..8000, h in 2u32..8000, width in prop::sample::select(GIF_WIDTHS.to_vec())) {
        let s = gif_size(Size { w, h }, width);
        prop_assert!(s.w <= w && s.h <= h);
        prop_assert!(s.w >= 2 && s.h >= 2 && s.w.is_multiple_of(2) && s.h.is_multiple_of(2));
    }

    #[test]
    fn gif_frames_increase(total in 0u64..20_000, src in prop::sample::select(vec![24u8, 30, 60]), gif in prop::sample::select(vec![12u8, 24])) {
        prop_assume!(gif <= src);
        let f = gif_frames(total, src, gif, GIF_MAX_SECONDS);
        prop_assert!(f.windows(2).all(|p| p[0] < p[1]));
        prop_assert!(f.iter().all(|&x| x < total));
    }

    #[test]
    fn gif_delays_sum(n in 1usize..40, fps in prop::sample::select(vec![12u8, 24])) {
        let d = gif_delays(n * usize::from(fps), fps);
        prop_assert_eq!(d.iter().map(|&x| u32::from(x)).sum::<u32>(), n as u32 * 100);
    }

    #[test]
    fn marks_round_trip(n in 0u64..(1 << 20), stripe: bool) {
        let stride = MARKS_MIN.w as usize * 4;
        let mut b = vec![128u8; stride * MARKS_MIN.h as usize];
        draw_marks(&mut b, stride, MARKS_MIN, n, stripe);
        prop_assert_eq!(read_counter(&b, stride), Some(n));
        prop_assert_eq!(read_stripe(&b, stride, MARKS_MIN.w), stripe);
    }
}
