//! Frame-exact trim: the frames shown from `range.first` to `range.last` and their sound
//! are decoded (from the key frame at or before the first) and encoded again, with the
//! source's size, rate and bitrate, into a new plain MP4. The original stays as it is.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_geometry::video::uses_hardware_encoder;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, IMF2DBuffer2, IMFMediaBuffer,
    IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader, MF_E_INVALIDSTREAMNUMBER,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_MPEG2_PROFILE,
    MF_MT_SUBTYPE, MF_PD_DURATION, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_TRANSCODE_CONTAINERTYPE, MF2DBuffer_LockFlags_Read,
    MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Audio, MFMediaType_Video, MFSampleExtension_CleanPoint,
    MFTranscodeContainerType_MPEG4, MFVideoFormat_H264, MFVideoFormat_NV12,
    eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING, Interface};

use crate::MediaError;
use crate::encoder::{
    MfRuntime, attributes, in_encoder, loaded_hardware_encoder, mf, mf_write, video_type,
};
use crate::keyframes::KeyFrames;
use crate::media_file;
use crate::mp4box::{Child, Reader, children, first, header_timescale};
use crate::remux::reserve_media_path;
use crate::timeline::{
    TICKS_PER_SECOND, TOO_SHORT, Ticks, TrimRange, bitrate_bps, fps_from_ratio, frame_count,
    last_time_of, nearest_frame, time_of, valid_trim,
};

mod smart;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
/// The sound is read from this long before the cut, so the decoder has settled by then.
const AUDIO_LEAD: Ticks = TICKS_PER_SECOND / 5;
/// The AAC rates (bytes a second) the encoder takes; others become the recorder's 192 kbit/s.
const AAC_BYTES: [u32; 4] = [12_000, 16_000, 20_000, 24_000];
/// Decoded NV12 frames buffered between the decoder thread and the encoder thread.
const DECODE_QUEUE: usize = 4;
/// Maximum pooled NV12 memory buffers kept across padded `repack` frames (covers `DECODE_QUEUE`
/// plus async hardware encoder MFT in-flight buffers without unbounded VRAM/RAM growth).
const REPACK_POOL_CAP: usize = 16;

/// The trimmed copy's name: " (trimmed)" before the extension.
pub fn trimmed_name(original: &str) -> String {
    match original.rfind('.') {
        Some(i) if i > 0 => format!("{} (trimmed){}", &original[..i], &original[i..]),
        _ => format!("{original} (trimmed)"),
    }
}

/// Writes frames `range.first..=range.last` of the clip at `src`, with their sound, into a new
/// plain MP4 at `dst`. `progress` gets the share done (0 to 1) after each frame; `false`
/// cancels. A range outside the clip, or shorter than `TOO_SHORT`, is refused before anything
/// is written; a cancelled or failed trim leaves no file at `dst` and no temporary.
///
/// Use it on a worker thread: it sets up multithreaded COM on the calling thread.
pub fn trim(
    src: &Path,
    range: TrimRange,
    dst: &Path,
    progress: impl Fn(f32) -> bool,
) -> Result<(), MediaError> {
    trim_by(src, range, dst, progress, true).map(|_| ())
}

/// The way a trim went.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimRoute {
    /// The range starts on a key frame: the video was copied as stored.
    Copy,
    /// Encoded again up to the next key frame, the rest copied as stored.
    Smart,
    /// Decoded and encoded again in whole.
    Encoded,
}

/// [`trim`], telling which way it went. Without `smart` a cut off a key frame is encoded
/// again in whole (tests compare the ways).
#[doc(hidden)]
pub fn trim_by(
    src: &Path,
    range: TrimRange,
    dst: &Path,
    progress: impl Fn(f32) -> bool,
    smart: bool,
) -> Result<TrimRoute, MediaError> {
    trim_file(src, range, dst, progress, smart, &AtomicBool::new(false))
}

/// Like [`trim`], also checking for cancellation between progress
/// callbacks. A cancelled job leaves no copy, even if the encoder has
/// already closed and the file is about to be flushed.
pub fn trim_cancellable(
    src: &Path,
    range: TrimRange,
    dst: &Path,
    cancel: &AtomicBool,
    progress: impl Fn(f32) -> bool,
) -> Result<(), MediaError> {
    trim_file(src, range, dst, progress, true, cancel).map(|_| ())
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), MediaError> {
    if cancel.load(Ordering::Relaxed) {
        Err(MediaError::Cancelled)
    } else {
        Ok(())
    }
}

fn trim_file(
    src: &Path,
    range: TrimRange,
    dst: &Path,
    progress: impl Fn(f32) -> bool,
    smart: bool,
    cancel: &AtomicBool,
) -> Result<TrimRoute, MediaError> {
    check_cancel(cancel)?;
    let progress = |p| !cancel.load(Ordering::Relaxed) && progress(p);
    // Keep one Media Foundation session alive across the stream-copy probe and transcode so
    // a non-IDR fallback never pays an `MFShutdown` + `MFStartup` cycle.
    let _mf = MfRuntime::start()?;
    let mut temp = reserve_media_path(dst)?;
    let mut done = None;
    let (may_copy, writer_fps) = mp4_trim_info(src, range.first).unwrap_or((true, None));
    if may_copy && !cancel.load(Ordering::Relaxed) {
        match try_stream_copy(src, range, &temp, &progress, cancel) {
            Ok(true) => done = Some(Ok(TrimRoute::Copy)),
            Err(MediaError::Cancelled) => done = Some(Err(MediaError::Cancelled)),
            Ok(false) | Err(_) => {}
        }
    }
    // A smart trim given up may leave its output open in Media Foundation for a moment: the
    // whole encode then writes to a fresh temporary, and the old one goes at the end.
    let mut given_up = None;
    if done.is_none() && smart && !cancel.load(Ordering::Relaxed) {
        match smart::try_smart(src, range, &temp, &progress, writer_fps, cancel) {
            Ok(true) => done = Some(Ok(TrimRoute::Smart)),
            Err(MediaError::Cancelled) => done = Some(Err(MediaError::Cancelled)),
            Ok(false) => {}
            Err(e) => tracing::warn!("trim: copying past the next key frame failed ({e})"),
        }
        if done.is_none() {
            let next = reserve_media_path(dst).inspect_err(|_| {
                let _ = std::fs::remove_file(&temp);
            })?;
            given_up = Some(std::mem::replace(&mut temp, next));
        }
    }
    let mut result = match done {
        Some(r) => r,
        None if cancel.load(Ordering::Relaxed) => Err(MediaError::Cancelled),
        None => transcode_with_fallback(src, range, &temp, &progress, None),
    };
    result = result.and_then(|route| keep_trim(&temp, dst, cancel).map(|()| route));
    if let Err(e) = &result {
        let _ = std::fs::remove_file(&temp);
        if !matches!(e, MediaError::Cancelled) {
            tracing::warn!(cause = e.category(), "trim failed");
        }
    }
    if let Some(old) = given_up {
        let _ = std::fs::remove_file(old);
    }
    result
}

/// Finalizing can take longer than a frame. A new Apply waits for this
/// worker to finish, including the final disk flush on a successful cut.
fn keep_trim(temp: &Path, dst: &Path, cancel: &AtomicBool) -> Result<(), MediaError> {
    keep_trim_with(temp, dst, cancel, || {})
}

fn keep_trim_with(
    temp: &Path,
    dst: &Path,
    cancel: &AtomicBool,
    after_sync: impl FnOnce(),
) -> Result<(), MediaError> {
    check_cancel(cancel)?;
    let disk = |e| MediaError::Disk(format!("cannot write {}: {e}", dst.display()));
    std::fs::OpenOptions::new()
        .write(true)
        .open(temp)
        .and_then(|f| f.sync_all())
        .map_err(disk)?;
    after_sync();
    check_cancel(cancel)?;
    std::fs::rename(temp, dst).map_err(disk)
}

/// What the smart trim asks of its head: the picture alone, however short.
#[derive(Clone, Copy)]
struct Head {
    /// Where the key frame it leads to is stored: the head is the frames before it, whatever
    /// their numbers (two frames can share one in a clip with frames left out, whose average
    /// rate is below the one it was recorded at).
    until: Ticks,
    /// The rate the encoder is set to, when it is not the one the clip is read at.
    writer_fps: Option<u8>,
    /// From the stored H.264 stream. Check against the decoder before use.
    expected: Option<HeadFormat>,
}

fn large_picture(size: Size) -> bool {
    size.w
        .checked_mul(size.h)
        .is_some_and(|pixels| pixels >= 2560 * 1440)
}

#[derive(Clone, Copy)]
struct HeadFormat {
    size: Size,
    fps: u8,
    bitrate: u32,
}

impl HeadFormat {
    fn predict(native: &IMFMediaType, fps: u8) -> Option<Self> {
        let size = even_shown_size(native)?;
        // Loading the encoder can take longer than decoding a small head, too.
        // Only the queue limit depends on the cost of each picture in memory.
        if size.w.checked_mul(size.h).is_none() || !uses_hardware_encoder(size) {
            return None;
        }
        // SAFETY: a plain getter on the stored stream's live media type.
        let stored = unsafe { native.GetUINT32(&MF_MT_AVG_BITRATE) }.unwrap_or(0);
        Some(Self {
            size,
            fps,
            bitrate: stored.max(bitrate_bps(size, fps)),
        })
    }

    fn matches(self, decoded: &VideoMeta, fps: u8) -> bool {
        self.size == decoded.predicted_out
            && self.fps == fps
            && self.bitrate == decoded.bitrate.max(bitrate_bps(self.size, fps))
    }
}

/// Encodes the range again, hardware encoder first, then Windows' software one; with `head`
/// only the smart trim's head of it.
fn transcode_with_fallback(
    src: &Path,
    range: TrimRange,
    temp: &Path,
    progress: &dyn Fn(f32) -> bool,
    head: Option<Head>,
) -> Result<TrimRoute, MediaError> {
    let mut hardware_failed = false;
    let mut r = encode(src, range, temp, progress, true, head, &mut hardware_failed);
    if hardware_failed && let Err(MediaError::Encoder(e) | MediaError::Disk(e)) = &r {
        // The hardware encoder failed mid-way (or surfaced an ambiguous device HRESULT through
        // `WriteSample` / `Finalize`): once more with Windows' software one. If the cause is a
        // real disk error, the software pass fails with `Disk` too; `DiskFull` skips the retry.
        tracing::warn!("trim: the hardware encoder failed ({e}); again in software");
        r = encode(
            src,
            range,
            temp,
            progress,
            false,
            head,
            &mut hardware_failed,
        );
    }
    r.map(|()| TrimRoute::Encoded)
}

/// Whether the cut might start on a key frame and the stored rate for
/// encoding a new head. A definite miss avoids opening and seeking a
/// source reader just for stream copy. Missing information leaves the
/// copy attempt enabled.
fn mp4_trim_info(path: &Path, frame: u64) -> Option<(bool, Option<u8>)> {
    if frame == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    trim_info(&mut file, len, frame)
}

fn read_box_header<R: Read>(r: &mut R, start: u64, limit: u64) -> Option<([u8; 4], u64, u64)> {
    if limit.checked_sub(start)? < 8 {
        return None;
    }
    let mut hdr = [0u8; 8];
    r.read_exact(&mut hdr).ok()?;
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (total, hdr_len) = match size32 {
        0 => (limit.saturating_sub(start), 8u64),
        1 => {
            if limit - start < 16 {
                return None;
            }
            let mut ext = [0u8; 8];
            r.read_exact(&mut ext).ok()?;
            (u64::from_be_bytes(ext), 16u64)
        }
        n => (u64::from(n), 8u64),
    };
    if total < hdr_len || start.checked_add(total)? > limit {
        return None;
    }
    Some((kind, start + hdr_len, start + total))
}

