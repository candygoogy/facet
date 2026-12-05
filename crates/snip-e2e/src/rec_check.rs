//! What `harness rec-test` and the recording e2e cases judge in a clip, kept pure so it is
//! tested offscreen: dropped frames read from the pattern's frame counter, the pass marks of
//! the recording targets, the kill test's mark, the result lines and the result file's name.
//!
//! Dropped frames: the pattern's counter advances once per pattern frame; a recording at
//! `record_fps` sees one number every `step` ([`counter_step`], from the rate the pattern
//! really ran at, so not always a whole number). Over the counters the clip shows,
//! `span = last - first`, the clip should hold `span / step + 1` frames; it holds
//! `span - counter_gaps + 1` different ones (an unreadable counter counts as missing, a
//! repeated frame as nothing new). What is short is dropped.

use snip_geometry::Size;
use snip_media::{ClipReport, TICKS_PER_SECOND};

/// Sound and picture may be this far apart.
pub const MAX_OFFSET_MS: f32 = 40.0;

/// The recordings `rec-test` makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecCase {
    /// The primary monitor, full screen, at 60 frames a second.
    Full60,
    /// The primary monitor, full screen, at 30 frames a second.
    Full30,
    /// A 1920 by 1080 zone at 60 frames a second.
    Zone60,
}

impl RecCase {
    /// Every case, in the order they run.
    pub const ALL: [RecCase; 3] = [RecCase::Full60, RecCase::Full30, RecCase::Zone60];

    /// Its name in the results.
    pub fn name(self) -> &'static str {
        match self {
            RecCase::Full60 => "full screen at 60",
            RecCase::Full30 => "full screen at 30",
            RecCase::Zone60 => "1920x1080 zone at 60",
        }
    }

    /// The recording's frames per second (`[recording] fps`).
    pub fn fps(self) -> u8 {
        match self {
            RecCase::Full30 => 30,
            RecCase::Full60 | RecCase::Zone60 => 60,
        }
    }

    /// Dropped frames must stay under this percentage (under 1 % at 4K 60, under
    /// 0.1 % for a 1080p zone at 60). No target is set for 30 frames a second; the 4K 60
    /// mark is used, as 30 is an option of the same recording.
    pub fn max_dropped_percent(self) -> f64 {
        match self {
            RecCase::Full60 | RecCase::Full30 => 1.0,
            RecCase::Zone60 => 0.1,
        }
    }
}

/// The pattern's frame rate the dropped-frame count is made for: the 60 a second the pattern
/// runs at on a 60, 120 or 240 Hz primary monitor.
pub const PATTERN_FPS: u32 = 60;

/// Why `rec-test` refuses to run with the pattern at `pattern_fps` on a `refresh_hz`
/// primary monitor, `None` at [`PATTERN_FPS`]: at any other rate a recording at 60 or 30 sees
/// counters that do not step evenly, and the dropped frames would be wrong.
pub fn pattern_rate_refusal(refresh_hz: u32, pattern_fps: u32) -> Option<String> {
    (pattern_fps != PATTERN_FPS).then(|| {
        format!(
            "the pattern runs at {pattern_fps} frames a second on this {refresh_hz} Hz primary \
             monitor, and the dropped-frame count needs {PATTERN_FPS}: set the primary monitor \
             to 60, 120 or 240 Hz and run again"
        )
    })
}

/// The picture size a clip of `case` must have: the primary monitor's (`primary`, in
/// pixels) full screen, 1920 by 1080 for the zone; an odd side loses its last pixel.
pub fn expected_size(case: RecCase, primary: Size) -> Size {
    let even = |n: u32| n & !1;
    match case {
        RecCase::Full60 | RecCase::Full30 => Size {
            w: even(primary.w),
            h: even(primary.h),
        },
        RecCase::Zone60 => Size { w: 1920, h: 1080 },
    }
}

/// How many pattern frames go by per recorded frame: the pattern's rate (as it really ran:
/// about 53 a second at full screen under variable refresh, not the nominal 60) over the
/// recording's, at least 1. A recording faster than the pattern sees every number.
pub fn counter_step(pattern_fps: f64, record_fps: u32) -> f64 {
    if record_fps == 0 {
        return 1.0;
    }
    (pattern_fps / f64::from(record_fps)).max(1.0)
}

/// The frames a clip should hold and those it lacks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dropped {
    /// Frames the counters' span asks for.
    pub expected: u64,
    /// Frames missing among them.
    pub dropped: u64,
}

impl Dropped {
    /// `dropped` as a percentage of `expected`.
    pub fn percent(&self) -> f64 {
        if self.expected == 0 {
            return 100.0;
        }
        self.dropped as f64 * 100.0 / self.expected as f64
    }
}

