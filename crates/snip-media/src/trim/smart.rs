//! Smart trim: a cut off a key frame is encoded again only up to the next key frame (at most
//! a second with the recorder's settings); from there the stored frames are copied as they
//! are. The copied part keeps its quality, and the time no longer grows with the clip.
//!
//! Head and tail share the track's one sample description, so the head is used only when its
//! encoder wrote the very parameter sets (SPS and PPS) the source has: the same encoder with
//! the recorder's settings does. Otherwise the caller encodes the whole range again.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSample, IMFSourceReader, MF_MT_FRAME_SIZE, MF_MT_MPEG_SEQUENCE_HEADER,
};
use windows::core::HSTRING;

use super::{
    AudioIn, Head, VIDEO, Writer, copied_until, copy_times, is_idr_sample, only_stream,
    read_stored, seek, stored_h264, transcode_with_fallback,
};
use crate::MediaError;
use crate::remux::reserve_media_path;
use crate::timeline::{TICKS_PER_SECOND, Ticks, TrimRange, last_time_of, nearest_frame};

/// How far the head's file may put a frame from the source's time: its timescale's rounding
/// (a unit is 1/1000 of a frame, 1 ms at the lowest rate).
const HEAD_ROUNDING: Ticks = TICKS_PER_SECOND / 1000;

/// Writes `range` of `src` into `out`: frames up to the first IDR frame after `range.first`
/// encoded again, the rest copied. `Ok(false)` when that does not apply (no such frame inside
/// the range, not H.264, reordered frames, or the head's parameter sets differ from the
/// source's); the caller then encodes the whole range. `progress` and cancelling as `trim`.
pub(super) fn try_smart(
    src: &Path,
    range: TrimRange,
    out: &Path,
    progress: &dyn Fn(f32) -> bool,
    writer_fps: Option<u8>,
    cancel: &super::AtomicBool,
) -> Result<bool, MediaError> {
    let url = HSTRING::from(src.as_os_str());
    let reader = only_stream(&url, VIDEO)?;
    let Some((native, fps, duration)) = stored_h264(&reader)? else {
        return Ok(false);
    };
    let Some((t0, t1)) = copy_times(range, duration, fps) else {
        return Ok(false);
    };

    // The first IDR frame after the cut, read without decoding, and when each frame before it
    // starts, from the cut: the one shown there at 0, then those stored after it. A clip with
    // frames left out (a still screen) has fewer than its numbers say.
    seek(&reader, t0)?;
    let mut before = Ticks::MIN;
    let mut head_times = vec![0];
    let (key_time, key_sample) = loop {
        super::check_cancel(cancel)?;
        let Some((t, s)) = read_stored(&reader)? else {
            return Ok(false);
        };
        if t < before {
            return Ok(false);
        }
        before = t;
        let n = nearest_frame(t, fps);
        if n > range.last {
            return Ok(false);
        }
        if n > range.first {
            if is_idr_sample(&s) {
                break (t, s);
            }
            head_times.push(t - t0);
        }
    };

    super::check_cancel(cancel)?;
    let head_path = reserve_media_path(out)?;
    // The head's share of the bar is its share of the time.
    let share = (key_time - t0) as f64 / (t1 - t0) as f64;
    let head_progress = |p: f32| progress((f64::from(p) * share) as f32);
    // Encoded as the source was, so that its encoder writes the source's parameter sets.
    // The precheck is skipped for a cut at zero. Also retry here
    // when it could not read the file or determine a rate.
    let writer_fps = writer_fps.or_else(|| super::stored_fps(src));
    let head = Head {
        until: key_time,
        writer_fps,
        expected: super::HeadFormat::predict(&native, writer_fps.unwrap_or(fps)),
    };
    let result = transcode_with_fallback(src, range, &head_path, &head_progress, Some(head))
        .and_then(|_| {
            super::check_cancel(cancel)?;
            let tail = Tail {
                reader,
                key: (key_time, key_sample),
                last: range.last,
                fps,
            };
            join(
                &url,
                (&head_path, &head_times),
                &native,
                tail,
                (t0, t1),
                out,
                progress,
            )
        });
    let _ = std::fs::remove_file(&head_path);
    result
}

/// The source's stored frames from the key frame on.
struct Tail {
    reader: IMFSourceReader,
    /// The key frame, already read: its time and sample.
    key: (Ticks, IMFSample),
    last: u64,
    fps: u8,
}

/// Sharing a reader means going back to the sound's lead-in. Only do
/// that for a long tail, with a known, short group of pictures to reread.
fn share_tail(
    t0: Ticks,
    t1: Ticks,
    key: Ticks,
    keys: impl FnOnce(Ticks) -> Option<(Ticks, Option<Ticks>)>,
) -> bool {
    let tail = t1 - key;
    if tail < 5 * TICKS_PER_SECOND {
        return false;
    }
    let Some((prev, Some(next))) = keys((t0 - super::AUDIO_LEAD).max(0)) else {
        return false;
    };
    let rewind = key - prev;
    next <= key && rewind <= 3 * TICKS_PER_SECOND && tail >= 2 * rewind
}