fn trim_info<R: Read + Seek>(r: &mut R, len: u64, frame: u64) -> Option<(bool, Option<u8>)> {
    let moov = match read_moov(r, len)? {
        Moov::Fragmented => return Some((true, None)),
        Moov::Plain(moov) => moov,
    };
    let kids = children(&moov).ok()?;
    if first(&kids, b"mvex").is_some() {
        return Some((true, None));
    }
    // The encoder needs the first video track's stored rate, even if an
    // incomplete sample table makes us check a later track for key frames.
    let mut first_scale = None;
    let may_copy = kids
        .iter()
        .filter(|c| c.kind == *b"trak")
        .find_map(|trak| {
            let (timescale, mdia) = video_track(trak.body)?;
            first_scale.get_or_insert(timescale);
            check_video_trak(&mdia, timescale, frame)
        })?;
    Some((may_copy, first_scale.and_then(stored_fps_of)))
}

/// What [`read_moov`] found.
enum Moov {
    /// The file has fragments (`moof`).
    Fragmented,
    /// The body of its `moov`.
    Plain(Vec<u8>),
}

/// The body of the file's `moov` (the last one among its first boxes), or that it is
/// fragmented; `None` for no `moov`, one over 64 MB, or any box that runs past the file.
fn read_moov<R: Read + Seek>(r: &mut R, len: u64) -> Option<Moov> {
    const MAX_BOXES: usize = 256;
    /// The largest `moov` read.
    const MAX_MOOV: u64 = 64 << 20;
    let mut moov: Option<(u64, u64)> = None;
    let mut pos = 0u64;
    for _ in 0..MAX_BOXES {
        if pos >= len {
            break;
        }
        let start = r.seek(SeekFrom::Start(pos)).ok()?;
        let (kind, body, end) = read_box_header(r, start, len)?;
        if kind == *b"moof" {
            return Some(Moov::Fragmented);
        }
        if kind == *b"moov" {
            moov = Some((body, end));
        }
        pos = end;
    }
    let (moov_body, moov_end) = moov?;
    if moov_end - moov_body > MAX_MOOV {
        return None;
    }
    let mut moov = vec![0u8; (moov_end - moov_body) as usize];
    // Facet appends the index last. When its header was the last one
    // scanned, the reader is already at the start of its body.
    if moov_end != pos {
        r.seek(SeekFrom::Start(moov_body)).ok()?;
    }
    r.read_exact(&mut moov).ok()?;
    Some(Moov::Plain(moov))
}

/// The frame rate the picture of the plain MP4 at `path` was stored at, as Media
/// Foundation's MP4 writer records it: its track's timescale is the rate times 1000 (Facet's
/// recorder and trims write through it). `None` for any other timescale, or a file it cannot
/// read. Media Foundation's reader rates a clip by its frames over its length instead, lower
/// for a clip with frames left out (a still screen), so the rate an encoder must be set to
/// for the source's own parameter sets is this one.
fn stored_fps(path: &Path) -> Option<u8> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let Moov::Plain(moov) = read_moov(&mut file, len)? else {
        return None;
    };
    let kids = children(&moov).ok()?;
    let (timescale, _) = kids
        .iter()
        .filter(|c| c.kind == *b"trak")
        .find_map(|trak| video_track(trak.body))?;
    stored_fps_of(timescale)
}

/// The rate a picture track's timescale says, if it is a whole rate times 1000.
fn stored_fps_of(timescale: u32) -> Option<u8> {
    if timescale == 0 || !timescale.is_multiple_of(1000) {
        return None;
    }
    u8::try_from(timescale / 1000).ok().filter(|&f| f > 0)
}

/// The timescale and media boxes of a picture track (`None` for another kind or a damaged one).
fn video_track(trak: &[u8]) -> Option<(u32, Vec<Child<'_>>)> {
    let trak = children(trak).ok()?;
    let mdia = children(first(&trak, b"mdia")?).ok()?;
    let mut hdlr = Reader::new(first(&mdia, b"hdlr")?);
    hdlr.full().ok()?;
    hdlr.u32().ok()?;
    if hdlr.kind().ok()? != *b"vide" {
        return None;
    }
    let timescale = header_timescale(first(&mdia, b"mdhd")?, 12, 20).ok()?;
    Some((timescale, mdia))
}

/// The entries of a sample table box (`stts`, `stss`): version and flags, a count, then the
/// entries; `None` when the box is short or holds over 100,000 entries.
fn sample_table<const N: usize>(body: &[u8]) -> Option<&[[u8; N]]> {
    const MAX_ENTRIES: usize = 100_000;
    let mut r = Reader::new(body);
    r.full().ok()?;
    let count = r.u32().ok()? as usize;
    if count > MAX_ENTRIES {
        return None;
    }
    Some(r.take(count * N).ok()?.as_chunks::<N>().0)
}

/// Last track unit numbered at most `frame` when the reader rounds or truncates
/// to 100 ns ticks. The MP4 source can truncate, so a rounded time alone may
/// miss a key frame at the very end of the cut's frame.
fn last_units_at(frame: u64, fps: u8, timescale: u32) -> (u64, u64) {
    let scale = i128::from(timescale);
    let limit = (i128::from(last_time_of(frame, fps)) + 1) * scale - 1;
    let last =
        |bias| u64::try_from((limit - bias) / i128::from(TICKS_PER_SECOND)).unwrap_or(u64::MAX);
    (last(scale / 2), last(0))
}

/// Last sample (one-based) whose start is at most `until` in track units.
/// Consume whole runs. Only the one spanning the cut needs a division.
/// A zero delta consumes no time, so that run is always taken in full.
fn last_sample_at(stts: impl IntoIterator<Item = (u32, u32)>, mut until: u64) -> Option<u64> {
    let mut before = 0u64;
    for (count, delta) in stts {
        let duration = u64::from(count) * u64::from(delta);
        if duration > until {
            return Some(before + until / u64::from(delta) + 1);
        }
        before += u64::from(count);
        until -= duration;
    }
    (before > 0).then_some(before)
}

fn check_video_trak(mdia: &[Child<'_>], timescale: u32, frame: u64) -> Option<bool> {
    let minf = children(first(mdia, b"minf")?).ok()?;
    let stbl = children(first(&minf, b"stbl")?).ok()?;
    if first(&stbl, b"ctts").is_some() {
        // Composition time offsets (B-frames): fail open to `try_stream_copy`.
        return Some(true);
    }
    let Some(stss) = first(&stbl, b"stss") else {
        // No `stss` box means every sample is a sync sample in ISO BMFF.
        return Some(true);
    };
    let stts = sample_table::<8>(first(&stbl, b"stts")?)?;
    let stss = sample_table::<4>(stss)?;
    if stts.is_empty() || stss.is_empty() {
        return Some(true);
    }

    // The average rate needs all runs. Revisit the bytes only
    // when the sample number alone cannot settle the cut.
    let mut total_samples = 0u64;
    let mut total_dur = 0u64;
    let runs = stts.iter().map(|&[a, b, c, d, e, f, g, h]| {
        (
            u32::from_be_bytes([a, b, c, d]),
            u32::from_be_bytes([e, f, g, h]),
        )
    });
    for (count, delta) in runs.clone() {
        total_samples = total_samples.checked_add(u64::from(count))?;
        total_dur = total_dur.checked_add(u64::from(count).checked_mul(u64::from(delta))?)?;
    }
    // Fail open for a table claiming more than any clip Facet keeps (a damaged count).
    if total_samples == 0 || total_dur == 0 || total_samples > 1 << 26 {
        return Some(true);
    }
    // Check if the track's average frame rate resolves cleanly to an integer fps.
    let avg_num = total_samples.checked_mul(u64::from(timescale))?;
    let fps_rounded = (avg_num + total_dur / 2) / total_dur;
    let Ok(fps) = u8::try_from(fps_rounded) else {
        return Some(true);
    };
    if fps == 0 {
        return Some(true);
    }
    // Sample-index match (exact for a clip with every frame stored): fail open.
    // Big-endian bytes sort in the same order as unsigned sample numbers.
    let wanted = u32::try_from(frame.saturating_add(1)).unwrap_or(u32::MAX);
    if stss.binary_search(&wanted.to_be_bytes()).is_ok() {
        return Some(true);
    }
    // The frame shown at `frame` is the last sample whose time is numbered at most `frame` (a
    // key frame stored a little after its slot, or before frames left out, is still the one
    // shown there). It must be a sync sample.
    // When the two conversions disagree, let the actual reader and IDR check
    // in try_stream_copy settle the cut if either one could be a key frame.
    let on_key = |until| {
        let shown = u32::try_from(last_sample_at(runs.clone(), until)?).ok()?;
        Some(stss.binary_search(&shown.to_be_bytes()).is_ok())
    };
    let (rounded, truncated) = last_units_at(frame, fps, timescale);
    Some(on_key(truncated)? || (rounded != truncated && on_key(rounded)?))
}

/// The following timestamp sets the end of a copied frame. Only at the end of
/// the source do we need to ask the sample for its own duration. A cut through
/// a longer source, or a missing duration, holds the picture to the end of the cut.
fn copied_until(
    at: Ticks,
    next: Option<Ticks>,
    continues: bool,
    span: Ticks,
    own_end: impl FnOnce() -> Ticks,
) -> Ticks {
    if let Some(t) = next {
        return t;
    }
    if continues {
        return span;
    }
    let end = own_end();
    if end <= at { span } else { end.min(span) }
}

/// The start and exclusive end for either way of copying stored frames.
/// The half-second minimum applies to the whole cut, including any re-encoded head.
fn copy_times(range: TrimRange, duration: Ticks, fps: u8) -> Option<(Ticks, Ticks)> {
    if !valid_trim(range, frame_count(duration, fps)) {
        return None;
    }
    let t0 = time_of(range.first, fps);
    let t1 = time_of(range.last.saturating_add(1), fps);
    (t1 - t0 >= TOO_SHORT).then_some((t0, t1))
}

/// Lossless compressed H.264 stream-copy fast-path when `range.first` lands directly on a
/// true IDR keyframe (e.g. `range.first == 0` tail trims or 1 s GOP boundaries on Facet's
/// 0-B-frame recordings). Returns `Ok(true)` when the trimmed file was written losslessly,
/// `Ok(false)` to fall back to hardware transcode, or `Err(MediaError::Cancelled)` on cancel.
fn try_stream_copy(
    src: &Path,
    range: TrimRange,
    out: &Path,
    progress: &dyn Fn(f32) -> bool,
    cancel: &AtomicBool,
) -> Result<bool, MediaError> {
    let url = HSTRING::from(src.as_os_str());
    let mut reader = only_stream(&url, VIDEO)?;
    let Some((native, fps, duration)) = stored_h264(&reader)? else {
        return Ok(false);
    };
    let Some((t0, t1)) = copy_times(range, duration, fps) else {
        return Ok(false);
    };
    let span = t1 - t0;

    // The frame shown at the cut is the last one stored with a number at most `first`: the
    // seek lands on the key frame at or before `t0`, and a key frame stored a little after
    // `t0` (uneven capture times), or one before frames left out (a still screen), is still
    // the one shown there.
    let sound = seek_for_copy(&url, &mut reader, t0, t1)?;
    let Some(mut shown) = read_stored(&reader)? else {
        return Ok(false);
    };
    let mut next_sample = read_stored(&reader)?;
    if nearest_frame(shown.0, fps) > range.first {
        return Ok(false);
    }
    while let Some((t, _)) = &next_sample
        && nearest_frame(*t, fps) <= range.first
    {
        if *t < shown.0 {
            return Ok(false);
        }
        shown = next_sample
            .take()
            .ok_or(MediaError::Unsupported("no frame"))?;
        next_sample = read_stored(&reader)?;
    }
    let (first_time, first_sample) = shown;
    if !is_idr_sample(&first_sample) {
        return Ok(false);
    }

    check_cancel(cancel)?;
    let mut audio = sound.open()?;
    let mut writer = Writer::open_passthrough(out, &native, audio.as_ref())?;
    // The first sample is shown at zero but may have started before the cut.
    let mut cur = Some((0i64, first_time, first_sample));
    // Keep through the last tick numbered range.last, even for an uneven
    // capture. The duration of the clip is still measured to t1.
    let last_tick = last_time_of(range.last, fps);

    while let Some((at, time, sample)) = cur.take() {
        let (following, continues) = match next_sample.take() {
            Some((t, s)) => {
                if t < time {
                    // Reordered (B-frame) stream: fall back to frame-exact transcode.
                    return Ok(false);
                }
                if t <= last_tick {
                    (Some((t, s)), true)
                } else {
                    (None, true)
                }
            }
            None => (None, false),
        };
        let next = following.as_ref().map(|(t, _)| *t - t0);
        let until = copied_until(at, next, continues, span, || {
            // SAFETY: plain getter on a live sample.
            time + unsafe { sample.GetSampleDuration() }.unwrap_or(0) - t0
        });
        writer.video(&sample, at, (until - at).max(1))?;
        if let Some(a) = &mut audio {
            a.copy_until(&mut writer, until.min(span), t0, t1)?;
        }
        if !progress((until as f64 / span as f64).clamp(0.0, 1.0) as f32) {
            return Err(MediaError::Cancelled);
        }
        if let Some((t, s)) = following {
            cur = Some((t - t0, t, s));
            next_sample = read_stored(&reader)?;
        }
    }
    if let Some(a) = &mut audio {
        a.copy_until(&mut writer, span, t0, t1)?;
    }
    writer.finalize()?;
    tracing::info!(
        first = range.first,
        last = range.last,
        "trim: lossless IDR stream-copy completed"
    );
    Ok(true)
}

/// The stored video's type, frame rate and the clip's duration; `None` when it is not H.264
/// at a frame rate the trim knows.
fn stored_h264(reader: &IMFSourceReader) -> Result<Option<(IMFMediaType, u8, Ticks)>, MediaError> {
    // SAFETY: plain Media Foundation queries on a live reader.
    unsafe {
        let native = reader
            .GetNativeMediaType(VIDEO, 0)
            .map_err(mf("GetNativeMediaType video"))?;
        if native.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_H264) {
            return Ok(None);
        }
        let rate = native
            .GetUINT64(&MF_MT_FRAME_RATE)
            .map_err(mf("frame rate"))?;
        let Some(fps) = fps_from_ratio((rate >> 32) as u32, rate as u32) else {
            return Ok(None);
        };
        let duration = reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()
            .and_then(|v| u64::try_from(&v).ok())
            .and_then(|d| Ticks::try_from(d).ok())
            .ok_or(MediaError::Unsupported("the clip has no duration"))?;
        Ok(Some((native, fps, duration)))
    }
}