/// The clip's dropped frames, from its counters (see the module's notes); `None` when no
/// counter could be read, or the last is before the first.
pub fn dropped_frames(r: &ClipReport, step: f64) -> Option<Dropped> {
    let (first, last) = (r.first_counter?, r.last_counter?);
    let span = last.checked_sub(first)?;
    let step = step.max(1.0);
    // A hair over the quotient, so a whole one does not round down by a float's error.
    let expected = (span as f64 / step + 1e-9).floor() as u64 + 1;
    let different = (span + 1).saturating_sub(r.counter_gaps);
    Some(Dropped {
        expected,
        dropped: expected.saturating_sub(different),
    })
}

/// Why the clip of `case` fails the recording targets, empty when it passes: dropped frames under the
/// case's mark, sound and picture at most [`MAX_OFFSET_MS`] apart (no tone paired with a
/// stripe fails: nothing was checked), the clip rewritten as a plain MP4 at Stop, and its
/// picture `size` ([`expected_size`]).
pub fn judge(case: RecCase, r: &ClipReport, step: f64, size: Size) -> Vec<String> {
    let mut why = Vec::new();
    if r.size != size {
        why.push(format!(
            "{}x{} pixels, not {}x{}",
            r.size.w, r.size.h, size.w, size.h
        ));
    }
    match dropped_frames(r, step) {
        Some(d) if d.percent() < case.max_dropped_percent() => {}
        Some(d) => why.push(format!(
            "dropped {:.2} %, not under {} %",
            d.percent(),
            case.max_dropped_percent()
        )),
        None => why.push("no frame counter could be read".to_owned()),
    }
    if !r.has_audio {
        why.push("no sound track".to_owned());
    }
    match r.worst_av_offset_ms {
        Some(ms) if ms.abs() <= MAX_OFFSET_MS => {}
        Some(ms) => why.push(format!(
            "sound and picture {ms:+.1} ms apart, over {MAX_OFFSET_MS} ms"
        )),
        None => why.push("no tone heard near a stripe: sound and picture not checked".to_owned()),
    }
    if r.fragmented {
        why.push("still a fragmented MP4: the remux at Stop did not happen".to_owned());
    }
    why
}

/// Why the clip left by a helper ended mid-recording fails, empty when it passes: it opens
/// (`r` is its inspection, or why it did not), it is still the fragmented file, it holds at
/// least `min_seconds`, and Core opened the overlay afterwards (`core`: why not).
pub fn judge_kill(
    r: Result<&ClipReport, &str>,
    min_seconds: f64,
    core: Result<(), &str>,
) -> Vec<String> {
    let mut why = Vec::new();
    match r {
        Ok(r) => {
            if r.frames == 0 {
                why.push("the clip opens but holds no frame".to_owned());
            }
            let held = seconds(r.duration);
            if held < min_seconds {
                why.push(format!("holds {held:.2} s, under {min_seconds} s"));
            }
            if !r.fragmented {
                why.push("not the fragmented file the recording wrote".to_owned());
            }
        }
        Err(e) => why.push(format!("the clip does not open: {e}")),
    }
    if let Err(e) = core {
        why.push(format!("Core afterwards: {e}"));
    }
    why
}

/// Ticks as seconds.
pub fn seconds(ticks: i64) -> f64 {
    ticks as f64 / TICKS_PER_SECOND as f64
}

/// What a clip's inspection found, on one line.
pub fn describe(r: &ClipReport) -> String {
    let counter = |c: Option<u64>| c.map_or("?".to_owned(), |c| c.to_string());
    format!(
        "duration {:.3} s, frames {}, size {}x{}, counter gaps {}, repeated {}, counters {}..{}, \
         audio {}, offset {}, coloured pixels {}, fragmented {}",
        seconds(r.duration),
        r.frames,
        r.size.w,
        r.size.h,
        r.counter_gaps,
        r.repeated,
        counter(r.first_counter),
        counter(r.last_counter),
        if r.has_audio { "yes" } else { "no" },
        r.worst_av_offset_ms
            .map_or("none".to_owned(), |ms| format!("{ms:+.1} ms")),
        r.coloured_pixels,
        if r.fragmented { "yes" } else { "no" },
    )
}

