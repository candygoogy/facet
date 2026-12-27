//! Frame and time maths, pause handling, trim and GIF sampling. Pure.

#![forbid(unsafe_code)]

use snip_geometry::Size;

/// 100-nanosecond units, as Media Foundation uses.
pub type Ticks = i64;
/// Ticks in one second.
pub const TICKS_PER_SECOND: Ticks = 10_000_000;
/// A recording shorter than this is too short to keep.
pub const TOO_SHORT: Ticks = TICKS_PER_SECOND / 2;

/// Length of one frame at `fps` (rounded down).
pub fn frame_duration(fps: u8) -> Ticks {
    let d = TICKS_PER_SECOND / Ticks::from(fps.max(1));
    debug_assert!(d > 0);
    d
}

/// Frame rate used when a clip names none.
pub const FALLBACK_FPS: u8 = 30;

/// Whole frames a second from a `num / den` rate (`MF_MT_FRAME_RATE`): rounded, at least 1 and
/// at most 255; `None` when either part is 0 (no rate).
pub fn fps_from_ratio(num: u32, den: u32) -> Option<u8> {
    if num == 0 || den == 0 {
        return None;
    }
    let fps = (u64::from(num) + u64::from(den) / 2) / u64::from(den);
    Some(fps.clamp(1, 255) as u8)
}

/// The number of a frame stored at `t`: the nearest frame start. The recorder keeps at most
/// one frame per number, and a container may store a frame a tick before its start.
///
/// Frame `n` of a clip is the last frame stored whose number is at most `n`: trim keeps it as
/// frame `n`, the player shows it for frame `n` and a GIF takes it for that time.
pub fn nearest_frame(t: Ticks, fps: u8) -> u64 {
    let ticks = t.max(0) as u64;
    let rate = u64::from(fps.max(1));
    let second = TICKS_PER_SECOND as u64;
    // Even at 255 fps the rounded numerator fits for over 200 years.
    if ticks <= (u64::MAX - second / 2) / u64::from(u8::MAX) {
        (ticks * rate + second / 2) / second
    } else {
        // For the full signed tick range only the numerator needs more bits.
        ((u128::from(ticks) * u128::from(rate) + u128::from(second / 2)) / u128::from(second))
            as u64
    }
}

/// Frames in a clip `duration` long: the number a frame starting at its end would have
/// (rounded, so a sound track a little longer than the video adds none).
pub fn frame_count(duration: Ticks, fps: u8) -> u64 {
    nearest_frame(duration, fps)
}

/// Time at which `frame` starts (rounded up, so `nearest_frame(time_of(f)) == f`).
pub fn time_of(frame: u64, fps: u8) -> Ticks {
    let fps = i128::from(fps.max(1));
    let tps = i128::from(TICKS_PER_SECOND);
    let t = (i128::from(frame) * tps + fps - 1) / fps;
    let out = Ticks::try_from(t).unwrap_or(Ticks::MAX);
    debug_assert!(out >= 0, "frame start time must be non-negative");
    out
}

/// The last time numbered `frame` (half a frame after its start, less a tick). A paused seek
/// there shows the last frame stored with a number at most `frame`: frame `frame`.
pub fn last_time_of(frame: u64, fps: u8) -> Ticks {
    let fps_i = i128::from(fps.max(1));
    let tps = i128::from(TICKS_PER_SECOND);
    // The first time numbered `frame + 1`, the least t with t * fps + tps / 2 >= (frame + 1) * tps.
    let next = ((i128::from(frame) + 1) * tps - tps / 2 + fps_i - 1) / fps_i;
    let out = Ticks::try_from(next - 1).unwrap_or(Ticks::MAX);
    debug_assert!(out >= 0, "frame end time must be non-negative");
    debug_assert!(out >= time_of(frame, fps));
    out
}

/// Bits per second for a recording: width * height * fps * 0.07, within 2 to 60 Mbit/s.
pub fn bitrate_bps(s: Size, fps: u8) -> u32 {
    let raw = u64::from(s.w) * u64::from(s.h) * u64::from(fps) * 7 / 100;
    raw.clamp(2_000_000, 60_000_000) as u32
}

/// Maps capture time to media time, leaving out paused spans.
#[derive(Debug, Clone)]
pub struct PauseClock {
    start: Ticks,
    paused_total: Ticks,
    paused_since: Option<Ticks>,
}

impl PauseClock {
    /// A running clock whose media time 0 is capture time `at`.
    pub fn start(at: Ticks) -> PauseClock {
        PauseClock {
            start: at,
            paused_total: 0,
            paused_since: None,
        }
    }

    /// Pause at `at`. Does nothing when already paused.
    pub fn pause(&mut self, at: Ticks) {
        if self.paused_since.is_none() {
            self.paused_since = Some(at.max(self.start));
        }
    }