/// The next stored (compressed) video sample and its time; `None` at the end.
fn read_stored(r: &IMFSourceReader) -> Result<Option<(Ticks, IMFSample)>, MediaError> {
    loop {
        match next(r, VIDEO)? {
            Some((t, Some(s), _)) => return Ok(Some((t, s))),
            Some((_, None, _)) => continue,
            None => return Ok(None),
        }
    }
}

/// True when compressed H.264 sample `s` is marked as a clean point and its first slice is
/// an IDR slice (NAL unit type 5), matching `remux::keep_key_flag_on_idr_only`.
fn is_idr_sample(s: &IMFSample) -> bool {
    // SAFETY: plain COM queries and locked contiguous read on a live compressed sample.
    unsafe {
        if s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 0 {
            return false;
        }
        let Ok(buf) = s.ConvertToContiguousBuffer() else {
            return false;
        };
        let (mut p, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
        if buf.Lock(&mut p, None, Some(&mut len)).is_err() {
            return false;
        }
        let idr = !p.is_null()
            && len > 0
            && crate::remux::first_slice_type(std::slice::from_raw_parts(p, len as usize))
                == Some(5);
        let _ = buf.Unlock();
        idr
    }
}

/// The first `[t0, t1)` span of sound in a block starting at `start` of `frames` frames at
/// `rate`: (first frame kept, frames kept), or `None` if none of it is in the span.
fn audio_cut(
    start: Ticks,
    frames: usize,
    rate: u32,
    t0: Ticks,
    t1: Ticks,
) -> Option<(usize, usize)> {
    let at = |t: Ticks| {
        let f = (i128::from(t - start) * i128::from(rate) + i128::from(TICKS_PER_SECOND) / 2)
            / i128::from(TICKS_PER_SECOND);
        f.clamp(0, frames as i128) as usize
    };
    let (from, to) = (at(t0), at(t1));
    (to > from).then_some((from, to - from))
}

/// Free-threaded system-memory `IMFSample` handed from the decode/repack thread to the
/// encoder thread.
struct SendSample(IMFSample);

// SAFETY: `IMFSample` built from `MFCreateSample` + `MFCreateMemoryBuffer` is a free-threaded
// Media Foundation COM object with no apartment affinity, used on MTA threads (`MfRuntime`).
unsafe impl Send for SendSample {}

/// Video stream metadata discovered on the decode thread so the encoder thread can initialise
/// `AudioIn` and `IMFSinkWriter` (the hardware H.264 MFT) in parallel with `start_at` and the
/// initial decoded frames.
struct VideoMeta {
    fps: u8,
    bitrate: u32,
    predicted_out: Size,
}

/// One repacked video frame ready to hand to `Writer::video`.
struct ReadyFrame {
    at: Ticks,
    duration: Ticks,
    until: Ticks,
    sample: SendSample,
    out_size: Size,
}

/// A closed frame queue alone does not mean the cut is complete. A decoder
/// can stop unexpectedly after sending some pictures. Drain the queue and
/// join it before letting a successful write replace the destination.
fn with_decoder(
    cancelled: &AtomicBool,
    decode: impl FnOnce() + Send,
    write: impl FnOnce() -> Result<(), MediaError>,
) -> Result<(), MediaError> {
    std::thread::scope(|scope| {
        let producer = crate::clip_worker::spawn(scope, "trim decoder", decode)?;
        let result = write();
        cancelled.store(true, Ordering::Release);
        let decoded = producer.join();
        result?;
        decoded.map_err(|_| MediaError::Encoder("trim: decoder thread failed".into()))
    })
}

/// A 4K NV12 picture costs about 12 MiB. The hardware writer can accept
/// most of a smart trim's first second before returning any of it. Let it
/// catch up without dropping pictures. If the driver needs more input to
/// make progress, stop limiting the queue for the rest of this encode.
fn wait_for_head(in_flight: impl Fn() -> u64, budget: Duration) -> bool {
    const HEAD_QUEUE: u64 = 8;
    let start = Instant::now();
    while in_flight() >= HEAD_QUEUE {
        if start.elapsed() >= budget {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// Decodes and encodes again into `out`: the range with its sound, or the smart trim's
/// `head` of it. Every Media Foundation object is released before it returns, so the file at
/// `out` is closed. `hardware_failed` tells whether a failure came from a hardware encoder
/// taking or finishing the frames (worth a try in software).
fn encode(
    src: &Path,
    range: TrimRange,
    out_path: &Path,
    progress: &dyn Fn(f32) -> bool,
    hardware: bool,
    head: Option<Head>,
    hardware_failed: &mut bool,
) -> Result<(), MediaError> {
    *hardware_failed = false;
    let url = HSTRING::from(src.as_os_str());
    let sound = head.is_none();
    // Where the part written ends, from the clip's start.
    let end_of = |fps| match head {
        Some(h) => h.until,
        None => time_of(range.last.saturating_add(1), fps),
    };
    let cancelled = AtomicBool::new(false);
    let (meta_tx, meta_rx) = mpsc::sync_channel::<Result<VideoMeta, MediaError>>(1);
    let (frame_tx, frame_rx) = mpsc::sync_channel::<Result<ReadyFrame, MediaError>>(DECODE_QUEUE);

    let url_ref = &url;
    let cancel_ref = &cancelled;
    with_decoder(
        &cancelled,
        move || {
            let _mf = match MfRuntime::start() {
                Ok(m) => m,
                Err(e) => {
                    let _ = meta_tx.send(Err(e));
                    return;
                }
            };
            let mut video = match VideoIn::open(url_ref) {
                Ok(v) => v,
                Err(e) => {
                    let _ = meta_tx.send(Err(e));
                    return;
                }
            };
            let fps = video.fps;
            if !valid_trim(range, frame_count(video.duration, fps)) {
                let _ = meta_tx.send(Err(MediaError::Unsupported(
                    "the trim range is outside the clip",
                )));
                return;
            }
            let t0 = time_of(range.first, fps);
            let t1 = end_of(fps);
            let last_tick = match head {
                // The key frame is strictly after the cut and starts the tail.
                Some(h) => h.until - 1,
                None => last_time_of(range.last, fps),
            };
            if sound && t1 - t0 < TOO_SHORT {
                let _ = meta_tx.send(Err(MediaError::TooShort));
                return;
            }
            let span = t1 - t0;
            let meta = VideoMeta {
                fps,
                bitrate: video.bitrate,
                predicted_out: video.predicted_out,
            };
            if meta_tx.send(Ok(meta)).is_err() {
                return;
            }
            if cancel_ref.load(Ordering::Acquire) {
                return;
            }

            // Decode and repack frames in parallel with `Writer::create` and `WriteSample`.
            let (first, mut next_frame) = match video.start_at(range.first, t0) {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = frame_tx.send(Err(e));
                    return;
                }
            };
            let mut cur = match video.repack(&first) {
                Ok(s) => Some((0i64, s, first.time + first.duration - t0, video.out)),
                Err(e) => {
                    let _ = frame_tx.send(Err(e));
                    return;
                }
            };
            while let Some((at, sample, end, out_size)) = cur.take() {
                if cancel_ref.load(Ordering::Acquire) {
                    return;
                }
                let (following, continues) = match next_frame.take() {
                    Some(f) if f.time <= last_tick => (Some(f), true),
                    Some(_) => (None, true),
                    None => (None, false),
                };
                let until = match &following {
                    Some(f) => f.time - t0,
                    // The source goes on past `last` (or gives the frame no duration): the last
                    // frame lasts to the end of the range, as the sound does.
                    None if continues || end <= at => span,
                    None => end.min(span),
                };
                let ready = ReadyFrame {
                    at,
                    duration: (until - at).max(1),
                    until,
                    sample: SendSample(sample),
                    out_size,
                };
                if frame_tx.send(Ok(ready)).is_err() {
                    return;
                }
                if let Some(f) = following {
                    if cancel_ref.load(Ordering::Acquire) {
                        return;
                    }
                    let repacked = match video.repack(&f) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = frame_tx.send(Err(e));
                            return;
                        }
                    };
                    cur = Some((f.time - t0, repacked, f.time + f.duration - t0, video.out));
                    next_frame = match video.read() {
                        Ok(n) => n,
                        Err(e) => {
                            let _ = frame_tx.send(Err(e));
                            return;
                        }
                    };
                }
            }
        },
        || -> Result<(), MediaError> {
            // The smart trim already read the native type. Open its picture-only
            // writer while the decoder starts. A miss or failed open takes the
            // ordinary path below with the decoder's parameters and fallbacks.
            let prepared = head
                .and_then(|h| h.expected)
                .filter(|_| hardware)
                .and_then(|f| {
                    Writer::open(out_path, f.size, f.fps, f.bitrate, None, true)
                        .ok()
                        .map(|writer| (f, writer))
                });
            let meta = meta_rx
                .recv()
                .map_err(|_| MediaError::Encoder("trim: decoder thread stopped".into()))??;
            let fps = meta.fps;
            let t0 = time_of(range.first, fps);
            let t1 = end_of(fps);
            let span = t1 - t0;
            // Times are read at the clip's rate; the encoder is set to the writer's.
            let fps = head.and_then(|h| h.writer_fps).unwrap_or(fps);
            let mut audio = if sound {
                AudioIn::open(&url, t0)?
            } else {
                None
            };

            // Open the writer using the native display aperture in parallel with the decoder
            // seeking and producing the first frames. If frame 0 reports a different actual
            // size, recreate the writer before writing any sample.
            let mut writer_size = meta.predicted_out;
            // Release a mismatched writer before reopening the same file.
            let prepared = prepared.filter(|(f, _)| f.matches(&meta, fps));
            let mut out = if let Some((_, writer)) = prepared {
                Some(writer)
            } else if writer_size.w > 0 && writer_size.h > 0 {
                let bitrate = meta.bitrate.max(bitrate_bps(writer_size, fps));
                Some(Writer::create(
                    out_path,
                    writer_size,
                    fps,
                    bitrate,
                    audio.as_ref(),
                    hardware,
                )?)
            } else {
                None
            };

            let mut limit_head = head.is_some();
            let mut loop_result: Result<(), MediaError> = Ok(());
            for item in &frame_rx {
                let frame = match item {
                    Ok(f) => f,
                    Err(e) => {
                        loop_result = Err(e);
                        break;
                    }
                };
                if out.is_none() || writer_size != frame.out_size {
                    drop(out.take());
                    writer_size = frame.out_size;
                    let bitrate = meta.bitrate.max(bitrate_bps(writer_size, fps));
                    out = Some(Writer::create(
                        out_path,
                        writer_size,
                        fps,
                        bitrate,
                        audio.as_ref(),
                        hardware,
                    )?);
                }
                let Some(writer) = out.as_mut() else {
                    loop_result = Err(MediaError::Unsupported("the clip's picture is empty"));
                    break;
                };
                if limit_head && writer.hardware && large_picture(writer_size) {
                    limit_head = wait_for_head(
                        || in_encoder(&writer.writer, writer.video),
                        Duration::from_millis(50),
                    );
                }
                if let Err(e) = writer.video(&frame.sample.0, frame.at, frame.duration) {
                    loop_result = Err(e);
                    break;
                }
                if let Some(a) = &mut audio
                    && let Err(e) = a.copy_until(writer, frame.until.min(span), t0, t1)
                {
                    loop_result = Err(e);
                    break;
                }
                if !progress((frame.until as f64 / span as f64).clamp(0.0, 1.0) as f32) {
                    cancelled.store(true, Ordering::Release);
                    loop_result = Err(MediaError::Cancelled);
                    break;
                }
            }
            drop(frame_rx);

            if loop_result.is_ok() {
                if let Some(writer) = out.as_mut() {
                    if let Some(a) = &mut audio {
                        loop_result = a.copy_until(writer, span, t0, t1);
                    }
                    if loop_result.is_ok() {
                        loop_result = writer.finalize();
                    }
                } else {
                    loop_result = Err(MediaError::Encoder(
                        "trim: no video frame in the range".into(),
                    ));
                }
            } else {
                cancelled.store(true, Ordering::Release);
            }
            if let Some(writer) = out.as_ref() {
                *hardware_failed = writer.hardware && writer.failed;
            }
            loop_result
        },
    )
}

/// The decoded picture's buffer size, shown size and default stride.
type Layout = (Size, Size, Option<i32>);

/// A decoded video frame.
struct Frame {
    time: Ticks,
    duration: Ticks,
    sample: IMFSample,
    /// The layout of its picture.
    layout: Layout,
}

/// Reads the display aperture (or full frame size) from a video media type, rounded down to even.
fn even_shown_size(t: &IMFMediaType) -> Option<Size> {
    // SAFETY: plain getters on a live media type.
    unsafe {
        let s = t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let full = Size {
            w: (s >> 32) as u32,
            h: s as u32,
        };
        let mut area = [0u8; 16];
        let shown = match t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None) {
            Ok(()) => Size {
                w: u32::from_le_bytes([area[8], area[9], area[10], area[11]]).min(full.w),
                h: u32::from_le_bytes([area[12], area[13], area[14], area[15]]).min(full.h),
            },
            Err(_) => full,
        };
        Some(Size {
            w: shown.w & !1,
            h: shown.h & !1,
        })
    }
}