/// The result line of one recording: PASS or FAIL with the reasons, the dropped
/// percentage and the remux time (`None`: not found in the helper's log).
pub fn result_line(
    name: &str,
    why: &[String],
    dropped: Option<Dropped>,
    remux_ms: Option<u64>,
) -> String {
    let verdict = verdict(why);
    let dropped = dropped.map_or("dropped ?".to_owned(), |d| {
        format!(
            "dropped {:.3} % ({} of {})",
            d.percent(),
            d.dropped,
            d.expected
        )
    });
    let remux = remux_ms.map_or("remux ?".to_owned(), |ms| format!("remux {ms} ms"));
    format!("{verdict} {name}: {dropped}, {remux}")
}

/// `PASS`, or `FAIL` with the reasons.
pub fn verdict(why: &[String]) -> String {
    if why.is_empty() {
        "PASS".to_owned()
    } else {
        format!("FAIL ({})", why.join("; "))
    }
}

/// The number after `key=` in a log line written by `tracing` (`remux_ms=850`).
pub fn field_u64(line: &str, key: &str) -> Option<u64> {
    let at = line
        .match_indices(key)
        .map(|(i, _)| i)
        .find(|&i| i == 0 || line.as_bytes()[i - 1] == b' ')?;
    let rest = line[at + key.len()..].strip_prefix('=')?;
    let digits: &str = &rest[..rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len())];
    digits.parse().ok()
}

/// The result file's name for a run started at this local time:
/// `stage-5-rec-<yyyymmdd-hhmm>.txt`.
pub fn result_name(year: u16, month: u16, day: u16, hour: u16, minute: u16) -> String {
    format!("stage-5-rec-{year:04}{month:02}{day:02}-{hour:02}{minute:02}.txt")
}

#[cfg(test)]
mod tests {
    use super::*;

    const UHD: Size = Size { w: 3840, h: 2160 };

    /// A clean 4K clip of `frames` frames, counters from 100 by `step`.
    fn clip(frames: u64, step: u64) -> ClipReport {
        ClipReport {
            duration: (frames as i64) * TICKS_PER_SECOND / 60,
            frames,
            size: Size { w: 3840, h: 2160 },
            counter_gaps: (frames - 1) * (step - 1),
            repeated: 0,
            first_counter: Some(100),
            last_counter: Some(100 + (frames - 1) * step),
            has_audio: true,
            worst_av_offset_ms: Some(12.5),
            coloured_pixels: 0,
            fragmented: false,
        }
    }

    #[test]
    fn steps_follow_the_rates() {
        assert_eq!(counter_step(60.0, 60), 1.0);
        assert_eq!(counter_step(60.0, 30), 2.0);
        assert_eq!(counter_step(72.0, 60), 1.2);
        assert_eq!(counter_step(52.8, 60), 1.0);
        assert_eq!(counter_step(60.0, 0), 1.0);
    }

    #[test]
    fn dropped_frames_count_what_the_counters_lack() {
        assert_eq!(
            dropped_frames(&clip(1000, 1), 1.0),
            Some(Dropped {
                expected: 1000,
                dropped: 0
            })
        );
        // At 30 a second the clip sees every other number: nothing is dropped.
        assert_eq!(
            dropped_frames(&clip(1000, 2), 2.0).map(|d| d.dropped),
            Some(0)
        );
        // 0, 2, 4, 8, 10 at step 2: 6 was dropped.
        let mut r = clip(5, 2);
        (r.first_counter, r.last_counter, r.counter_gaps) = (Some(0), Some(10), 6);
        assert_eq!(
            dropped_frames(&r, 2.0),
            Some(Dropped {
                expected: 6,
                dropped: 1
            })
        );
        // Five numbers missing at 60: five dropped.
        let mut r = clip(995, 1);
        (r.last_counter, r.counter_gaps) = (Some(1099), 5);
        assert_eq!(dropped_frames(&r, 1.0).map(|d| d.dropped), Some(5));
        // No counter read: nothing to say.
        let mut r = clip(10, 1);
        r.first_counter = None;
        assert_eq!(dropped_frames(&r, 1.0), None);
    }

    #[test]
    fn spec_marks_pass_and_fail() {
        assert!(judge(RecCase::Full60, &clip(1000, 1), 1.0, UHD).is_empty());
        assert!(judge(RecCase::Full30, &clip(1000, 2), 2.0, UHD).is_empty());
        // 9 dropped of 1000 passes at 4K 60, fails the zone's 0.1 %.
        let mut r = clip(991, 1);
        (r.last_counter, r.counter_gaps) = (Some(1099), 9);
        assert!(judge(RecCase::Full60, &r, 1.0, UHD).is_empty());
        assert_eq!(judge(RecCase::Zone60, &r, 1.0, UHD).len(), 1);
        // 1 dropped of 1000 is 0.1 %: not under it.
        let mut r = clip(999, 1);
        (r.last_counter, r.counter_gaps) = (Some(1099), 1);
        assert_eq!(judge(RecCase::Zone60, &r, 1.0, UHD).len(), 1);
        // 10 of 1000 is 1 %: not under it.
        let mut r = clip(990, 1);
        (r.last_counter, r.counter_gaps) = (Some(1099), 10);
        assert_eq!(judge(RecCase::Full60, &r, 1.0, UHD).len(), 1);
    }