    /// Resume at `at`. Does nothing when not paused.
    pub fn resume(&mut self, at: Ticks) {
        if let Some(since) = self.paused_since.take() {
            self.paused_total += (at - since).max(0);
            debug_assert!(self.paused_total >= 0, "paused_total must be non-negative");
        }
    }

    /// Media time of `capture_time`; `None` while paused.
    pub fn media_time(&self, capture_time: Ticks) -> Option<Ticks> {
        if self.paused_since.is_some() {
            return None;
        }
        debug_assert!(self.paused_total >= 0, "paused_total must be non-negative");
        let t = (capture_time - self.start - self.paused_total).max(0);
        debug_assert!(t >= 0, "media time must be non-negative");
        Some(t)
    }

    /// Whether the clock is paused.
    pub fn is_paused(&self) -> bool {
        self.paused_since.is_some()
    }
}

/// A span of frames, both ends inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimRange {
    /// First frame kept.
    pub first: u64,
    /// Last frame kept.
    pub last: u64,
}

/// `first <= last < total_frames`.
pub fn valid_trim(r: TrimRange, total_frames: u64) -> bool {
    let valid = r.first <= r.last && r.last < total_frames;
    debug_assert!(!valid || (r.first <= r.last && total_frames > 0));
    valid
}

/// GIF quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GifQuality {
    /// 24 frames a second.
    High,
    /// 12 frames a second.
    Low,
}

impl GifQuality {
    /// Frames a second.
    pub fn fps(self) -> u8 {
        match self {
            GifQuality::High => 24,
            GifQuality::Low => 12,
        }
    }
}

/// The quality Snipping Tool shows by default.
pub const GIF_DEFAULT_QUALITY: GifQuality = GifQuality::High;
/// The widths offered for a GIF (Facet's choice).
pub const GIF_WIDTHS: [u32; 3] = [480, 640, 800];
/// The width chosen by default.
pub const GIF_DEFAULT_WIDTH: u32 = 640;
/// The longest GIF, in seconds.
pub const GIF_MAX_SECONDS: u32 = 30;

/// Size of a GIF of `src` at `width`: same aspect ratio, even sides of at least 2, never larger than `src`.
pub fn gif_size(src: Size, width: u32) -> Size {
    let even = |v: u32| (v & !1).max(2);
    if src.w == 0 || src.h == 0 {
        return Size { w: 2, h: 2 };
    }
    let w = even(width.min(src.w));
    let h = (u64::from(src.h) * u64::from(w) + u64::from(src.w) / 2) / u64::from(src.w);
    let h = even(u32::try_from(h).unwrap_or(u32::MAX).min(src.h));
    Size { w, h }
}

/// Source frame for each GIF frame k: `floor(k * src_fps / gif_fps)`, up to `max_seconds`.
pub fn gif_frames(total: u64, src_fps: u8, gif_fps: u8, max_seconds: u32) -> Vec<u64> {
    if gif_fps == 0 {
        return Vec::new();
    }
    let limit = u64::from(max_seconds) * u64::from(gif_fps);
    let frames: Vec<u64> = (0..limit)
        .map(|k| k * u64::from(src_fps) / u64::from(gif_fps))
        .take_while(|&f| f < total)
        .collect();
    debug_assert!(
        frames.windows(2).all(|w| w[0] <= w[1]),
        "gif frame indices must be monotonic"
    );
    debug_assert!(
        frames.iter().all(|&f| f < total),
        "gif frame index must be below total"
    );
    frames
}