/// Returns `true` when `buf` has COM reference count 1, meaning neither a queued `ReadyFrame`
/// nor the sink writer's async encoder MFT still holds a reference to it.
///
/// # Safety
/// `buf` must be a live `IMFMediaBuffer` created by `MFCreateMemoryBuffer` (atomic refcount).
unsafe fn is_unique_buffer(buf: &IMFMediaBuffer) -> bool {
    // SAFETY: `buf` is a live COM interface; `AddRef` followed immediately by `Release` leaves
    // the atomic refcount unchanged and returns the exact remaining count.
    unsafe {
        let raw = buf.as_raw();
        let vtbl = &buf.vtable().base__;
        (vtbl.AddRef)(raw);
        (vtbl.Release)(raw) == 1
    }
}

/// The source's video, decoded to NV12 in memory.
struct VideoIn {
    reader: IMFSourceReader,
    fps: u8,
    duration: Ticks,
    bitrate: u32,
    /// Predicted even output size from the native stream header (confirmed on frame 0).
    predicted_out: Size,
    /// The size written: the shown picture, made even.
    out: Size,
    /// The current type's layout; `None` until read, and again after a type change.
    layout: Option<Layout>,
    /// Pooled system-memory NV12 buffers reused once their COM refcount drops back to 1.
    repack_pool: VecDeque<(u32, IMFMediaBuffer)>,
}

impl VideoIn {
    /// Opens the video decoder, preferring hardware MFTs (`MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS`)
    /// and falling back to Windows' software decoder if hardware setup fails.
    fn open(url: &HSTRING) -> Result<VideoIn, MediaError> {
        match Self::open_with(url, true) {
            Ok(v) => Ok(v),
            Err(e) => {
                tracing::warn!("trim: hardware video decode unavailable ({e}); using software");
                Self::open_with(url, false)
            }
        }
    }

