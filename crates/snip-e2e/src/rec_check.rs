//! What `harness rec-test` and the recording e2e cases judge in a clip, kept pure so it is
//! tested offscreen: dropped frames read from the pattern's frame counter, the pass marks of
//! the recording targets, the kill test's mark, the result lines and the result file's name.
//!
//! Dropped frames: the pattern's counter advances once per pattern frame. Between the first
//! frame showing the first counter and the first showing the last, the clip spans `slots`
//! frame slots of the recording's rate and `span + 1` counters (`span = last - first`). It
//! should show a new picture in every slot when the pattern is faster than the recording,
//! and every counter when it is slower: `min(slots, span + 1)` different pictures. It holds
//! `span + 1 - counter_gaps` different ones (an unreadable counter counts as missing, a
//! repeated frame as nothing new). What is short is dropped. Read from the clip's own times,
//! the count does not depend on the rate the pattern ran at, which variable refresh moves
//! during a run (a rate measured outside the clip once made a 30 a second clip with a new
//! picture in every slot look 2 % short).

use snip_geometry::Size;
use snip_media::{ClipReport, TICKS_PER_SECOND, Ticks};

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

/// The span the count covers: the times of the first frame showing the first counter and of
/// the first showing the last, and the frame slots at `fps` between them (both counted).
fn counted_span(r: &ClipReport, fps: u8) -> Option<(Ticks, Ticks, u64)> {
    let (first, last) = (r.first_counter?, r.last_counter?);
    let at = |n: u64| r.marks.0.iter().find(|m| m.1 == Some(n)).map(|m| m.0);
    let (t0, t1) = (at(first)?, at(last)?);
    let per_slot = TICKS_PER_SECOND / i64::from(fps.max(1));
    let slots = u64::try_from(((t1 - t0).max(0) + per_slot / 2) / per_slot).ok()? + 1;
    Some((t0, t1, slots))
}

/// The clip's dropped frames at `fps` frames a second, from its counters and times (see the
/// module's notes); `None` when no counter could be read, or the last is before the first.
pub fn dropped_frames(r: &ClipReport, fps: u8) -> Option<Dropped> {
    let span = r.last_counter?.checked_sub(r.first_counter?)?;
    let (_, _, slots) = counted_span(r, fps)?;
    let expected = slots.min(span + 1);
    let different = (span + 1).saturating_sub(r.counter_gaps);
    Some(Dropped {
        expected,
        dropped: expected.saturating_sub(different),
    })
}

/// When the dropped frames of [`dropped_frames`] happened, in clip time: the frames after
/// which counters are missing when every counter is due (the pattern no faster than the
/// recording), else those that show no new counter or come over a slot and a half after the
/// frame before. Each with the time since the frame before: a slot's length points at the
/// sampling grid, a longer one at a frame that came late.
pub fn drop_times(r: &ClipReport, fps: u8) -> Vec<(Ticks, Ticks)> {
    let (Some(first), Some(last)) = (r.first_counter, r.last_counter) else {
        return Vec::new();
    };
    let Some((t0, t1, slots)) = counted_span(r, fps) else {
        return Vec::new();
    };
    let every_counter = last.saturating_sub(first) < slots;
    let per_slot = TICKS_PER_SECOND / i64::from(fps.max(1));
    let mut prev: Option<(Ticks, u64)> = None;
    let mut out = Vec::new();
    for &(t, c) in r.marks.0.iter().filter(|m| (t0..=t1).contains(&m.0)) {
        let Some(c) = c else { continue };
        if let Some((pt, pc)) = prev {
            let dropped = if every_counter {
                c > pc + 1
            } else {
                c <= pc || 2 * (t - pt) > 3 * per_slot
            };
            if dropped {
                out.push((t, t - pt));
            }
        }
        prev = Some((t, c));
    }
    out
}

/// The most drop times one line lists.
const DROP_TIMES_SHOWN: usize = 12;