impl Tail {
    /// Wait until the head encoder is gone before opening the sound decoder.
    fn with_audio(&mut self, url: &HSTRING, t0: Ticks, t1: Ticks) -> Option<AudioIn> {
        let key = self.key.0;
        if !share_tail(t0, t1, key, |at| {
            super::KeyFrames::for_reader(&self.reader)?.around(at)
        }) {
            return None;
        }

        let native = super::native_aac(&self.reader)?;
        let reader = only_stream(url, VIDEO).ok()?;
        let audio = super::enable_audio(&reader, &native, t0)?;
        // Keep the original cursor intact until the new one has reached
        // the very same key frame. Bound the work even for a bad index.
        for _ in 0..=4 * usize::from(self.fps) {
            let (time, sample) = read_stored(&reader).ok()??;
            if time >= key {
                if time == key && is_idr_sample(&sample) {
                    self.reader = reader;
                    return Some(audio);
                }
                break;
            }
        }
        None
    }
}

/// Writes the encoded head at `head_path`, its frames at `head_times` (the source's own,
/// from the cut), then the tail, with the sound of `[t0, t1)`, into `out` under the source's
/// sample description.
fn join(
    url: &HSTRING,
    (head_path, head_times): (&Path, &[Ticks]),
    native: &IMFMediaType,
    mut tail: Tail,
    (t0, t1): (Ticks, Ticks),
    out: &Path,
    progress: &dyn Fn(f32) -> bool,
) -> Result<bool, MediaError> {
    let head = only_stream(&HSTRING::from(head_path.as_os_str()), VIDEO)?;
    let Some((head_type, _, _)) = stored_h264(&head)? else {
        return Ok(false);
    };
    if !parameter_sets(&head_type).is_some_and(|h| parameter_sets(native) == Some(h)) {
        tracing::info!("trim: the head's encoder wrote other parameter sets; encoding it all");
        return Ok(false);
    }

    // Every check that can run before the output exists runs here: the head is whole, in
    // order, each frame where the source has it, and ends before the key frame.
    let key_at = tail.key.0 - t0;
    let mut head_frames = Vec::with_capacity(head_times.len());
    while let Some(f) = read_stored(&head)? {
        head_frames.push(f);
    }
    let whole = head_frames.len() == head_times.len()
        && head_frames
            .iter()
            .zip(head_times)
            .all(|(f, &t)| (f.0 - t).abs() <= HEAD_ROUNDING)
        && head_times.windows(2).all(|w| w[0] < w[1])
        && head_times.last().is_some_and(|&t| t < key_at);
    if !whole {
        tracing::info!("trim: the encoded head is not whole; encoding it all");
        return Ok(false);
    }
    // At the source's times: the head's file rounded them to its own units.
    for (f, &t) in head_frames.iter_mut().zip(head_times) {
        f.0 = t;
    }

    let mut audio = match tail.with_audio(url, t0, t1) {
        Some(audio) => Some(audio),
        None => AudioIn::open(url, t0)?,
    };
    let mut writer = Writer::open_passthrough(out, native, audio.as_ref())?;
    let written = write_frames(
        &mut writer,
        &mut audio,
        head_frames,
        tail,
        (t0, t1),
        progress,
    );
    if !matches!(written, Ok(true)) {
        // Close the file now (Media Foundation would otherwise keep it open for a while);
        // the caller deletes it and encodes the whole range into a fresh temporary.
        let _ = writer.finalize();
    }
    written
}

/// Writes the head's frames, then the tail's from the key frame, with the sound; `Ok(false)`
/// when the tail turns out reordered (B-frames).
fn write_frames(
    writer: &mut Writer,
    audio: &mut Option<AudioIn>,
    head_frames: Vec<(Ticks, IMFSample)>,
    tail: Tail,
    (t0, t1): (Ticks, Ticks),
    progress: &dyn Fn(f32) -> bool,
) -> Result<bool, MediaError> {
    let span = t1 - t0;
    let key_at = tail.key.0 - t0;
    let mut head = head_frames.into_iter();
    let mut key = Some(tail.key);
    let last_tick = last_time_of(tail.last, tail.fps);
    // The frames in order, at times from the cut: the head's own (it starts at 0), then the
    // tail's. `None` at the end of the range; `continues` when the source goes on past it.
    let continues = std::cell::Cell::new(false);
    let mut following = || -> Result<Option<(Ticks, IMFSample)>, MediaError> {
        if let Some(f) = head.next() {
            return Ok(Some(f));
        }
        let next = match key.take() {
            Some(k) => Some(k),
            None => read_stored(&tail.reader)?,
        };
        Ok(match next {
            Some((t, s)) if t <= last_tick => Some((t - t0, s)),
            Some(_) => {
                continues.set(true);
                None
            }
            None => None,
        })
    };

    let mut cur = following()?;
    let mut before = Ticks::MIN;
    while let Some((at, sample)) = cur.take() {
        if at <= before || failed_late_for_tests(at > key_at) {
            return Ok(false);
        }
        before = at;
        let next = following()?;
        let next_time = next.as_ref().map(|(t, _)| *t);
        let until = copied_until(at, next_time, continues.get(), span, || {
            // SAFETY: plain getter on a live sample.
            at + unsafe { sample.GetSampleDuration() }.unwrap_or(0).max(0)
        });
        writer.video(&sample, at, (until - at).max(1))?;
        if let Some(a) = audio {
            a.copy_until(writer, until.min(span), t0, t1)?;
        }
        // The head's share was shown while it was encoded: the bar does not step back.
        let done = until.max(key_at) as f64 / span as f64;
        if !progress(done.clamp(0.0, 1.0) as f32) {
            return Err(MediaError::Cancelled);
        }
        cur = next;
    }
    if let Some(a) = audio {
        a.copy_until(writer, span, t0, t1)?;
    }
    writer.finalize()?;
    Ok(true)
}