    fn open_with(url: &HSTRING, hardware: bool) -> Result<VideoIn, MediaError> {
        let reader = only_stream_with_hw(url, VIDEO, hardware)?;
        // SAFETY: plain Media Foundation calls on objects this function owns.
        unsafe {
            let native = reader
                .GetNativeMediaType(VIDEO, 0)
                .map_err(mf("GetNativeMediaType video"))?;
            let predicted_out = even_shown_size(&native).unwrap_or_default();
            let rate = native
                .GetUINT64(&MF_MT_FRAME_RATE)
                .map_err(mf("frame rate"))?;
            let fps = fps_from_ratio((rate >> 32) as u32, rate as u32)
                .ok_or(MediaError::Unsupported("the clip has no frame rate"))?;
            let bitrate = native.GetUINT32(&MF_MT_AVG_BITRATE).unwrap_or(0);
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|v| u64::try_from(&v).ok())
                .and_then(|d| Ticks::try_from(d).ok())
                .ok_or(MediaError::Unsupported("the clip has no duration"))?;
            let t = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(mf("type"))?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(mf("type"))?;
            reader
                .SetCurrentMediaType(VIDEO, None, &t)
                .map_err(mf("SetCurrentMediaType NV12"))?;
            Ok(VideoIn {
                reader,
                fps,
                duration,
                bitrate,
                predicted_out,
                out: Size::default(),
                layout: None,
                repack_pool: VecDeque::new(),
            })
        }
    }

    /// Seeks to `t0`, the start of frame `first`, and returns the frame shown at `first` and
    /// the one after it (`None` at the end). Should the seek land after `first`, decoding
    /// starts again from the beginning.
    fn start_at(&mut self, first: u64, t0: Ticks) -> Result<(Frame, Option<Frame>), MediaError> {
        for from in [t0, 0] {
            seek(&self.reader, from)?;
            let mut shown: Option<Frame> = None;
            let after = loop {
                match self.read()? {
                    Some(f) if nearest_frame(f.time, self.fps) <= first => shown = Some(f),
                    other => break other,
                };
            };
            match (shown, after) {
                (Some(s), after) => return Ok((s, after)),
                // The clip starts after `t0` (only possible from the very beginning): its
                // first frame stands for frame 0.
                (None, Some(a)) if from == 0 => {
                    let next = self.read()?;
                    return Ok((a, next));
                }
                (None, Some(_)) => {}
                (None, None) => break,
            }
        }
        Err(MediaError::Encoder(
            "trim: no video frame in the range".into(),
        ))
    }

    /// The next decoded frame; `None` at the end.
    fn read(&mut self) -> Result<Option<Frame>, MediaError> {
        loop {
            let Some((time, sample, type_changed)) = next(&self.reader, VIDEO)? else {
                return Ok(None);
            };
            if type_changed {
                self.layout = None;
            }
            let Some(sample) = sample else { continue };
            // SAFETY: plain getter on a live sample.
            let duration = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
            let layout = match self.layout {
                Some(l) => l,
                None => *self.layout.insert(self.current_layout()?),
            };
            if self.out == Size::default() {
                let (_, shown, _) = layout;
                self.out = Size {
                    w: shown.w & !1,
                    h: shown.h & !1,
                };
                if self.out.w == 0 || self.out.h == 0 {
                    return Err(MediaError::Unsupported("the clip's picture is empty"));
                }
            }
            return Ok(Some(Frame {
                time,
                duration,
                sample,
                layout,
            }));
        }
    }

    /// The current type's layout. The type can change after the first frame (the decoder
    /// learns the real size); the reader flags the sample that brings the new type.
    fn current_layout(&self) -> Result<Layout, MediaError> {
        // SAFETY: plain getters on a live reader and type; the blob fits `area`.
        unsafe {
            let t = self
                .reader
                .GetCurrentMediaType(VIDEO)
                .map_err(mf("GetCurrentMediaType"))?;
            let s = t.GetUINT64(&MF_MT_FRAME_SIZE).map_err(mf("frame size"))?;
            let full = Size {
                w: (s >> 32) as u32,
                h: s as u32,
            };
            // MFVideoArea: two MFOffsets (4 bytes each), then the area's width and height.
            let mut area = [0u8; 16];
            let shown = match t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None) {
                Ok(()) => Size {
                    w: u32::from_le_bytes([area[8], area[9], area[10], area[11]]).min(full.w),
                    h: u32::from_le_bytes([area[12], area[13], area[14], area[15]]).min(full.h),
                },
                Err(_) => full,
            };
            let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).ok().map(|v| v as i32);
            Ok((full, shown, stride))
        }
    }

    /// Acquires a pooled `IMFMediaBuffer` of `len` bytes that is no longer referenced by the
    /// encoder thread or async MFT, or allocates a fresh one when all pooled buffers are in use.
    fn acquire_repack_buffer(&mut self, len: u32) -> windows::core::Result<IMFMediaBuffer> {
        // Drop any stale buffers from an earlier picture size.
        self.repack_pool.retain(|(size, _)| *size == len);
        if let Some(pos) = self.repack_pool.iter().position(|(_, buf)| {
            // SAFETY: every buffer in `repack_pool` was created by `MFCreateMemoryBuffer`.
            unsafe { is_unique_buffer(buf) }
        }) && let Some((_, buf)) = self.repack_pool.remove(pos)
        {
            return Ok(buf);
        }
        // SAFETY: plain Media Foundation allocation for `len` bytes.
        unsafe { MFCreateMemoryBuffer(len) }
    }

    /// `f` as a tight NV12 sample of the written size (the decoder's padding rows and columns
    /// left out). Zero-copy wraps already tight-packed buffers (`stride == out.w && full_h ==
    /// out.h && first == start`) when `GetCurrentLength() == len`, and reuses pooled buffers
    /// across padded frames instead of allocating per frame.
    fn repack(&mut self, f: &Frame) -> Result<IMFSample, MediaError> {
        let (full, shown, stride) = f.layout;
        let out = self.out;
        if shown.w < out.w || shown.h < out.h || full.h < out.h {
            return Err(MediaError::Encoder(
                "trim: the clip's picture size changed".into(),
            ));
        }
        let (w, h) = (out.w as usize, out.h as usize);
        let full_h = full.h as usize;
        let y_bytes = w * h;
        let uv_rows = h / 2;
        let uv_bytes = w * uv_rows;
        let bytes = y_bytes + uv_bytes;
        let len = u32::try_from(bytes).map_err(|_| MediaError::Unsupported("picture too large"))?;
        // SAFETY: the source buffer stays locked while read and the luma and chroma plane
        // spans are validated against `[begin, end]` before any copy; the pooled or new buffer
        // is uniquely owned and locked for `bytes` bytes while written.
        unsafe {
            let src = f
                .sample
                .ConvertToContiguousBuffer()
                .map_err(mf("ConvertToContiguousBuffer"))?;
            let two_d = src.cast::<IMF2DBuffer2>().ok();
            let (mut first, mut pitch) = (std::ptr::null_mut::<u8>(), 0i32);
            let (mut start, mut length) = (std::ptr::null_mut::<u8>(), 0u32);
            match &two_d {
                Some(b) => b
                    .Lock2DSize(
                        MF2DBuffer_LockFlags_Read,
                        &mut first,
                        &mut pitch,
                        &mut start,
                        &mut length,
                    )
                    .map_err(mf("Lock2DSize"))?,
                None => {
                    src.Lock(&mut start, None, Some(&mut length))
                        .map_err(mf("Lock"))?;
                    first = start;
                    pitch = stride.unwrap_or(full.w as i32);
                }
            }
            let unlock = || match &two_d {
                Some(b) => b.Unlock2D().map_err(mf("Unlock2D")),
                None => src.Unlock().map_err(mf("Unlock")),
            };
            let stride_u = usize::try_from(pitch).ok();
            let begin = start as usize;
            let end = begin.checked_add(length as usize);
            let uv_offset = stride_u.and_then(|s| full_h.checked_mul(s));
            let valid = !first.is_null()
                && !start.is_null()
                && stride_u.is_some_and(|s| s >= w)
                && (first as usize) >= begin
                && end.is_some_and(|end| {
                    let Some(s) = stride_u else {
                        return false;
                    };
                    let Some(uv_off) = uv_offset else {
                        return false;
                    };
                    // Last byte of the luma plane (row `h - 1`, col `w`) and last byte of the
                    // chroma plane (row `full_h + uv_rows - 1`, col `w`). Because `s >= w` and
                    // `first >= begin`, every interior row lies within `[begin, end]`.
                    let y_last_end = h
                        .checked_sub(1)
                        .and_then(|r| r.checked_mul(s))
                        .and_then(|o| o.checked_add(w))
                        .and_then(|o| (first as usize).checked_add(o));
                    let uv_last_end = uv_rows
                        .checked_sub(1)
                        .and_then(|r| r.checked_mul(s))
                        .and_then(|o| uv_off.checked_add(o))
                        .and_then(|o| o.checked_add(w))
                        .and_then(|o| (first as usize).checked_add(o));
                    y_last_end.is_some_and(|e| e <= end) && uv_last_end.is_some_and(|e| e <= end)
                });
            if !valid {
                let _ = unlock();
                return Err(MediaError::Encoder(
                    "trim: the decoded picture's layout is unexpected".into(),
                ));
            }
            let stride_u = stride_u.unwrap_or(0);
            let uv_off = uv_offset.unwrap_or(0);
            // Zero-copy fast-path: when the decoded NV12 buffer is already tightly packed
            // from byte 0 with exact length `len`, wrap it in a fresh sample without
            // allocating or copying `bytes` (12.4 MB at 4K).
            if stride_u == w
                && full_h == h
                && first == start
                && src.GetCurrentLength().ok() == Some(len)
            {
                unlock()?;
                let s = MFCreateSample().map_err(mf("MFCreateSample"))?;
                s.AddBuffer(&src).map_err(mf("AddBuffer"))?;
                return Ok(s);
            }
            let copied = self.acquire_repack_buffer(len).and_then(|buf| {
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None)?;
                if stride_u == w && full_h == h {
                    std::ptr::copy_nonoverlapping(first, p, bytes);
                } else if stride_u == w {
                    // Tightly packed rows with vertical macroblock padding (e.g. 1920x1088 ->
                    // 1920x1080): copy luma and chroma planes in 2 contiguous calls instead of
                    // `h + h/2` per-row copies.
                    std::ptr::copy_nonoverlapping(first, p, y_bytes);
                    std::ptr::copy_nonoverlapping(first.add(uv_off), p.add(y_bytes), uv_bytes);
                } else {
                    for y in 0..h {
                        std::ptr::copy_nonoverlapping(first.add(y * stride_u), p.add(y * w), w);
                    }
                    let src_uv = first.add(uv_off);
                    let dst_uv = p.add(y_bytes);
                    for y in 0..uv_rows {
                        std::ptr::copy_nonoverlapping(
                            src_uv.add(y * stride_u),
                            dst_uv.add(y * w),
                            w,
                        );
                    }
                }
                buf.Unlock()?;
                buf.SetCurrentLength(len)?;
                Ok(buf)
            });
            unlock()?;
            let buf = copied.map_err(mf("NV12 copy"))?;
            let s = MFCreateSample().map_err(mf("MFCreateSample"))?;
            s.AddBuffer(&buf).map_err(mf("AddBuffer"))?;
            if self.repack_pool.len() < REPACK_POOL_CAP {
                self.repack_pool.push_back((len, buf));
            }
            Ok(s)
        }
    }
}

/// A separate sound reader is opened only once the video can be copied.
enum CutAudio<'a> {
    Shared(AudioIn),
    Separate(&'a HSTRING, Ticks),
}

impl CutAudio<'_> {
    fn open(self) -> Result<Option<AudioIn>, MediaError> {
        match self {
            Self::Shared(audio) => Ok(Some(audio)),
            Self::Separate(url, t0) => AudioIn::open(url, t0),
        }
    }
}

/// Seeking both streams to the sound's lead-in can add a group of pictures
/// before the cut. For a still screen this can be minutes of sound. Keep
/// independent seeks for short ranges and long or unknown key frame intervals.
fn share_position(
    t0: Ticks,
    t1: Ticks,
    keys: impl FnOnce(Ticks) -> Option<(Ticks, Option<Ticks>)>,
) -> bool {
    const LIMIT: Ticks = 2 * TICKS_PER_SECOND;
    t0 == 0
        || (t1 - t0 >= LIMIT
            && matches!(keys((t0 - AUDIO_LEAD).max(0)), Some((prev, Some(next))) if next - prev <= LIMIT))
}

/// Read interleaved H.264 and AAC from one file position. The copy loop
/// already advances the sound to the end of each picture.
fn seek_for_copy<'a>(
    url: &'a HSTRING,
    reader: &mut IMFSourceReader,
    t0: Ticks,
    t1: Ticks,
) -> Result<CutAudio<'a>, MediaError> {
    if share_position(t0, t1, |t| KeyFrames::for_reader(reader)?.around(t))
        && let Some(native) = native_aac(reader)
    {
        if let Some(audio) = enable_audio(reader, &native, t0) {
            return Ok(CutAudio::Shared(audio));
        }
        // Selection, conversion or seek failed. Start again with video alone.
        *reader = only_stream(url, VIDEO)?;
    }
    seek(reader, t0)?;
    Ok(CutAudio::Separate(url, t0))
}

fn native_aac(reader: &IMFSourceReader) -> Option<IMFMediaType> {
    // SAFETY: plain queries on this cut's reader and its source type.
    unsafe {
        let native = reader.GetNativeMediaType(AUDIO, 0).ok()?;
        (native.GetGUID(&MF_MT_SUBTYPE).ok()? == MFAudioFormat_AAC).then_some(native)
    }
}

fn enable_audio(reader: &IMFSourceReader, native: &IMFMediaType, t0: Ticks) -> Option<AudioIn> {
    // SAFETY: local reader, before its first read. Both handles stay on this thread.
    unsafe { reader.SetStreamSelection(AUDIO, true) }.ok()?;
    AudioIn::on_reader(reader.clone(), native, t0).ok()
}

/// The source's sound, decoded to 16-bit PCM, from a little before the cut.
struct AudioIn {
    reader: IMFSourceReader,
    /// The PCM type read (also the writer's input type).
    pcm: IMFMediaType,
    rate: u32,
    block: usize,
    aac_bytes: u32,
    /// A decoded block not yet written: its time and its sample.
    held: Option<(Ticks, IMFSample)>,
    done: bool,
}

impl AudioIn {
    /// `None` when the clip has no sound track.
    fn open(url: &HSTRING, t0: Ticks) -> Result<Option<AudioIn>, MediaError> {
        // The picture reader can still be open when opening a second
        // reader fails. Only an absent track permits a silent copy.
        let reader = media_file::reader(url, None).map_err(mf("open trim sound"))?;
        // SAFETY: plain query on the reader just opened.
        let native = match unsafe { reader.GetNativeMediaType(AUDIO, 0) } {
            Ok(t) => t,
            Err(e) if e.code() == MF_E_INVALIDSTREAMNUMBER => return Ok(None),
            Err(e) => return Err(mf("trim sound type")(e)),
        };
        select_only(&reader, AUDIO)?;
        Self::on_reader(reader, &native, t0).map(Some)
    }

