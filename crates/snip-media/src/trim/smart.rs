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
    AudioIn, VIDEO, Writer, is_idr_sample, only_stream, read_stored, seek, stored_h264,
    transcode_with_fallback,
};
use crate::MediaError;
use crate::remux::temporary_path;
use crate::timeline::{
    TOO_SHORT, Ticks, TrimRange, frame_count, nearest_frame, time_of, valid_trim,
};

/// Writes `range` of `src` into `out`: frames up to the first IDR frame after `range.first`
/// encoded again, the rest copied. `Ok(false)` when that does not apply (no such frame inside
/// the range, not H.264, reordered frames, or the head's parameter sets differ from the
/// source's); the caller then encodes the whole range. `progress` and cancelling as `trim`.
pub(super) fn try_smart(
    src: &Path,
    range: TrimRange,
    out: &Path,
    progress: &dyn Fn(f32) -> bool,
) -> Result<bool, MediaError> {
    let url = HSTRING::from(src.as_os_str());
    let reader = only_stream(&url, VIDEO)?;
    let Some((native, fps, duration)) = stored_h264(&reader)? else {
        return Ok(false);
    };
    if !valid_trim(range, frame_count(duration, fps)) {
        return Ok(false);
    }
    let t0 = time_of(range.first, fps);
    let t1 = time_of(range.last.saturating_add(1), fps);
    if t1 - t0 < TOO_SHORT {
        return Ok(false);
    }

    // The first IDR frame after the cut, read without decoding.
    seek(&reader, t0)?;
    let mut before = Ticks::MIN;
    let (key, key_time, key_sample) = loop {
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
        if n > range.first && is_idr_sample(&s) {
            break (n, t, s);
        }
    };

    let head_path = temporary_path(out);
    let head = TrimRange {
        first: range.first,
        last: key - 1,
    };
    // The head's share of the bar is its share of the time.
    let share = (key_time - t0) as f64 / (t1 - t0) as f64;
    let head_progress = |p: f32| progress((f64::from(p) * share) as f32);
    let result =
        transcode_with_fallback(src, head, &head_path, &head_progress, false).and_then(|_| {
            let tail = Tail {
                reader: &reader,
                key: (key_time, key_sample),
                head_frames: key - range.first,
                last: range.last,
                fps,
            };
            join(&url, &head_path, &native, tail, (t0, t1), out, progress)
        });
    let _ = std::fs::remove_file(&head_path);
    result
}

/// The source's stored frames from the key frame on.
struct Tail<'a> {
    reader: &'a IMFSourceReader,
    /// The key frame, already read: its time and sample.
    key: (Ticks, IMFSample),
    /// Frames the head must have before it.
    head_frames: u64,
    last: u64,
    fps: u8,
}

/// Writes the encoded head at `head_path`, then the tail, with the sound of `[t0, t1)`,
/// into `out` under the source's sample description.
fn join(
    url: &HSTRING,
    head_path: &Path,
    native: &IMFMediaType,
    tail: Tail<'_>,
    (t0, t1): (Ticks, Ticks),
    out: &Path,
    progress: &dyn Fn(f32) -> bool,
) -> Result<bool, MediaError> {
    let span = t1 - t0;
    let head = only_stream(&HSTRING::from(head_path.as_os_str()), VIDEO)?;
    let Some((head_type, _, _)) = stored_h264(&head)? else {
        return Ok(false);
    };
    let same = parameter_sets(&head_type).is_some_and(|h| parameter_sets(native) == Some(h));
    if !same {
        tracing::info!("trim: the head's encoder wrote other parameter sets; encoding it all");
        return Ok(false);
    }

    let mut audio = AudioIn::open(url, t0)?;
    let mut writer = Writer::open_passthrough(out, native, audio.as_ref())?;
    let key_at = tail.key.0 - t0;
    let mut key = Some(tail.key);
    let mut head_done = false;
    // The frames in order, at times from the cut: the head's own (it starts at 0), then the
    // tail's. `None` at the end of the range; `continues` when the source goes on past it.
    let continues = std::cell::Cell::new(false);
    let mut following = || -> Result<Option<(Ticks, IMFSample)>, MediaError> {
        if !head_done {
            match read_stored(&head)? {
                Some((t, s)) if t < key_at => return Ok(Some((t, s))),
                _ => head_done = true,
            }
        }
        let next = match key.take() {
            Some(k) => Some(k),
            None => read_stored(tail.reader)?,
        };
        Ok(match next {
            Some((t, s)) if nearest_frame(t, tail.fps) <= tail.last => Some((t - t0, s)),
            Some(_) => {
                continues.set(true);
                None
            }
            None => None,
        })
    };

    let mut cur = following()?;
    let mut before = Ticks::MIN;
    let mut written = 0u64;
    while let Some((at, sample)) = cur.take() {
        // In order, the head from the cut on and whole up to the key frame.
        let whole_head = at != key_at || written == tail.head_frames;
        if at <= before || (written == 0 && at != 0) || !whole_head {
            return Ok(false);
        }
        before = at;
        written += 1;
        // SAFETY: plain getter on a live sample.
        let own = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
        let next = following()?;
        let until = match &next {
            Some((t, _)) => *t,
            None if continues.get() || own <= 0 => span,
            None => (at + own).min(span),
        };
        writer.video(&sample, at, (until - at).max(1))?;
        if let Some(a) = &mut audio {
            a.copy_until(&mut writer, until.min(span), t0, t1)?;
        }
        // The head's share was shown while it was encoded: the bar does not step back.
        let done = until.max(key_at) as f64 / span as f64;
        if !progress(done.clamp(0.0, 1.0) as f32) {
            return Err(MediaError::Cancelled);
        }
        cur = next;
    }
    if let Some(a) = &mut audio {
        a.copy_until(&mut writer, span, t0, t1)?;
    }
    writer.finalize()?;
    Ok(true)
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