/// Frame delays in hundredths of a second; the total keeps the time.
pub fn gif_delays(count: usize, gif_fps: u8) -> Vec<u16> {
    let fps = u64::from(gif_fps.max(1));
    let at = |k: u64| (k * 200 + fps) / (2 * fps);
    (0..count as u64)
        .map(|k| u16::try_from(at(k + 1) - at(k)).unwrap_or(u16::MAX))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Ticks = TICKS_PER_SECOND;

    #[test]
    fn nearest_frame_rounds_to_the_nearest_start() {
        // The MP4 time scale stores frame 503 a tick before its start.
        assert_eq!(nearest_frame(time_of(503, 60) - 1, 60), 503);
        assert_eq!(nearest_frame(time_of(503, 60) + 80_000, 60), 503);
        assert_eq!(nearest_frame(time_of(503, 60) - 90_000, 60), 502);
        assert_eq!(nearest_frame(-5, 60), 0);
    }

    #[test]
    fn nearest_frame_keeps_rounding_across_the_wide_numerator_boundary() {
        let second = TICKS_PER_SECOND as u64;
        let limit = ((u64::MAX - second / 2) / 255) as Ticks;
        for fps in 0..=u8::MAX {
            for t in [Ticks::MIN, 0, limit - 1, limit, limit + 1, Ticks::MAX] {
                let n = i128::from(t.max(0)) * i128::from(fps.max(1));
                let rounded = (n + i128::from(second / 2)) / i128::from(second);
                assert_eq!(nearest_frame(t, fps), rounded as u64);
            }
        }
    }

    #[test]
    fn last_time_is_the_end_of_the_frames_number() {
        assert_eq!(last_time_of(0, 60), 83_333);
        assert_eq!(nearest_frame(last_time_of(503, 60), 60), 503);
        assert_eq!(nearest_frame(last_time_of(503, 60) + 1, 60), 504);
        // A frame stored 3/8 of a frame late is still frame 7; the seek there shows it.
        assert!(time_of(7, 60) + frame_duration(60) * 3 / 8 <= last_time_of(7, 60));
    }

    #[test]
    fn comparing_a_sample_with_the_last_tick_keeps_exactly_the_trimmed_frames() {
        for fps in 0..=u8::MAX {
            for last in [0, 1, 7, 503, 216_000, u64::MAX] {
                let end = last_time_of(last, fps);
                for t in [
                    Ticks::MIN,
                    -1,
                    0,
                    end - 1,
                    end,
                    end.saturating_add(1),
                    Ticks::MAX,
                ] {
                    assert_eq!(t <= end, nearest_frame(t, fps) <= last);
                }
            }
        }
    }

    #[test]
    fn fps_from_ratios() {
        assert_eq!(fps_from_ratio(60, 1), Some(60));
        assert_eq!(fps_from_ratio(30_000, 1001), Some(30));
        assert_eq!(fps_from_ratio(60_000, 1001), Some(60));
        assert_eq!(fps_from_ratio(1, 3), Some(1));
        assert_eq!(fps_from_ratio(1000, 1), Some(255));
        assert_eq!(fps_from_ratio(u32::MAX, 1), Some(255));
        assert_eq!(fps_from_ratio(0, 1), None);
        assert_eq!(fps_from_ratio(60, 0), None);
    }

    #[test]
    fn bitrate_examples() {
        assert_eq!(bitrate_bps(Size { w: 1920, h: 1080 }, 60), 8_709_120);
        assert_eq!(bitrate_bps(Size { w: 3840, h: 2160 }, 60), 34_836_480);
        assert_eq!(bitrate_bps(Size { w: 64, h: 64 }, 30), 2_000_000);
    }

    #[test]
    fn double_pause_and_double_resume_are_harmless() {
        let mut c = PauseClock::start(0);
        c.resume(S);
        c.pause(2 * S);
        assert!(c.is_paused());
        assert_eq!(c.media_time(3 * S), None);
        c.pause(3 * S);
        c.resume(5 * S);
        assert_eq!(c.media_time(6 * S), Some(3 * S));
        c.resume(6 * S);
        assert_eq!(c.media_time(6 * S), Some(3 * S));
    }

    #[test]
    fn trim_validity() {
        assert!(valid_trim(TrimRange { first: 0, last: 0 }, 1));
        assert!(!valid_trim(TrimRange { first: 5, last: 4 }, 10));
        assert!(!valid_trim(TrimRange { first: 0, last: 10 }, 10));
    }

    #[test]
    fn gif_size_examples() {
        assert_eq!(
            gif_size(Size { w: 1920, h: 1080 }, 640),
            Size { w: 640, h: 360 }
        );
        assert_eq!(
            gif_size(Size { w: 300, h: 200 }, 640),
            Size { w: 300, h: 200 }
        );
        assert_eq!(
            gif_size(Size { w: 1001, h: 777 }, 480),
            Size { w: 480, h: 372 }
        );
    }

    /// High from a 60 s clip at 60 fps, Low from a 40 s one at 30: both stop at 30 s.
    #[test]
    fn gif_frames_pick_and_stop_at_30_seconds() {
        for (total, src, gif, len, head) in [
            (60 * 60, 60, 24, 720, &[0u64, 2, 5, 7][..]),
            (30 * 40, 30, 12, 360, &[0, 2, 5][..]),
        ] {
            let f = gif_frames(total, src, gif, 30);
            assert_eq!(f.len(), len, "{src} -> {gif}");
            assert_eq!(&f[..head.len()], head, "{src} -> {gif}");
            assert!(f.last().is_some_and(|&l| l < 30 * u64::from(src)));
        }
    }

    #[test]
    fn gif_delays_keep_time() {
        let d = gif_delays(24, 24);
        assert_eq!(d.iter().map(|&x| u32::from(x)).sum::<u32>(), 100);
        assert!(d.iter().all(|&x| x == 4 || x == 5));
        let d = gif_delays(12, 12);
        assert_eq!(d.iter().map(|&x| u32::from(x)).sum::<u32>(), 100);
        assert!(d.iter().all(|&x| x == 8 || x == 9));
    }
}