    fn on_reader(
        reader: IMFSourceReader,
        native: &IMFMediaType,
        t0: Ticks,
    ) -> Result<AudioIn, MediaError> {
        // SAFETY: plain Media Foundation calls on objects this function owns.
        unsafe {
            let aac_bytes = native
                .GetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND)
                .ok()
                .filter(|b| AAC_BYTES.contains(b))
                .unwrap_or(24_000);
            let t = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(mf("type"))?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                .map_err(mf("type"))?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(mf("type"))?;
            reader
                .SetCurrentMediaType(AUDIO, None, &t)
                .map_err(mf("SetCurrentMediaType PCM"))?;
            let pcm = reader
                .GetCurrentMediaType(AUDIO)
                .map_err(mf("GetCurrentMediaType"))?;
            let rate = pcm
                .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                .map_err(mf("sample rate"))?;
            let channels = pcm
                .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                .map_err(mf("channels"))?;
            if rate == 0 || channels == 0 {
                return Err(MediaError::Unsupported(
                    "invalid sound rate or channel count",
                ));
            }
            seek(&reader, (t0 - AUDIO_LEAD).max(0))?;
            Ok(AudioIn {
                reader,
                pcm,
                rate,
                block: channels as usize * 2,
                aac_bytes,
                held: None,
                done: false,
            })
        }
    }

    /// Writes the sound of `[t0, t1)` that starts before output time `until`.
    fn copy_until(
        &mut self,
        out: &mut Writer,
        until: Ticks,
        t0: Ticks,
        t1: Ticks,
    ) -> Result<(), MediaError> {
        while !self.done {
            let (time, sample) = match self.held.take() {
                Some(h) => h,
                None => match next(&self.reader, AUDIO)? {
                    Some((time, Some(s), _)) => (time, s),
                    Some((_, None, _)) => continue,
                    None => {
                        self.done = true;
                        break;
                    }
                },
            };
            if time >= t1 {
                self.done = true;
                break;
            }
            if time - t0 >= until {
                self.held = Some((time, sample));
                break;
            }
            self.write_part(out, time, &sample, t0, t1)?;
        }
        Ok(())
    }

    /// Writes the part of one decoded block inside `[t0, t1)`.
    fn write_part(
        &self,
        out: &mut Writer,
        time: Ticks,
        sample: &IMFSample,
        t0: Ticks,
        t1: Ticks,
    ) -> Result<(), MediaError> {
        // SAFETY: the source buffer stays locked while its first `len` bytes are read; the
        // part copied lies within them (`audio_cut` keeps to `frames`); the new buffer is
        // locked for the part's size while written.
        unsafe {
            let src = sample
                .ConvertToContiguousBuffer()
                .map_err(mf("ConvertToContiguousBuffer"))?;
            let (mut p, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
            src.Lock(&mut p, None, Some(&mut len)).map_err(mf("Lock"))?;
            let frames = if p.is_null() {
                0
            } else {
                len as usize / self.block
            };
            let cut = audio_cut(time, frames, self.rate, t0, t1);
            // Zero-copy interior fast-path: 99.9% of PCM blocks lie strictly inside `[t0, t1)`
            // (`from == 0 && n == frames`), so wrap the existing buffer directly without
            // allocating `MFCreateMemoryBuffer` or running `memcpy`.
            if let Some((0, n)) = cut
                && n == frames
                && n > 0
            {
                src.Unlock().map_err(mf("Unlock"))?;
                let s = MFCreateSample().map_err(mf("MFCreateSample"))?;
                s.AddBuffer(&src).map_err(mf("AddBuffer"))?;
                let rate = i64::from(self.rate);
                let at = time - t0;
                return out.audio(&s, at.max(0), n as i64 * TICKS_PER_SECOND / rate);
            }
            let part = cut.map(|(from, n)| {
                let bytes = n * self.block;
                let copied = MFCreateMemoryBuffer(bytes as u32).and_then(|buf| {
                    let mut q = std::ptr::null_mut();
                    buf.Lock(&mut q, None, None)?;
                    std::ptr::copy_nonoverlapping(p.add(from * self.block), q, bytes);
                    buf.Unlock()?;
                    buf.SetCurrentLength(bytes as u32)?;
                    Ok(buf)
                });
                (from, n, copied)
            });
            src.Unlock().map_err(mf("Unlock"))?;
            let Some((from, n, copied)) = part else {
                return Ok(());
            };
            let buf = copied.map_err(mf("PCM copy"))?;
            let s = MFCreateSample().map_err(mf("MFCreateSample"))?;
            s.AddBuffer(&buf).map_err(mf("AddBuffer"))?;
            let rate = i64::from(self.rate);
            let at = time - t0 + from as i64 * TICKS_PER_SECOND / rate;
            out.audio(&s, at.max(0), n as i64 * TICKS_PER_SECOND / rate)
        }
    }
}

/// A source reader giving only `stream`.
fn only_stream(url: &HSTRING, stream: u32) -> Result<IMFSourceReader, MediaError> {
    only_stream_with_hw(url, stream, false)
}

/// A source reader giving only `stream`, enabling hardware transforms when `hardware` is true.
fn only_stream_with_hw(
    url: &HSTRING,
    stream: u32,
    hardware: bool,
) -> Result<IMFSourceReader, MediaError> {
    let attrs = if hardware {
        let a = attributes(1)?;
        // SAFETY: plain attribute call on an object this function owns.
        unsafe {
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .map_err(mf("source reader attributes"))?;
        }
        Some(a)
    } else {
        None
    };
    let r = media_file::reader(url, attrs.as_ref()).map_err(mf("MFCreateSourceReaderFromURL"))?;
    select_only(&r, stream)?;
    Ok(r)
}

fn select_only(r: &IMFSourceReader, stream: u32) -> Result<(), MediaError> {
    // SAFETY: the reader is live and no reads are in flight.
    unsafe {
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(mf("SetStreamSelection"))?;
        r.SetStreamSelection(stream, true)
            .map_err(mf("SetStreamSelection"))
    }
}

/// Seeks `r` to `t` (typically lands on the key frame at or before it).
fn seek(r: &IMFSourceReader, t: Ticks) -> Result<(), MediaError> {
    let at = PROPVARIANT::from(t);
    // SAFETY: `at` is a VT_I8 position in 100 ns units (GUID_NULL) and outlives the call.
    unsafe { r.SetCurrentPosition(&GUID::zeroed(), &at) }.map_err(mf("SetCurrentPosition"))
}

/// The next sample of `stream` and whether the stream's type changed with it; `Ok(None)` at
/// the end.
fn next(
    r: &IMFSourceReader,
    stream: u32,
) -> Result<Option<(Ticks, Option<IMFSample>, bool)>, MediaError> {
    let (mut flags, mut time) = (0u32, 0i64);
    let mut sample = None;
    // SAFETY: every out pointer is valid for the call.
    unsafe {
        r.ReadSample(
            stream,
            0,
            None,
            Some(&mut flags),
            Some(&mut time),
            Some(&mut sample),
        )
    }
    .map_err(mf("ReadSample"))?;
    if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
        return Err(MediaError::Encoder("trim: the source reader failed".into()));
    }
    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 && sample.is_none() {
        return Ok(None);
    }
    let type_changed = flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0;
    Ok(Some((time, sample, type_changed)))
}

/// The new file: H.264 and, when the source has sound, AAC, in a plain MP4.
struct Writer {
    writer: IMFSinkWriter,
    video: u32,
    audio: Option<u32>,
    /// A hardware encoder was loaded.
    hardware: bool,
    /// `WriteSample` or `Finalize` failed.
    failed: bool,
}