    #[test]
    fn sound_must_be_checked_and_in_step() {
        let mut r = clip(600, 1);
        r.worst_av_offset_ms = Some(-40.0);
        assert!(judge(RecCase::Full60, &r, 1.0, UHD).is_empty());
        r.worst_av_offset_ms = Some(40.5);
        assert_eq!(judge(RecCase::Full60, &r, 1.0, UHD).len(), 1);
        // No tone paired: nothing was checked, which fails.
        r.worst_av_offset_ms = None;
        assert_eq!(judge(RecCase::Full60, &r, 1.0, UHD).len(), 1);
        r.has_audio = false;
        assert_eq!(judge(RecCase::Full60, &r, 1.0, UHD).len(), 2);
    }

    #[test]
    fn a_clip_of_another_size_fails() {
        assert_eq!(
            expected_size(RecCase::Full60, Size { w: 2561, h: 1441 }),
            Size { w: 2560, h: 1440 }
        );
        assert_eq!(expected_size(RecCase::Full30, UHD), UHD);
        let zone = expected_size(RecCase::Zone60, UHD);
        assert_eq!(zone, Size { w: 1920, h: 1080 });
        assert_eq!(judge(RecCase::Zone60, &clip(1000, 1), 1.0, zone).len(), 1);
        let mut r = clip(1000, 1);
        r.size = zone;
        assert!(judge(RecCase::Zone60, &r, 1.0, zone).is_empty());
    }

    #[test]
    fn only_a_pattern_at_60_is_counted() {
        assert_eq!(pattern_rate_refusal(240, 60), None);
        let why = pattern_rate_refusal(144, 72).unwrap_or_default();
        assert!(why.contains("72 frames a second") && why.contains("144 Hz"));
    }

    #[test]
    fn a_clip_left_fragmented_after_stop_fails() {
        let mut r = clip(600, 1);
        r.fragmented = true;
        assert_eq!(judge(RecCase::Full60, &r, 1.0, UHD).len(), 1);
    }

    #[test]
    fn the_kill_test_wants_the_fragmented_file_long_enough_and_core_alive() {
        let mut r = clip(1200, 1);
        r.fragmented = true;
        r.duration = 19 * TICKS_PER_SECOND;
        assert!(judge_kill(Ok(&r), 18.0, Ok(())).is_empty());
        r.duration = 17 * TICKS_PER_SECOND;
        assert_eq!(judge_kill(Ok(&r), 18.0, Ok(())).len(), 1);
        r.duration = 19 * TICKS_PER_SECOND;
        r.fragmented = false;
        assert_eq!(judge_kill(Ok(&r), 18.0, Ok(())).len(), 1);
        r.fragmented = true;
        assert_eq!(judge_kill(Ok(&r), 18.0, Err("no overlay")).len(), 1);
        assert_eq!(judge_kill(Err("cannot read"), 18.0, Ok(())).len(), 1);
    }

    #[test]
    fn result_lines() {
        let d = Some(Dropped {
            expected: 2400,
            dropped: 3,
        });
        assert_eq!(
            result_line("full screen at 60", &[], d, Some(850)),
            "PASS full screen at 60: dropped 0.125 % (3 of 2400), remux 850 ms"
        );
        assert_eq!(
            result_line("zone", &["a".to_owned(), "b".to_owned()], None, None),
            "FAIL (a; b) zone: dropped ?, remux ?"
        );
        assert!(describe(&clip(10, 1)).contains("offset +12.5 ms"));
    }

    #[test]
    fn log_fields() {
        let line = "2026-12-03T10:00:00Z  INFO recording saved duration_ms=4000 frames=240 \
                    dropped=2 remux_ms=85";
        assert_eq!(field_u64(line, "remux_ms"), Some(85));
        assert_eq!(field_u64(line, "dropped"), Some(2));
        assert_eq!(field_u64(line, "frames"), Some(240));
        assert_eq!(field_u64(line, "ms"), None);
        assert_eq!(field_u64("x remux_ms=?", "remux_ms"), None);
    }

    #[test]
    fn result_file_name() {
        assert_eq!(
            result_name(2026, 12, 3, 9, 5),
            "stage-5-rec-20261203-0905.txt"
        );
    }
}