#[cfg(test)]
thread_local! {
    /// Makes the tail's order check fail once the copy has begun, once (tests of the
    /// fallback); cleared when it fired.
    static FAIL_LATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a test asked the check in the copied part to fail.
#[cfg(test)]
fn failed_late_for_tests(in_tail: bool) -> bool {
    in_tail && FAIL_LATE.with(|f| f.replace(false))
}

#[cfg(not(test))]
fn failed_late_for_tests(_: bool) -> bool {
    false
}

/// The stream's SPS and PPS (Annex B) and its frame size; `None` without them.
fn parameter_sets(t: &IMFMediaType) -> Option<(Vec<u8>, u64)> {
    // SAFETY: plain getters on a live type; the blob fits the buffer its size gave.
    unsafe {
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let n = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()?;
        let mut blob = vec![0u8; n as usize];
        t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None)
            .ok()?;
        (!blob.is_empty()).then_some((blob, size))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use snip_geometry::Size;

    use super::{FAIL_LATE, TICKS_PER_SECOND, share_tail};
    use crate::timeline::TrimRange;
    use crate::{GraphicsDevice, TrimRoute, inspect, remux_to_plain, trim_by, write_pattern_clip};

    #[test]
    fn a_shared_tail_must_cover_the_rewind_to_the_sound_lead() {
        let s = TICKS_PER_SECOND;
        let cut = |end, previous, next| {
            share_tail(6 * s, end, 7 * s, |at| {
                assert_eq!(at, 6 * s - crate::trim::AUDIO_LEAD);
                Some((previous, next))
            })
        };
        assert!(cut(12 * s, 5 * s, Some(6 * s)));
        assert!(cut(13 * s, 4 * s, Some(7 * s)));
        assert!(!cut(13 * s - 1, 4 * s, Some(7 * s)));
        assert!(!cut(20 * s, 4 * s - 1, Some(6 * s)));
        assert!(!cut(20 * s, 5 * s, Some(8 * s)));
        assert!(!cut(20 * s, 5 * s, None));
        assert!(!share_tail(s, 7 * s - 1, 2 * s, |_| unreachable!()));
        assert!(!share_tail(s, 7 * s, 2 * s, |_| None));
    }

    /// A smart trim given up after its output was opened (the copied part found out of
    /// order) still ends as the whole range encoded again, with no temporary left behind.
    #[test]
    #[ignore = "media: encodes video. Run `cargo test -p snip-media --lib trim::smart::tests::a_late_failed_check_falls_back_to_the_whole_encode -- --ignored --exact`"]
    fn a_late_failed_check_falls_back_to_the_whole_encode() {
        let dir = PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/tmp/snip-video"
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id = std::process::id();
        let (src, dst) = (
            dir.join(format!("smart-late-src-{id}.mp4")),
            dir.join(format!("smart-late-dst-{id}.mp4")),
        );
        let device = GraphicsDevice::new().unwrap();
        write_pattern_clip(&src, Size { w: 960, h: 540 }, 60, 180, &device).unwrap();
        remux_to_plain(&src, Duration::from_secs(30)).unwrap();

        FAIL_LATE.with(|f| f.set(true));
        let route = trim_by(
            &src,
            TrimRange {
                first: 37,
                last: 150,
            },
            &dst,
            |_| true,
            true,
        );
        // Cleared: the check failed in the copied part, after the output was opened.
        let fired = !FAIL_LATE.with(|f| f.replace(false));
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&format!("~smart-late-dst-{id}"))
            })
            .map(|e| e.path())
            .collect();
        let report = route.as_ref().ok().map(|_| inspect(&dst).unwrap());
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
        assert!(fired);
        assert_eq!(route.unwrap(), TrimRoute::Encoded);
        let r = report.unwrap();
        assert_eq!(
            (r.frames, r.first_counter, r.last_counter),
            (114, Some(37), Some(150)),
            "{r:?}"
        );
        assert_eq!(r.counter_gaps, 0, "{r:?}");
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