impl Writer {
    /// Opens a plain MP4 sink writer passing compressed video stream `native_video` through
    /// losslessly (no video re-encode) while encoding trimmed PCM audio to AAC.
    fn open_passthrough(
        path: &Path,
        native_video: &IMFMediaType,
        audio: Option<&AudioIn>,
    ) -> Result<Writer, MediaError> {
        let a = attributes(2)?;
        // SAFETY: plain attribute and sink writer calls on objects this function owns.
        unsafe {
            let set = |r: windows::core::Result<()>| r.map_err(mf("sink writer attributes"));
            set(a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4))?;
            set(a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0))?;
            let w = media_file::reserved_writer(path, &a)
                .map_err(mf_write("MFCreateSinkWriterFromURL"))?;
            let video = w.AddStream(native_video).map_err(mf("AddStream video"))?;
            let audio = Self::add_audio(&w, audio)?;
            w.BeginWriting().map_err(mf_write("BeginWriting"))?;
            Ok(Writer {
                writer: w,
                video,
                audio,
                hardware: false,
                failed: false,
            })
        }
    }

    /// With `hardware` (and a size accepted by hardware encoders, [`uses_hardware_encoder`]),
    /// tries a hardware encoder first (it takes the frames from memory), then Windows'
    /// software one; otherwise only the software one.
    fn create(
        path: &Path,
        size: Size,
        fps: u8,
        bitrate: u32,
        audio: Option<&AudioIn>,
        hardware: bool,
    ) -> Result<Writer, MediaError> {
        let hardware = hardware && uses_hardware_encoder(size);
        match Writer::open(path, size, fps, bitrate, audio, hardware) {
            Ok(w) => Ok(w),
            Err(e) if hardware => {
                tracing::warn!("trim: hardware encoding unavailable ({e}); using software");
                Writer::open(path, size, fps, bitrate, audio, false)
            }
            Err(e) => Err(e),
        }
    }

    fn open(
        path: &Path,
        size: Size,
        fps: u8,
        bitrate: u32,
        audio: Option<&AudioIn>,
        hardware: bool,
    ) -> Result<Writer, MediaError> {
        let a = attributes(2)?;
        // SAFETY: plain attribute and sink writer calls on objects this function owns; the
        // strings and types outlive the calls.
        unsafe {
            let set = |r: windows::core::Result<()>| r.map_err(mf("sink writer attributes"));
            set(a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4))?;
            // Throttling stays on: frames and sound go in by time from this thread, so a
            // blocked write only waits for the encoder (which bounds the memory used).
            set(a.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(hardware),
            ))?;
            let w = media_file::reserved_writer(path, &a)
                .map_err(mf_write("MFCreateSinkWriterFromURL"))?;

            let h264 = video_type(&MFVideoFormat_H264, size, fps)?;
            let set = |r: windows::core::Result<()>| r.map_err(mf("H.264 type"));
            set(h264.SetUINT32(&MF_MT_AVG_BITRATE, bitrate))?;
            set(h264.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32))?;
            let video = w.AddStream(&h264).map_err(mf("AddStream video"))?;
            // As the recorder: a key frame every second, no B-frames.
            let params = attributes(2)?;
            set(params.SetUINT32(&CODECAPI_AVEncMPVGOPSize, u32::from(fps)))?;
            set(params.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0))?;
            w.SetInputMediaType(video, &video_type(&MFVideoFormat_NV12, size, fps)?, &params)
                .map_err(mf("SetInputMediaType video"))?;

            let audio = Self::add_audio(&w, audio)?;
            w.BeginWriting().map_err(mf_write("BeginWriting"))?;
            let hardware = loaded_hardware_encoder(&w, video);
            tracing::info!(
                "trim: {}x{} at {fps} fps, {bitrate} bit/s, {} encoder",
                size.w,
                size.h,
                if hardware { "hardware" } else { "software" }
            );
            Ok(Writer {
                writer: w,
                video,
                audio,
                hardware,
                failed: false,
            })
        }
    }

    /// Both video paths feed the same trimmed PCM samples to the AAC encoder.
    fn add_audio(
        writer: &IMFSinkWriter,
        audio: Option<&AudioIn>,
    ) -> Result<Option<u32>, MediaError> {
        let Some(a) = audio else {
            return Ok(None);
        };
        // SAFETY: the writer and both media types are live for the calls.
        unsafe {
            let aac = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
            let set = |r: windows::core::Result<()>| r.map_err(mf("AAC type"));
            set(aac.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio))?;
            set(aac.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC))?;
            set(aac.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, a.rate))?;
            set(aac.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, (a.block / 2) as u32))?;
            set(aac.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))?;
            set(aac.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, a.aac_bytes))?;
            let s = writer.AddStream(&aac).map_err(mf("AddStream audio"))?;
            writer
                .SetInputMediaType(s, &a.pcm, None)
                .map_err(mf("SetInputMediaType audio"))?;
            Ok(Some(s))
        }
    }

    fn video(&mut self, s: &IMFSample, time: Ticks, duration: Ticks) -> Result<(), MediaError> {
        self.write(self.video, s, time, duration)
    }

    fn audio(&mut self, s: &IMFSample, time: Ticks, duration: Ticks) -> Result<(), MediaError> {
        match self.audio {
            Some(a) => self.write(a, s, time, duration),
            None => Ok(()),
        }
    }

    fn write(
        &mut self,
        stream: u32,
        s: &IMFSample,
        time: Ticks,
        duration: Ticks,
    ) -> Result<(), MediaError> {
        // SAFETY: plain calls on a live sample and writer.
        unsafe {
            s.SetSampleTime(time).map_err(mf("SetSampleTime"))?;
            s.SetSampleDuration(duration)
                .map_err(mf("SetSampleDuration"))?;
            let r = self.writer.WriteSample(stream, s);
            self.failed |= r.is_err();
            r.map_err(mf_write("WriteSample"))
        }
    }

    fn finalize(&mut self) -> Result<(), MediaError> {
        // SAFETY: plain call on a live writer.
        let r = unsafe { self.writer.Finalize() };
        self.failed |= r.is_err();
        r.map_err(mf_write("Finalize"))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn cancellation_during_close_keeps_the_old_copy() -> Result<(), Box<dyn std::error::Error>> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&root)?;
        let dir = root.join(format!("facet-trim-close-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let temp = dir.join("temporary.mp4");
        let dst = dir.join("result.mp4");
        std::fs::write(&temp, b"finished")?;
        std::fs::write(&dst, b"original")?;

        let cancel = AtomicBool::new(true);
        let result = keep_trim(&temp, &dst, &cancel);
        assert!(matches!(result, Err(MediaError::Cancelled)));
        assert!(temp.exists());
        assert_eq!(std::fs::read(&dst)?, b"original");

        cancel.store(false, Ordering::Relaxed);
        let result = keep_trim_with(&temp, &dst, &cancel, || {
            cancel.store(true, Ordering::Relaxed)
        });
        assert!(cancel.load(Ordering::Relaxed));
        let old = std::fs::read(&dst)?;
        let available = temp.exists();
        if available {
            cancel.store(false, Ordering::Relaxed);
            keep_trim(&temp, &dst, &cancel)?;
        }
        let new = std::fs::read(&dst)?;
        std::fs::remove_file(dst)?;
        std::fs::remove_dir(dir)?;

        assert!(matches!(result, Err(MediaError::Cancelled)));
        assert!(available);
        assert_eq!(old, b"original");
        assert_eq!(new, b"finished");
        Ok(())
    }

    #[test]
    fn a_cancelled_cut_does_not_open_the_source_or_reserve_a_file() {
        let missing = std::env::temp_dir()
            .join(format!("facet-trim-absent-{}", std::process::id()))
            .join("absent.mp4");
        let cancel = AtomicBool::new(true);
        let result = trim_cancellable(
            &missing,
            TrimRange {
                first: 0,
                last: 300,
            },
            &missing,
            &cancel,
            |_| unreachable!(),
        );
        assert!(matches!(result, Err(MediaError::Cancelled)));
        assert!(!missing.exists());
    }

    #[test]
    fn a_busy_sound_reader_fails_the_trim() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::windows::fs::OpenOptionsExt;

        let _mf = MfRuntime::start()?;
        let path =
            std::env::temp_dir().join(format!("facet-trim-sound-{}.mp4", std::process::id()));
        let exclusive = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&path)?;
        let result = AudioIn::open(&HSTRING::from(path.as_os_str()), 0);
        drop(exclusive);
        std::fs::remove_file(path)?;
        assert!(result.is_err(), "a refused reader must fail the trim");
        Ok(())
    }

    #[test]
    fn a_trim_needs_a_decoder_that_started_and_finished() {
        let cancelled = AtomicBool::new(false);
        crate::clip_worker::REFUSE_AFTER.set(Some(0));
        let refused = with_decoder(&cancelled, || {}, || Ok(()));
        assert!(matches!(refused, Err(MediaError::Encoder(_))));

        // One frame reaches the writer. Closing the queue after that
        // normally ends the loop, even if the decoder failed.
        for write in [
            Ok(()),
            Err(MediaError::Cancelled),
            Err(MediaError::DiskFull),
        ] {
            let (send, receive) = mpsc::channel();
            let saved = write.is_ok();
            let cancel = matches!(write, Err(MediaError::Cancelled));
            let result = with_decoder(
                &cancelled,
                move || {
                    send.send(1).unwrap();
                    panic!("simulated decoder failure");
                },
                || {
                    assert_eq!(receive.into_iter().collect::<Vec<_>>(), [1]);
                    write
                },
            );
            if saved {
                assert!(matches!(result, Err(MediaError::Encoder(_))));
            } else if cancel {
                assert!(matches!(result, Err(MediaError::Cancelled)));
            } else {
                assert!(matches!(result, Err(MediaError::DiskFull)));
            }
        }
    }

    #[test]
    fn a_small_head_can_prepare_its_hardware_writer() -> Result<(), MediaError> {
        let _mf = MfRuntime::start()?;
        let fps = 60;
        let predict = |size| {
            video_type(&MFVideoFormat_H264, size, fps)
                .map(|native| HeadFormat::predict(&native, fps))
        };
        let size = Size { w: 960, h: 540 };
        assert!(!large_picture(size));
        assert!(predict(size)?.is_some_and(|format| {
            format.size == size && format.fps == fps && format.bitrate == bitrate_bps(size, fps)
        }));
        assert!(predict(Size { w: 64, h: 64 })?.is_none());
        assert!(predict(Size { w: 65536, h: 65536 })?.is_none());
        Ok(())
    }

    #[test]
    fn only_a_matching_large_head_can_keep_its_prepared_writer() {
        let size = Size { w: 2560, h: 1440 };
        assert!(large_picture(size));
        assert!(large_picture(Size { w: 2160, h: 3840 }));
        assert!(!large_picture(Size { w: 1920, h: 1080 }));
        assert!(!large_picture(Size {
            w: u32::MAX,
            h: u32::MAX
        }));
        let fps = 60;
        let bitrate = bitrate_bps(size, fps);
        let prepared = HeadFormat { size, fps, bitrate };
        let mut meta = VideoMeta {
            fps: 30,
            bitrate: 0,
            predicted_out: size,
        };
        // A clip with missing frames can have a lower average frame rate.
        // Match the rate set for the writer and the applied bitrate floor.
        assert!(prepared.matches(&meta, fps));
        assert!(!prepared.matches(&meta, meta.fps));
        meta.bitrate = bitrate + 1;
        assert!(!prepared.matches(&meta, fps));
        meta.bitrate = bitrate;
        assert!(prepared.matches(&meta, fps));
        meta.predicted_out.h -= 2;
        assert!(!prepared.matches(&meta, fps));
    }

    #[test]
    fn a_full_head_queue_cannot_hold_up_a_driver_that_needs_more_input() {
        // With no budget left a full queue disables the limit straight
        // away. A free slot or unavailable statistics (0) let us continue.
        for n in [0, 1, 7] {
            assert!(wait_for_head(|| n, Duration::ZERO));
        }
        for n in [8, 9, u64::MAX] {
            assert!(!wait_for_head(|| n, Duration::ZERO));
        }
    }

    #[test]
    fn trim_opens_a_deep_source_and_temporary() -> Result<(), Box<dyn std::error::Error>> {
        let _mf = MfRuntime::start()?;
        let native = video_type(&MFVideoFormat_H264, Size { w: 640, h: 360 }, 30)?;
        let dir =
            std::env::temp_dir().join(format!("trim-{}-{}", std::process::id(), "x".repeat(235)));
        std::fs::create_dir(&dir)?;
        // A PCM file exercises the source reader without needing an encoder or a device.
        let source = dir.join("sound-for-a-trim.wav");
        let wav = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\
                    \x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0\0\0\0\0";
        std::fs::write(&source, wav)?;
        let output = reserve_media_path(&dir.join("result.mp4"))?;
        let read = only_stream(&HSTRING::from(source.as_os_str()), AUDIO).map(drop);
        let write = Writer::open_passthrough(&output, &native, None).map(drop);
        std::fs::remove_file(output)?;
        std::fs::remove_file(source)?;
        std::fs::remove_dir(dir)?;
        assert!(read.is_ok() && write.is_ok(), "{read:?} {write:?}");
        Ok(())
    }

    #[test]
    fn copying_only_queries_the_duration_at_the_end_of_the_source() {
        let asked = std::cell::Cell::new(0);
        let own_end = || {
            asked.set(asked.get() + 1);
            15
        };
        assert_eq!(copied_until(10, Some(21), true, 50, own_end), 21);
        assert_eq!(copied_until(10, Some(21), false, 50, own_end), 21);
        assert_eq!(copied_until(10, None, true, 50, own_end), 50);
        assert_eq!(asked.get(), 0);
        assert_eq!(copied_until(10, None, false, 50, own_end), 15);
        assert_eq!(asked.get(), 1);
        // The last sample may start before the cut, finish early, run past
        // the cut, or carry no usable duration.
        for (at, end, expected) in [
            (0, 7, 7),
            (10, 23, 23),
            (10, 51, 50),
            (10, 10, 50),
            (0, -3, 50),
        ] {
            assert_eq!(copied_until(at, None, false, 50, || end), expected);
        }
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let len = (8 + body.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn synthetic_mp4(stss_entries: Option<&[u32]>, fragmented: bool) -> Vec<u8> {
        // stts: 180 frames, delta = 1000 (60 fps at timescale 60000).
        synthetic_mp4_timed(&[(180, 1000)], stss_entries, fragmented)
    }

    /// A plain MP4's index with a picture track at 60000 units a second whose `stts` holds
    /// `runs` (count, delta).
    fn synthetic_mp4_timed(
        runs: &[(u32, u32)],
        stss_entries: Option<&[u32]>,
        fragmented: bool,
    ) -> Vec<u8> {
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&60_000u32.to_be_bytes()); // timescale = 60000
        let mut hdlr = vec![0u8; 16];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut stts = vec![0u8; 8];
        stts[4..8].copy_from_slice(&(runs.len() as u32).to_be_bytes());
        for &(count, delta) in runs {
            stts.extend_from_slice(&count.to_be_bytes());
            stts.extend_from_slice(&delta.to_be_bytes());
        }

        let mut stbl_body = mp4_box(b"stts", &stts);
        if let Some(entries) = stss_entries {
            let mut stss = vec![0u8; 8 + entries.len() * 4];
            stss[4..8].copy_from_slice(&(entries.len() as u32).to_be_bytes());
            for (i, &e) in entries.iter().enumerate() {
                stss[8 + i * 4..12 + i * 4].copy_from_slice(&e.to_be_bytes());
            }
            stbl_body.extend_from_slice(&mp4_box(b"stss", &stss));
        }
        let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl_body));
        let mut mdia_body = mp4_box(b"mdhd", &mdhd);
        mdia_body.extend_from_slice(&mp4_box(b"hdlr", &hdlr));
        mdia_body.extend_from_slice(&minf);
        let trak = mp4_box(b"trak", &mp4_box(b"mdia", &mdia_body));
        let mut moov_body = trak;
        if fragmented {
            moov_body.extend_from_slice(&mp4_box(b"mvex", &[0u8; 8]));
        }
        let mut file = mp4_box(b"ftyp", b"isom\0\0\0\0");
        file.extend_from_slice(&mp4_box(b"moov", &moov_body));
        file
    }

    #[test]
    fn a_shared_seek_keeps_the_sound_lead_and_bounds_the_video_rewind() {
        let s = TICKS_PER_SECOND;
        assert!(share_position(0, s, |_| unreachable!()));
        assert!(!share_position(s, 3 * s - 1, |_| unreachable!()));
        assert!(share_position(60 * s, 78 * s, |at| {
            assert_eq!(at, 60 * s - AUDIO_LEAD);
            Some((58 * s, Some(60 * s)))
        }));
        assert!(!share_position(60 * s, 78 * s, |_| Some((0, Some(60 * s)))));
        assert!(!share_position(61 * s, 79 * s, |_| Some((
            60 * s,
            Some(90 * s)
        ))));
        assert!(!share_position(60 * s, 78 * s, |_| Some((59 * s, None))));
        assert!(!share_position(60 * s, 78 * s, |_| None));
    }

    #[test]
    fn audio_cut_keeps_the_span() {
        let s = TICKS_PER_SECOND;
        // A 1024-frame block at 1 s, cut from 1.01 s: 480 frames skipped at 48 kHz.
        assert_eq!(
            audio_cut(s, 1024, 48_000, s + s / 100, 2 * s),
            Some((480, 544))
        );
        assert_eq!(audio_cut(s, 1024, 48_000, 0, s + s / 100), Some((0, 480)));
        assert_eq!(audio_cut(s, 1024, 48_000, 2 * s, 3 * s), None);
    }

    #[test]
    fn an_extended_header_uses_the_position_already_returned_by_seek() {
        // A slice has no seek or position query. The header starts beyond 4 GiB.
        let start = 1u64 << 33;
        let mut header = b"\0\0\0\x01mdat".to_vec();
        header.extend_from_slice(&24u64.to_be_bytes());
        assert_eq!(
            read_box_header(&mut header.as_slice(), start, start + 24),
            Some((*b"mdat", start + 16, start + 24))
        );
        for limit in [start - 1, start + 7, start + 15, start + 23] {
            assert_eq!(read_box_header(&mut header.as_slice(), start, limit), None);
        }
    }

    #[test]
    fn only_a_box_after_the_index_requires_seeking_back_to_it() {
        struct Input(Cursor<Vec<u8>>, usize);
        impl Read for Input {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(buf)
            }
        }
        impl Seek for Input {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.1 += 1;
                self.0.seek(pos)
            }
        }

        let mut bytes = mp4_box(b"ftyp", b"isom");
        bytes.extend(mp4_box(b"moov", &[1, 2, 3]));
        let check = |bytes: Vec<u8>, seeks| {
            let len = bytes.len() as u64;
            let mut reader = Input(Cursor::new(bytes), 0);
            assert!(matches!(
                read_moov(&mut reader, len),
                Some(Moov::Plain(body)) if body == [1, 2, 3]
            ));
            assert_eq!(reader.1, seeks);
        };
        check(bytes.clone(), 2);
        bytes.extend(mp4_box(b"free", &[4, 5]));
        check(bytes, 4);
    }

    #[test]
    fn sample_tables_borrow_only_complete_bounded_entries() {
        let mut bytes = vec![0; 4];
        bytes.extend_from_slice(&2u32.to_be_bytes());
        bytes.extend_from_slice(&255u32.to_be_bytes());
        bytes.extend_from_slice(&256u32.to_be_bytes());
        let samples = sample_table::<4>(&bytes).unwrap_or_default();
        assert_eq!(samples, [255u32.to_be_bytes(), 256u32.to_be_bytes()]);
        assert_eq!(samples.as_flattened().as_ptr(), bytes[8..].as_ptr());
        assert_eq!(samples.binary_search(&256u32.to_be_bytes()), Ok(1));
        assert!(sample_table::<4>(&bytes[..15]).is_none());
        assert!(sample_table::<8>(&bytes).is_none());
        bytes.resize(8 + 4 * 100_001, 0);
        bytes[4..8].copy_from_slice(&100_000u32.to_be_bytes());
        assert_eq!(sample_table::<4>(&bytes).map(<[_]>::len), Some(100_000));
        bytes[4..8].copy_from_slice(&100_001u32.to_be_bytes());
        assert!(sample_table::<4>(&bytes).is_none());
    }

    #[test]
    fn a_smart_cut_reuses_the_stored_rate_even_with_frames_left_out() {
        // Only ten pictures a second on average. The track still uses
        // the recorder's 60,000-unit clock and the encoder must use 60.
        let bytes = synthetic_mp4_timed(&[(90, 6000)], Some(&[1, 61]), false);
        assert_eq!(
            trim_info(&mut Cursor::new(&bytes), bytes.len() as u64, 30),
            Some((false, Some(60)))
        );
    }

    #[test]
    fn a_later_sample_table_does_not_override_the_first_video_rate() {
        let mut mdhd = [0; 24];
        mdhd[12..16].copy_from_slice(&30_000u32.to_be_bytes());
        let mut hdlr = [0; 16];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut mdia = mp4_box(b"mdhd", &mdhd);
        mdia.extend(mp4_box(b"hdlr", &hdlr));
        let mut tracks = mp4_box(b"trak", &mp4_box(b"mdia", &mdia));

        // The second video track has a complete table and a 60 fps clock.
        let second = synthetic_mp4(Some(&[1, 61]), false);
        tracks.extend_from_slice(first(&children(&second).unwrap(), b"moov").unwrap());
        let bytes = mp4_box(b"moov", &tracks);
        assert_eq!(
            trim_info(&mut Cursor::new(&bytes), bytes.len() as u64, 30),
            Some((false, Some(30)))
        );
    }

    #[test]
    fn stss_keyframe_precheck_skips_mid_gop_and_keeps_idr() {
        let bytes = synthetic_mp4(Some(&[1, 61, 121]), false);
        let check = |frame| {
            let mut cur = Cursor::new(&bytes);
            trim_info(&mut cur, bytes.len() as u64, frame).map(|info| info.0)
        };
        assert_eq!(check(0), Some(true));
        assert_eq!(check(60), Some(true));
        assert_eq!(check(120), Some(true));
        assert_eq!(check(30), Some(false));
        assert_eq!(check(59), Some(false));
        assert_eq!(check(61), Some(false));

        // Missing `stss` or fragmented MP4 must fail open (`true`).
        let no_stss = synthetic_mp4(None, false);
        assert_eq!(
            trim_info(&mut Cursor::new(&no_stss), no_stss.len() as u64, 30),
            Some((true, Some(60)))
        );
        let frag = synthetic_mp4(Some(&[1]), true);
        assert_eq!(
            trim_info(&mut Cursor::new(&frag), frag.len() as u64, 30),
            Some((true, None))
        );
    }

    /// A key frame stored before frames left out (a still screen) is the frame shown up to
    /// the next stored one: a cut there may be copied; one past the next stored frame not.
    #[test]
    fn the_precheck_takes_a_key_frame_shown_across_frames_left_out() {
        // 30 frames, a key frame lasting 10 frames' time, 149 more: 180 frames in 3.15 s,
        // which the clip's rate (rounded, 57 fps) numbers 29 and 38 for samples 31 and 32.
        let bytes = synthetic_mp4_timed(
            &[(30, 1000), (1, 10_000), (149, 1000)],
            Some(&[1, 31, 91]),
            false,
        );
        let check = |frame| {
            let mut cur = Cursor::new(&bytes);
            trim_info(&mut cur, bytes.len() as u64, frame).map(|info| info.0)
        };
        assert_eq!(check(29), Some(true));
        assert_eq!(check(33), Some(true));
        assert_eq!(check(37), Some(true));
        assert_eq!(check(38), Some(false));
        assert_eq!(check(28), Some(false));
        // A count no clip has fails open.
        let huge = synthetic_mp4_timed(&[(u32::MAX, 1)], Some(&[1]), false);
        assert_eq!(
            trim_info(&mut Cursor::new(&huge), huge.len() as u64, 30),
            Some((true, Some(60)))
        );
    }

    #[test]
    fn the_precheck_keeps_a_key_frame_on_the_last_tick_of_a_frame() {
        // The MP4 reader gives sample 61 at 59500/60000 s as 9_916_666 ticks,
        // the last tick of frame 59. Rounding up puts it in frame 60 instead.
        let bytes = synthetic_mp4_timed(
            &[(59, 1000), (1, 500), (1, 1500), (419, 1000)],
            Some(&[1, 61, 121]),
            false,
        );
        let check = |frame| trim_info(&mut Cursor::new(&bytes), bytes.len() as u64, frame);
        assert_eq!(check(58), Some((false, Some(60))));
        assert_eq!(check(59), Some((true, Some(60))));
        assert_eq!(check(60), Some((true, Some(60))));
        assert_eq!(check(61), Some((false, Some(60))));
    }

    #[test]
    fn the_cut_in_track_units_agrees_with_both_tick_conversions() {
        for fps in [1, 24, 30, 59, 60, 120, 255] {
            for scale in [1, 1000, 29_971, 60_000, 90_000, 10_000_000, u32::MAX] {
                for frame in [0, 1, 13, 30, 59, 2700, 216_000] {
                    let (rounded, truncated) = last_units_at(frame, fps, scale);
                    for (end, bias) in [(rounded, scale / 2), (truncated, 0)] {
                        let number = |unit: u64| {
                            let time = (i128::from(unit) * i128::from(TICKS_PER_SECOND)
                                + i128::from(bias))
                                / i128::from(scale);
                            nearest_frame(time as Ticks, fps)
                        };
                        assert!(number(end) <= frame);
                        assert!(number(end + 1) > frame);
                    }
                }
            }
        }
    }

    /// Even a very long run takes one step. The result is the same as
    /// walking individual samples, including empty runs and zero deltas.
    #[test]
    fn the_sample_shown_is_found_without_visiting_each() {
        let count = 1 << 24;
        let shown = last_sample_at([(count, 3), (count, 1)], 3 * u64::from(count) + 1000);
        assert_eq!(shown, Some(u64::from(count) + 1001));

        let runs = [(3, 5), (0, 9), (1, 40), (4, 0), (1, 7), (6, 2)];
        for until in 0..90 {
            let (mut walked, mut time) = (0, 0);
            for (count, delta) in runs {
                for _ in 0..count {
                    walked += u64::from(time <= until);
                    time += u64::from(delta);
                }
            }
            let found = last_sample_at(runs, until);
            assert_eq!(found, Some(walked), "until {until}");
        }
        assert_eq!(last_sample_at([], 0), None);
        assert_eq!(last_sample_at([(0, 8), (0, 0)], 7), None);
        assert_eq!(last_sample_at(runs, u64::MAX), Some(15));
    }

    #[test]
    fn a_stored_rate_comes_from_whole_thousands_of_a_timescale() {
        assert_eq!(stored_fps_of(60_000), Some(60));
        assert_eq!(stored_fps_of(30_000), Some(30));
        assert_eq!(stored_fps_of(59_976), None);
        assert_eq!(stored_fps_of(0), None);
        assert_eq!(stored_fps_of(256_000), None);
    }
}