/// [`drop_times`] on one line, in seconds, the clip's duration at the end ("none" when
/// there are none): enough to tell drops at the start, the stop or in between.
pub fn drop_times_line(r: &ClipReport, fps: u8) -> String {
    let times = drop_times(r, fps);
    let mut line = if times.is_empty() {
        "none".to_owned()
    } else {
        times
            .iter()
            .take(DROP_TIMES_SHOWN)
            .map(|&(t, after)| format!("{:.3} s (+{:.1} ms)", seconds(t), seconds(after) * 1e3))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if times.len() > DROP_TIMES_SHOWN {
        line.push_str(&format!(" and {} more", times.len() - DROP_TIMES_SHOWN));
    }
    line.push_str(&format!(" (clip {:.3} s)", seconds(r.duration)));
    line
}

/// Why the clip of `case` fails the recording targets, empty when it passes: dropped frames under the
/// case's mark, sound and picture at most [`MAX_OFFSET_MS`] apart (no tone paired with a
/// stripe fails: nothing was checked), the clip rewritten as a plain MP4 at Stop, and its
/// picture `size` ([`expected_size`]).
pub fn judge(case: RecCase, r: &ClipReport, size: Size) -> Vec<String> {
    let mut why = Vec::new();
    if r.size != size {
        why.push(format!(
            "{}x{} pixels, not {}x{}",
            r.size.w, r.size.h, size.w, size.h
        ));
    }
    match dropped_frames(r, case.fps()) {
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
    use snip_media::FrameMarks;

    const UHD: Size = Size { w: 3840, h: 2160 };

    /// A clean 4K clip at `fps` showing `counters`, one frame a slot.
    fn clip_of(fps: u8, counters: &[u64]) -> ClipReport {
        let per_slot = TICKS_PER_SECOND / i64::from(fps);
        let (mut counter_gaps, mut repeated) = (0, 0);
        for w in counters.windows(2) {
            match w[1].cmp(&w[0]) {
                std::cmp::Ordering::Greater => counter_gaps += w[1] - w[0] - 1,
                std::cmp::Ordering::Equal => repeated += 1,
                std::cmp::Ordering::Less => counter_gaps += 1,
            }
        }
        ClipReport {
            duration: counters.len() as i64 * per_slot,
            frames: counters.len() as u64,
            size: UHD,
            counter_gaps,
            repeated,
            first_counter: counters.first().copied(),
            last_counter: counters.last().copied(),
            has_audio: true,
            worst_av_offset_ms: Some(12.5),
            coloured_pixels: 0,
            fragmented: false,
            marks: FrameMarks(
                (0i64..)
                    .zip(counters)
                    .map(|(n, &c)| (n * per_slot, Some(c)))
                    .collect(),
            ),
        }
    }

    /// A clean 4K clip of `frames` frames at 60 a second, counters from 100 by `step`.
    fn clip(frames: u64, step: u64) -> ClipReport {
        let counters: Vec<u64> = (0..frames).map(|n| 100 + n * step).collect();
        clip_of(60, &counters)
    }

    /// `n` counters from 1000 at `per_frame` pattern frames a recorded frame.
    fn counters_at(n: u64, per_frame: f64) -> Vec<u64> {
        (0..n)
            .map(|i| 1000 + (i as f64 * per_frame) as u64)
            .collect()
    }

    /// The times of `dropped_frames`'s drops as frame numbers at `fps`.
    fn drops_at(r: &ClipReport, fps: u8) -> Vec<i64> {
        let per_slot = TICKS_PER_SECOND / i64::from(fps);
        drop_times(r, fps)
            .iter()
            .map(|&(t, after)| {
                assert!(after > 0);
                t / per_slot
            })
            .collect()
    }

    #[test]
    fn dropped_frames_count_what_the_counters_lack() {
        assert_eq!(
            dropped_frames(&clip(1000, 1), 60),
            Some(Dropped {
                expected: 1000,
                dropped: 0
            })
        );
        // 0, 1, 1, 3, 4 at 60, the pattern at 60: 1 repeated, 2 dropped.
        let r = clip_of(60, &[0, 1, 1, 3, 4]);
        assert_eq!(
            dropped_frames(&r, 60),
            Some(Dropped {
                expected: 5,
                dropped: 1
            })
        );
        assert_eq!(drops_at(&r, 60), [3]);
        // A pattern slower than the recording repeats numbers: nothing dropped, unless one is
        // missing.
        let mut slow = counters_at(600, 52.0 / 60.0);
        assert_eq!(
            dropped_frames(&clip_of(60, &slow), 60).map(|d| d.dropped),
            Some(0)
        );
        // Three new numbers in a row from frame 300 on, the middle one shown a frame late.
        let k = (300..)
            .find(|&k| slow[k - 1] + 2 == slow[k + 1])
            .unwrap_or(300);
        slow[k] = slow[k + 1];
        let r = clip_of(60, &slow);
        assert_eq!(dropped_frames(&r, 60).map(|d| d.dropped), Some(1));
        assert_eq!(drops_at(&r, 60), [k as i64]);
        // No counter read: nothing to say.
        let mut r = clip(10, 1);
        r.first_counter = None;
        assert_eq!(dropped_frames(&r, 60), None);
    }

    /// Session 19's full screen at 30: 121 frames, a new counter in each, counters 33..240
    /// with the pattern at 51.75 a second during the clip. Counted at the 50.8 measured
    /// outside the clip, it was 2 of 123 dropped; nothing is.
    #[test]
    fn a_new_picture_in_every_slot_drops_nothing_whatever_the_pattern_rate() {
        let counters: Vec<u64> = (0..121).map(|n| 33 + n * 207 / 120).collect();
        let r = clip_of(30, &counters);
        assert_eq!((r.counter_gaps, r.repeated), (87, 0));
        assert_eq!(
            dropped_frames(&r, 30),
            Some(Dropped {
                expected: 121,
                dropped: 0
            })
        );
        assert!(judge(RecCase::Full30, &r, UHD).is_empty());
        assert!(drop_times(&r, 30).is_empty());
    }

    #[test]
    fn at_30_a_repeated_picture_or_an_empty_slot_is_dropped() {
        let mut counters = counters_at(240, 52.0 / 30.0);
        counters[100] = counters[99];
        let r = clip_of(30, &counters);
        assert_eq!(dropped_frames(&r, 30).map(|d| d.dropped), Some(1));
        assert_eq!(drops_at(&r, 30), [100]);
        // Slot 150 empty: the frame of slot 151 comes two slots after 149's.
        let mut counters = counters_at(240, 52.0 / 30.0);
        counters.remove(150);
        let mut r = clip_of(30, &counters);
        for m in &mut r.marks.0[150..] {
            m.0 += TICKS_PER_SECOND / 30;
        }
        assert_eq!(dropped_frames(&r, 30).map(|d| d.dropped), Some(1));
        assert_eq!(drops_at(&r, 30), [151]);
    }

    #[test]
    fn spec_marks_pass_and_fail() {
        assert!(judge(RecCase::Full60, &clip(1000, 1), UHD).is_empty());
        assert!(judge(RecCase::Full30, &clip_of(30, &counters_at(1000, 2.0)), UHD).is_empty());
        // 1100 frames at 60 of a pattern at 60, `missing` numbers shown a frame late (the
        // frame before repeated).
        let short = |missing: u64| {
            let late = |n: u64| n % 50 == 25 && n / 50 < missing;
            let counters: Vec<u64> = (0..1100).map(|n| 100 + n - u64::from(late(n))).collect();
            clip_of(60, &counters)
        };
        // 9 dropped of 1100 passes at 4K 60, fails the zone's 0.1 %.
        assert_eq!(dropped_frames(&short(9), 60).map(|d| d.dropped), Some(9));
        assert!(judge(RecCase::Full60, &short(9), UHD).is_empty());
        assert_eq!(judge(RecCase::Zone60, &short(9), UHD).len(), 1);
        // 11 of 1100 is 1 %: not under it.
        assert_eq!(judge(RecCase::Full60, &short(11), UHD).len(), 1);
    }

    #[test]
    fn sound_must_be_checked_and_in_step() {
        let mut r = clip(600, 1);
        r.worst_av_offset_ms = Some(-40.0);
        assert!(judge(RecCase::Full60, &r, UHD).is_empty());
        r.worst_av_offset_ms = Some(40.5);
        assert_eq!(judge(RecCase::Full60, &r, UHD).len(), 1);
        // No tone paired: nothing was checked, which fails.
        r.worst_av_offset_ms = None;
        assert_eq!(judge(RecCase::Full60, &r, UHD).len(), 1);
        r.has_audio = false;
        assert_eq!(judge(RecCase::Full60, &r, UHD).len(), 2);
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
        assert_eq!(judge(RecCase::Zone60, &clip(1000, 1), zone).len(), 1);
        let mut r = clip(1000, 1);
        r.size = zone;
        assert!(judge(RecCase::Zone60, &r, zone).is_empty());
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
        assert_eq!(judge(RecCase::Full60, &r, UHD).len(), 1);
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
        assert_eq!(drop_times_line(&clip(10, 1), 60), "none (clip 0.167 s)");
        assert_eq!(
            drop_times_line(&clip_of(60, &[0, 1, 1, 3, 4]), 60),
            "0.050 s (+16.7 ms) (clip 0.083 s)"
        );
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
