//! Frame-exact trim: the frames shown from `range.first` to `range.last` and their sound
//! are decoded (from the key frame at or before the first) and encoded again, with the
//! source's size, rate and bitrate, into a new plain MP4. The original stays as it is.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use snip_geometry::Size;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, D3D11_BOX, D3D11_TEXTURE2D_DESC,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, IMF2DBuffer, IMF2DBuffer2,
    IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter,
    IMFSourceReader, IMFVideoSampleAllocatorEx, MF_E_SAMPLEALLOCATOR_EMPTY,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_MPEG2_PROFILE,
    MF_MT_SUBTYPE, MF_PD_DURATION, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SA_D3D11_BINDFLAGS,
    MF_SINK_WRITER_D3D_MANAGER, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_TRANSCODE_CONTAINERTYPE,
    MF2DBuffer_LockFlags_Read, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL,
    MFCreateVideoSampleAllocatorEx, MFMediaType_Audio, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFTranscodeContainerType_MPEG4, MFVideoFormat_H264,
    MFVideoFormat_NV12, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING, Interface};

mod smart;

use crate::encoder::{MfRuntime, attributes, loaded_hardware_encoder, mf, video_type};
use crate::remux::temporary_path;
use crate::timeline::{
    TICKS_PER_SECOND, TOO_SHORT, Ticks, TrimRange, bitrate_bps, fps_from_ratio, frame_count,
    nearest_frame, time_of, valid_trim,
};
use crate::{GraphicsDevice, MediaError};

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
    trim_by(src, range, dst, progress, true, true).map(|_| ())
}

/// The way a trim went.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimRoute {
    /// The range starts on a key frame: the video was copied as stored.
    Copy,
    /// Encoded again up to the next key frame, the rest copied as stored.
    Smart,
    /// Decoded and encoded again on the graphics card, frames never in memory.
    Gpu,
    /// Decoded into memory and encoded again (the fallback).
    Memory,
}

/// [`trim`], telling which way it went. Without `gpu` it takes the fallback a PC without a
/// hardware decoder and encoder takes; without `smart` a cut off a key frame is encoded again
/// in whole (tests compare the ways).
#[doc(hidden)]
pub fn trim_by(
    src: &Path,
    range: TrimRange,
    dst: &Path,
    progress: impl Fn(f32) -> bool,
    gpu: bool,
    smart: bool,
) -> Result<TrimRoute, MediaError> {
    // Keep one Media Foundation session alive across the stream-copy probe and transcode so
    // a non-IDR fallback never pays an `MFShutdown` + `MFStartup` cycle.
    let _mf = MfRuntime::start()?;
    let temp = temporary_path(dst);
    let mut done = None;
    if mp4_might_have_keyframe_at(src, range.first) {
        match try_stream_copy(src, range, &temp, &progress) {
            Ok(true) => done = Some(Ok(TrimRoute::Copy)),
            Err(MediaError::Cancelled) => done = Some(Err(MediaError::Cancelled)),
            Ok(false) | Err(_) => {
                let _ = std::fs::remove_file(&temp);
            }
        }
    }
    if done.is_none() && smart {
        match smart::try_smart(src, range, &temp, &progress, gpu) {
            Ok(true) => done = Some(Ok(TrimRoute::Smart)),
            Err(MediaError::Cancelled) => done = Some(Err(MediaError::Cancelled)),
            Ok(false) => {
                let _ = std::fs::remove_file(&temp);
            }
            Err(e) => {
                tracing::warn!("trim: copying past the next key frame failed ({e})");
                let _ = std::fs::remove_file(&temp);
            }
        }
    }
    let mut result = match done {
        Some(r) => r,
        None => transcode_with_fallback(src, range, &temp, &progress, gpu, true),
    };
    result = result.and_then(|route| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&temp)
            .and_then(|f| f.sync_all())
            .and_then(|()| std::fs::rename(&temp, dst))
            .map(|()| route)
            .map_err(|e| MediaError::Disk(format!("cannot write {}: {e}", dst.display())))
    });
    if let Err(e) = &result {
        let _ = std::fs::remove_file(&temp);
        if !matches!(e, MediaError::Cancelled) {
            tracing::warn!("trim of {} failed: {e}", src.display());
        }
    }
    result
}

/// Encodes the range again: on the graphics card when it can decode and encode there (one
/// device for both, so frames never pass through memory), else with today's way through
/// memory, hardware encoder first, then Windows' software one. Without `sound` it writes the
/// picture alone and takes a range of any length (the smart trim's head).
fn transcode_with_fallback(
    src: &Path,
    range: TrimRange,
    temp: &Path,
    progress: &dyn Fn(f32) -> bool,
    gpu: bool,
    sound: bool,
) -> Result<TrimRoute, MediaError> {
    let mut hardware_failed = false;
    if gpu {
        match GraphicsDevice::new() {
            Ok(device) => {
                let device = Gpu::of(&device);
                let way = Way::Gpu(&device);
                match encode(src, range, temp, progress, way, sound, &mut hardware_failed) {
                    Ok(()) => return Ok(TrimRoute::Gpu),
                    Err(e @ (MediaError::Cancelled | MediaError::TooShort)) => return Err(e),
                    Err(e) => {
                        tracing::info!("trim: not on the graphics card ({e}); through memory");
                        let _ = std::fs::remove_file(temp);
                    }
                }
            }
            Err(e) => tracing::info!("trim: no graphics device ({e}); through memory"),
        }
    }
    let way = Way::Memory { hardware: true };
    let mut r = encode(src, range, temp, progress, way, sound, &mut hardware_failed);
    if hardware_failed && let Err(MediaError::Encoder(e)) = &r {
        // The hardware encoder failed mid-way: once more with Windows' software one.
        tracing::warn!("trim: the hardware encoder failed ({e}); again in software");
        let _ = std::fs::remove_file(temp);
        let way = Way::Memory { hardware: false };
        r = encode(src, range, temp, progress, way, sound, &mut hardware_failed);
    }
    r.map(|()| TrimRoute::Memory)
}

/// Fast pure-Rust ISO BMFF (`stss` + `stts` + `mdhd`) check that skips `try_stream_copy`'s
/// `IMFSourceReader` open/seek (~110 ms) when `frame` is provably not a sync sample.
/// Fails open (`true`) for `frame == 0`, fragmented MP4s, B-frame (`ctts`) clips, missing
/// `stss`, or any unexpected/truncated box layout.
fn mp4_might_have_keyframe_at(path: &Path, frame: u64) -> bool {
    if frame == 0 {
        return true;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return true;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return true;
    };
    mp4_reader_might_have_keyframe_at(&mut file, len, frame).unwrap_or(true)
}

fn read_box_header<R: Read + Seek>(r: &mut R, limit: u64) -> Option<(u64, [u8; 4], u64, u64)> {
    let start = r.stream_position().ok()?;
    if start + 8 > limit {
        return None;
    }
    let mut hdr = [0u8; 8];
    r.read_exact(&mut hdr).ok()?;
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (total, hdr_len) = match size32 {
        0 => (limit.saturating_sub(start), 8u64),
        1 => {
            if start + 16 > limit {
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
    Some((start, kind, start + hdr_len, start + total))
}

fn mp4_reader_might_have_keyframe_at<R: Read + Seek>(
    r: &mut R,
    len: u64,
    frame: u64,
) -> Option<bool> {
    const MAX_BOXES: usize = 256;
    r.seek(SeekFrom::Start(0)).ok()?;
    let mut moov: Option<(u64, u64)> = None;
    let mut pos = 0u64;
    for _ in 0..MAX_BOXES {
        if pos >= len {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let (_, kind, body, end) = read_box_header(r, len)?;
        if kind == *b"moof" {
            // Fragmented MP4: sync samples live inside fragments, not `moov/stss`.
            return Some(true);
        }
        if kind == *b"moov" {
            moov = Some((body, end));
        }
        pos = end;
    }
    let (moov_body, moov_end) = moov?;
    if find_child_box(r, moov_body, moov_end, *b"mvex").is_some() {
        return Some(true);
    }
    let mut pos = moov_body;
    for _ in 0..MAX_BOXES {
        if pos >= moov_end {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let (_, kind, body, end) = read_box_header(r, moov_end)?;
        if kind == *b"trak"
            && let Some(hit) = check_video_trak(r, body, end, frame)
        {
            return Some(hit);
        }
        pos = end;
    }
    None
}

fn check_video_trak<R: Read + Seek>(
    r: &mut R,
    trak_body: u64,
    trak_end: u64,
    frame: u64,
) -> Option<bool> {
    let (mdia_body, mdia_end) = find_child_box(r, trak_body, trak_end, *b"mdia")?;
    let (hdlr_body, hdlr_end) = find_child_box(r, mdia_body, mdia_end, *b"hdlr")?;
    if hdlr_end.saturating_sub(hdlr_body) < 12 {
        return None;
    }
    r.seek(SeekFrom::Start(hdlr_body + 8)).ok()?;
    let mut handler = [0u8; 4];
    r.read_exact(&mut handler).ok()?;
    if handler != *b"vide" {
        return None;
    }

    // Parse mdhd timescale.
    let (mdhd_body, mdhd_end) = find_child_box(r, mdia_body, mdia_end, *b"mdhd")?;
    let timescale = parse_mdhd_timescale(r, mdhd_body, mdhd_end)?;
    if timescale == 0 {
        return Some(true);
    }

    let (minf_body, minf_end) = find_child_box(r, mdia_body, mdia_end, *b"minf")?;
    let (stbl_body, stbl_end) = find_child_box(r, minf_body, minf_end, *b"stbl")?;
    if find_child_box(r, stbl_body, stbl_end, *b"ctts").is_some() {
        // Composition time offsets (B-frames): fail open to `try_stream_copy`.
        return Some(true);
    }
    let Some((stss_body, stss_end)) = find_child_box(r, stbl_body, stbl_end, *b"stss") else {
        // No `stss` box means every sample is a sync sample in ISO BMFF.
        return Some(true);
    };
    let (stts_body, stts_end) = find_child_box(r, stbl_body, stbl_end, *b"stts")?;
    let stts = parse_stts(r, stts_body, stts_end)?;
    let stss = parse_stss(r, stss_body, stss_end)?;
    if stts.is_empty() || stss.is_empty() {
        return Some(true);
    }

    // Compute fps from the first non-zero `stts` entry (constant-rate Facet recordings have
    // one entry, or all entries with the same nominal frame delta). If variable-rate, check
    // actual sync sample presentation times against both the nominal fps and sample index.
    let mut total_samples = 0u64;
    let mut total_dur = 0u64;
    for &(count, delta) in &stts {
        total_samples = total_samples.checked_add(u64::from(count))?;
        total_dur = total_dur.checked_add(u64::from(count).checked_mul(u64::from(delta))?)?;
    }
    if total_samples == 0 || total_dur == 0 {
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
    // Check both sample-index match (exact for CFR) and timestamp match via `stts`.
    let wanted_1based = frame.saturating_add(1);
    if stss
        .binary_search(&u32::try_from(wanted_1based).unwrap_or(u32::MAX))
        .is_ok()
    {
        return Some(true);
    }
    // Walk `stts` to map each `stss` 1-based sample number to its presentation time in 100 ns
    // ticks; if any sync sample lands on `nearest_frame(time, fps) == frame`, return true.
    let mut stss_idx = 0usize;
    let mut sample_1based = 1u64;
    let mut pts_units = 0u64;
    for &(count, delta) in &stts {
        let run_end = sample_1based.saturating_add(u64::from(count));
        while stss_idx < stss.len() {
            let sync = u64::from(stss[stss_idx]);
            if sync < sample_1based {
                stss_idx += 1;
                continue;
            }
            if sync >= run_end {
                break;
            }
            let offset = sync - sample_1based;
            let sync_units = pts_units.checked_add(offset.checked_mul(u64::from(delta))?)?;
            let ticks = (i128::from(sync_units) * i128::from(TICKS_PER_SECOND)
                + i128::from(timescale) / 2)
                / i128::from(timescale);
            if let Ok(t) = Ticks::try_from(ticks)
                && nearest_frame(t, fps) == frame
            {
                return Some(true);
            }
            stss_idx += 1;
        }
        if stss_idx >= stss.len() {
            break;
        }
        pts_units = pts_units.checked_add(u64::from(count).checked_mul(u64::from(delta))?)?;
        sample_1based = run_end;
    }
    Some(false)
}

fn find_child_box<R: Read + Seek>(
    r: &mut R,
    start: u64,
    end: u64,
    wanted: [u8; 4],
) -> Option<(u64, u64)> {
    const MAX_BOXES: usize = 256;
    let mut pos = start;
    for _ in 0..MAX_BOXES {
        if pos >= end {
            break;
        }
        r.seek(SeekFrom::Start(pos)).ok()?;
        let (_, kind, body, next) = read_box_header(r, end)?;
        if kind == wanted {
            return Some((body, next));
        }
        pos = next;
    }
    None
}

fn parse_mdhd_timescale<R: Read + Seek>(r: &mut R, body: u64, end: u64) -> Option<u32> {
    if end.saturating_sub(body) < 24 {
        return None;
    }
    r.seek(SeekFrom::Start(body)).ok()?;
    let mut ver = [0u8; 4];
    r.read_exact(&mut ver).ok()?;
    let offset = match ver[0] {
        0 => 8u64,
        1 => 16u64,
        _ => return None,
    };
    if body + 4 + offset + 4 > end {
        return None;
    }
    r.seek(SeekFrom::Start(body + 4 + offset)).ok()?;
    let mut ts = [0u8; 4];
    r.read_exact(&mut ts).ok()?;
    Some(u32::from_be_bytes(ts))
}

fn parse_stss<R: Read + Seek>(r: &mut R, body: u64, end: u64) -> Option<Vec<u32>> {
    const MAX_ENTRIES: usize = 100_000;
    if end.saturating_sub(body) < 8 {
        return None;
    }
    r.seek(SeekFrom::Start(body + 4)).ok()?;
    let mut cnt = [0u8; 4];
    r.read_exact(&mut cnt).ok()?;
    let count = u32::from_be_bytes(cnt) as usize;
    if count > MAX_ENTRIES || body + 8 + (count as u64) * 4 > end {
        return None;
    }
    let mut raw = vec![0u8; count * 4];
    r.read_exact(&mut raw).ok()?;
    let mut out = Vec::with_capacity(count);
    for &c in raw.as_chunks::<4>().0 {
        out.push(u32::from_be_bytes(c));
    }
    Some(out)
}

fn parse_stts<R: Read + Seek>(r: &mut R, body: u64, end: u64) -> Option<Vec<(u32, u32)>> {
    const MAX_ENTRIES: usize = 100_000;
    if end.saturating_sub(body) < 8 {
        return None;
    }
    r.seek(SeekFrom::Start(body + 4)).ok()?;
    let mut cnt = [0u8; 4];
    r.read_exact(&mut cnt).ok()?;
    let count = u32::from_be_bytes(cnt) as usize;
    if count > MAX_ENTRIES || body + 8 + (count as u64) * 8 > end {
        return None;
    }
    let mut raw = vec![0u8; count * 8];
    r.read_exact(&mut raw).ok()?;
    let mut out = Vec::with_capacity(count);
    for &c in raw.as_chunks::<8>().0 {
        let n = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        let d = u32::from_be_bytes([c[4], c[5], c[6], c[7]]);
        out.push((n, d));
    }
    Some(out)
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
    let span = t1 - t0;

    seek(&reader, t0)?;

    let Some((first_time, first_sample)) = read_stored(&reader)? else {
        return Ok(false);
    };
    if nearest_frame(first_time, fps) != range.first || !is_idr_sample(&first_sample) {
        return Ok(false);
    }

    let mut audio = AudioIn::open(&url, t0)?;
    let mut writer = Writer::open_passthrough(out, &native, audio.as_ref())?;
    let mut prev_time = first_time;
    // SAFETY: plain getter on a live sample.
    let first_dur = unsafe { first_sample.GetSampleDuration() }.unwrap_or(0);
    let mut cur = Some((0i64, first_sample, first_time + first_dur - t0));
    let mut next_sample = read_stored(&reader)?;

    while let Some((at, sample, end)) = cur.take() {
        let (following, continues) = match next_sample.take() {
            Some((t, s)) => {
                if t < prev_time {
                    // Reordered (B-frame) stream: fall back to frame-exact transcode.
                    return Ok(false);
                }
                prev_time = t;
                if nearest_frame(t, fps) <= range.last {
                    (Some((t, s)), true)
                } else {
                    (None, true)
                }
            }
            None => (None, false),
        };
        let until = match &following {
            Some((t, _)) => *t - t0,
            None if continues || end <= at => span,
            None => end.min(span),
        };
        writer.video(&sample, at, (until - at).max(1))?;
        if let Some(a) = &mut audio {
            a.copy_until(&mut writer, until.min(span), t0, t1)?;
        }
        if !progress((until as f64 / span as f64).clamp(0.0, 1.0) as f32) {
            return Err(MediaError::Cancelled);
        }
        if let Some((t, s)) = following {
            // SAFETY: plain getter on a live sample.
            let d = unsafe { s.GetSampleDuration() }.unwrap_or(0);
            cur = Some((t - t0, s, t + d - t0));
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

/// Free-threaded `IMFSample` (system memory, or a GPU sample from `GpuCopy`'s allocator)
/// handed from the decode/repack thread to the encoder thread.
struct SendSample(IMFSample);

// SAFETY: `IMFSample` built from `MFCreateSample` + `MFCreateMemoryBuffer`, or allocated by an
// `IMFVideoSampleAllocatorEx`, is a free-threaded Media Foundation COM object with no apartment
// affinity, used on MTA threads (`MfRuntime`).
unsafe impl Send for SendSample {}

/// How `encode` decodes and feeds the encoder.
#[derive(Clone, Copy)]
enum Way<'a> {
    /// One device for the reader and the writer: the hardware decoder's NV12 textures are
    /// copied on the graphics card into the hardware encoder's own samples.
    Gpu(&'a Gpu),
    /// Decoded into memory and repacked; `hardware` tries a hardware encoder first.
    Memory { hardware: bool },
}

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

/// Decodes and encodes again into `out`. Every Media Foundation object is released before it
/// returns, so the file at `out` is closed. `hardware_failed` tells whether a failure came
/// from a hardware encoder taking or finishing the frames (worth a try in software).
fn encode(
    src: &Path,
    range: TrimRange,
    out_path: &Path,
    progress: &dyn Fn(f32) -> bool,
    way: Way<'_>,
    sound: bool,
    hardware_failed: &mut bool,
) -> Result<(), MediaError> {
    *hardware_failed = false;
    let (gpu, hardware) = match way {
        Way::Gpu(g) => (Some(g), true),
        Way::Memory { hardware } => (None, hardware),
    };
    let url = HSTRING::from(src.as_os_str());
    let cancelled = AtomicBool::new(false);
    let (meta_tx, meta_rx) = mpsc::sync_channel::<Result<VideoMeta, MediaError>>(1);
    let (frame_tx, frame_rx) = mpsc::sync_channel::<Result<ReadyFrame, MediaError>>(DECODE_QUEUE);

    std::thread::scope(|scope| {
        let url_ref = &url;
        let cancel_ref = &cancelled;
        let producer = scope.spawn(move || {
            let _mf = match MfRuntime::start() {
                Ok(m) => m,
                Err(e) => {
                    let _ = meta_tx.send(Err(e));
                    return;
                }
            };
            let opened = match gpu {
                Some(g) => VideoIn::open_with(url_ref, true, Some(&g.manager)),
                None => VideoIn::open(url_ref),
            };
            let mut video = match opened {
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
            let t1 = time_of(range.last.saturating_add(1), fps);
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
            // On the graphics card, made once the first frame gives the written size.
            let mut copier: Option<GpuCopy> = None;
            let mut prepare = |video: &mut VideoIn, f: &Frame| match gpu {
                Some(g) => {
                    let c = match &mut copier {
                        Some(c) => c,
                        None => copier.insert(GpuCopy::new(g, video.out, video.fps)?),
                    };
                    c.copy(f, video.out, cancel_ref)
                }
                None => video.repack(f),
            };
            let mut cur = match prepare(&mut video, &first) {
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
                    Some(f) if nearest_frame(f.time, fps) <= range.last => (Some(f), true),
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
                    let repacked = match prepare(&mut video, &f) {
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
        });

        let main_result = (|| -> Result<(), MediaError> {
            let meta = meta_rx
                .recv()
                .map_err(|_| MediaError::Encoder("trim: decoder thread stopped".into()))??;
            let fps = meta.fps;
            let t0 = time_of(range.first, fps);
            let t1 = time_of(range.last.saturating_add(1), fps);
            let span = t1 - t0;
            let mut audio = if sound {
                AudioIn::open(&url, t0)?
            } else {
                None
            };

            // Open the writer using the native display aperture in parallel with the decoder
            // seeking and producing the first frames. If frame 0 reports a different actual
            // size, recreate the writer before writing any sample.
            let mut writer_size = meta.predicted_out;
            let mut out = if writer_size.w > 0 && writer_size.h > 0 {
                let bitrate = meta.bitrate.max(bitrate_bps(writer_size, fps));
                Some(Writer::create(
                    out_path,
                    writer_size,
                    fps,
                    bitrate,
                    audio.as_ref(),
                    hardware,
                    gpu,
                )?)
            } else {
                None
            };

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
                    let _ = std::fs::remove_file(out_path);
                    writer_size = frame.out_size;
                    let bitrate = meta.bitrate.max(bitrate_bps(writer_size, fps));
                    out = Some(Writer::create(
                        out_path,
                        writer_size,
                        fps,
                        bitrate,
                        audio.as_ref(),
                        hardware,
                        gpu,
                    )?);
                }
                let Some(writer) = out.as_mut() else {
                    loop_result = Err(MediaError::Unsupported("the clip's picture is empty"));
                    break;
                };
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
        })();

        cancelled.store(true, Ordering::Release);
        let _ = producer.join();
        main_result
    })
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
        match Self::open_with(url, true, None) {
            Ok(v) => Ok(v),
            Err(e) => {
                tracing::warn!("trim: hardware video decode unavailable ({e}); using software");
                Self::open_with(url, false, None)
            }
        }
    }

    /// With `manager`, the decoder works on that device (DXVA) and gives NV12 textures.
    fn open_with(
        url: &HSTRING,
        hardware: bool,
        manager: Option<&IMFDXGIDeviceManager>,
    ) -> Result<VideoIn, MediaError> {
        let reader = only_stream_with_hw(url, VIDEO, hardware, manager)?;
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

/// The trim's own graphics device, shared by the decoder (source reader), the copies and the
/// encoder (sink writer).
struct Gpu {
    device: ID3D11Device,
    manager: IMFDXGIDeviceManager,
}

// SAFETY: as `PrewarmedRecorder`: a multithread-protected `ID3D11Device` (`GraphicsDevice`
// sets the protection) and a free-threaded `IMFDXGIDeviceManager`, used from MTA threads.
unsafe impl Send for Gpu {}
// SAFETY: see `Send`; every call made through it is serialised by the device's protection.
unsafe impl Sync for Gpu {}

impl Gpu {
    fn of(g: &GraphicsDevice) -> Gpu {
        Gpu {
            device: g.device().clone(),
            manager: g.manager().clone(),
        }
    }
}

/// Encoder samples the decoder's frames are copied into on the graphics card. Enough for the
/// frames queued between the threads plus the encoder's own in flight.
const GPU_POOL: u32 = 16;
/// Longest wait for the encoder to give back a sample before the trim goes through memory.
const GPU_POOL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Copies the decoder's NV12 textures (padded to whole macroblocks, often in a texture array)
/// into tight NV12 samples of the written size that the hardware encoder takes as they are.
struct GpuCopy {
    ctx: ID3D11DeviceContext,
    alloc: IMFVideoSampleAllocatorEx,
    /// The samples' buffer length, the same for all of them.
    len: Option<u32>,
}

impl GpuCopy {
    fn new(g: &Gpu, out: Size, fps: u8) -> Result<GpuCopy, MediaError> {
        let mut p = std::ptr::null_mut();
        // SAFETY: the IID and out pointer match; `from_raw` takes the reference it returned.
        let alloc = unsafe {
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut p)
                .map_err(mf("MFCreateVideoSampleAllocatorEx"))?;
            IMFVideoSampleAllocatorEx::from_raw(p)
        };
        let a = attributes(1)?;
        // SAFETY: plain calls on live objects; the type and attributes outlive them.
        unsafe {
            alloc
                .SetDirectXManager(&g.manager)
                .map_err(mf("SetDirectXManager"))?;
            a.SetUINT32(
                &MF_SA_D3D11_BINDFLAGS,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
            )
            .map_err(mf("MF_SA_D3D11_BINDFLAGS"))?;
            alloc
                .InitializeSampleAllocatorEx(
                    DECODE_QUEUE as u32,
                    GPU_POOL,
                    &a,
                    &video_type(&MFVideoFormat_NV12, out, fps)?,
                )
                .map_err(mf("InitializeSampleAllocatorEx"))?;
        }
        // SAFETY: plain getter on a live device.
        let ctx = unsafe { g.device.GetImmediateContext() }.map_err(mf("GetImmediateContext"))?;
        Ok(GpuCopy {
            ctx,
            alloc,
            len: None,
        })
    }

    /// `f`'s top-left `out` as a new encoder sample. Waits while the encoder holds every
    /// sample; fails if the decoder gave the picture in memory.
    fn copy(&mut self, f: &Frame, out: Size, cancel: &AtomicBool) -> Result<IMFSample, MediaError> {
        let (src, slice) = gpu_surface(&f.sample).ok_or(MediaError::Unsupported(
            "the decoder gave a picture in memory",
        ))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the out pointer is valid.
        unsafe { src.GetDesc(&mut desc) };
        if desc.Width < out.w || desc.Height < out.h {
            return Err(MediaError::Encoder(
                "trim: the clip's picture size changed".into(),
            ));
        }
        let since = std::time::Instant::now();
        let sample = loop {
            // SAFETY: plain call on a live allocator.
            match unsafe { self.alloc.AllocateSample() } {
                Ok(s) => break s,
                Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => {
                    if cancel.load(Ordering::Acquire) {
                        return Err(MediaError::Cancelled);
                    }
                    if since.elapsed() > GPU_POOL_WAIT {
                        return Err(MediaError::Encoder(
                            "trim: the encoder keeps every sample".into(),
                        ));
                    }
                    // Rare: the pool covers the queue and the encoder's usual depth.
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(e) => return Err(mf("AllocateSample")(e)),
            }
        };
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: out.w,
            bottom: out.h,
            back: 1,
        };
        // SAFETY: plain COM calls on the sample's own buffer and live textures of one device;
        // `region` lies inside the source (checked above) and equals the target's size (the
        // allocator's type); both NV12, `out` even.
        unsafe {
            let b = sample.GetBufferByIndex(0).map_err(mf("sample buffer"))?;
            let n = match self.len {
                Some(n) => n,
                None => *self.len.insert(
                    b.cast::<IMF2DBuffer>()
                        .and_then(|b2| b2.GetContiguousLength())
                        .map_err(mf("GetContiguousLength"))?,
                ),
            };
            // Encoders refuse a GPU buffer whose current length is 0.
            b.SetCurrentLength(n).map_err(mf("SetCurrentLength"))?;
            let dxgi: IMFDXGIBuffer = b.cast().map_err(mf("sample buffer"))?;
            let mut p = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut p)
                .map_err(mf("IMFDXGIBuffer::GetResource"))?;
            let dst = ID3D11Texture2D::from_raw(p);
            let dst_slice = dxgi
                .GetSubresourceIndex()
                .map_err(mf("GetSubresourceIndex"))?;
            self.ctx
                .CopySubresourceRegion(&dst, dst_slice, 0, 0, 0, &src, slice, Some(&region));
        }
        Ok(sample)
    }
}

/// The texture and array slice behind a decoded sample; `None` for a picture in memory.
fn gpu_surface(s: &IMFSample) -> Option<(ID3D11Texture2D, u32)> {
    // SAFETY: the IID and out pointer match; `from_raw` takes the reference it returned.
    unsafe {
        let b: IMFDXGIBuffer = s.GetBufferByIndex(0).ok()?.cast().ok()?;
        let mut p = std::ptr::null_mut();
        b.GetResource(&ID3D11Texture2D::IID, &mut p).ok()?;
        let t = ID3D11Texture2D::from_raw(p);
        Some((t, b.GetSubresourceIndex().ok()?))
    }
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
        let Ok(reader) = only_stream(url, AUDIO) else {
            return Ok(None);
        };
        // SAFETY: plain Media Foundation calls on objects this function owns.
        unsafe {
            let Ok(native) = reader.GetNativeMediaType(AUDIO, 0) else {
                return Ok(None);
            };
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
                return Ok(None);
            }
            seek(&reader, (t0 - AUDIO_LEAD).max(0))?;
            Ok(Some(AudioIn {
                reader,
                pcm,
                rate,
                block: channels as usize * 2,
                aac_bytes,
                held: None,
                done: false,
            }))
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
    only_stream_with_hw(url, stream, false, None)
}

/// A source reader giving only `stream`, enabling hardware transforms when `hardware` is true,
/// on `manager`'s device when given.
fn only_stream_with_hw(
    url: &HSTRING,
    stream: u32,
    hardware: bool,
    manager: Option<&IMFDXGIDeviceManager>,
) -> Result<IMFSourceReader, MediaError> {
    let attrs = if hardware {
        let a = attributes(2)?;
        // SAFETY: plain attribute calls on objects this function owns; the caller keeps the
        // device manager alive for the reader's life.
        unsafe {
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .map_err(mf("source reader attributes"))?;
            if let Some(m) = manager {
                a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, m)
                    .map_err(mf("MF_SOURCE_READER_D3D_MANAGER"))?;
            }
        }
        Some(a)
    } else {
        None
    };
    // SAFETY: plain Media Foundation calls on objects this function owns.
    unsafe {
        let r = MFCreateSourceReaderFromURL(url, attrs.as_ref())
            .map_err(mf("MFCreateSourceReaderFromURL"))?;
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(mf("SetStreamSelection"))?;
        r.SetStreamSelection(stream, true)
            .map_err(mf("SetStreamSelection"))?;
        Ok(r)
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
            let w = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &a)
                .map_err(mf("MFCreateSinkWriterFromURL"))?;
            let video = w.AddStream(native_video).map_err(mf("AddStream video"))?;
            let audio = match audio {
                Some(a) => {
                    let aac = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
                    let set = |r: windows::core::Result<()>| r.map_err(mf("AAC type"));
                    set(aac.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio))?;
                    set(aac.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC))?;
                    set(aac.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, a.rate))?;
                    set(aac.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, (a.block / 2) as u32))?;
                    set(aac.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))?;
                    set(aac.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, a.aac_bytes))?;
                    let s = w.AddStream(&aac).map_err(mf("AddStream audio"))?;
                    w.SetInputMediaType(s, &a.pcm, None)
                        .map_err(mf("SetInputMediaType audio"))?;
                    Some(s)
                }
                None => None,
            };
            w.BeginWriting().map_err(mf("BeginWriting"))?;
            Ok(Writer {
                writer: w,
                video,
                audio,
                hardware: false,
                failed: false,
            })
        }
    }

    /// With `hardware`, tries a hardware encoder first (it takes the frames from memory), then
    /// Windows' software one; without, only the software one.
    fn create(
        path: &Path,
        size: Size,
        fps: u8,
        bitrate: u32,
        audio: Option<&AudioIn>,
        hardware: bool,
        gpu: Option<&Gpu>,
    ) -> Result<Writer, MediaError> {
        if gpu.is_some() {
            // GPU samples need the hardware encoder; without one the whole trim goes through
            // memory instead.
            let w = Writer::open(path, size, fps, bitrate, audio, true, gpu)?;
            if !w.hardware {
                return Err(MediaError::Unsupported("no hardware encoder on the device"));
            }
            return Ok(w);
        }
        match Writer::open(path, size, fps, bitrate, audio, hardware, None) {
            Ok(w) => Ok(w),
            Err(e) if hardware => {
                tracing::warn!("trim: hardware encoding unavailable ({e}); using software");
                let _ = std::fs::remove_file(path);
                Writer::open(path, size, fps, bitrate, audio, false, None)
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
        gpu: Option<&Gpu>,
    ) -> Result<Writer, MediaError> {
        let a = attributes(3)?;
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
            if let Some(g) = gpu {
                set(a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &g.manager))?;
            }
            let w = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &a)
                .map_err(mf("MFCreateSinkWriterFromURL"))?;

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

            let audio = match audio {
                Some(a) => {
                    let aac = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
                    let set = |r: windows::core::Result<()>| r.map_err(mf("AAC type"));
                    set(aac.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio))?;
                    set(aac.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC))?;
                    set(aac.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, a.rate))?;
                    set(aac.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, (a.block / 2) as u32))?;
                    set(aac.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))?;
                    set(aac.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, a.aac_bytes))?;
                    let s = w.AddStream(&aac).map_err(mf("AddStream audio"))?;
                    w.SetInputMediaType(s, &a.pcm, None)
                        .map_err(mf("SetInputMediaType audio"))?;
                    Some(s)
                }
                None => None,
            };
            w.BeginWriting().map_err(mf("BeginWriting"))?;
            let hardware = loaded_hardware_encoder(&w, video);
            tracing::info!(
                "trim: {}x{} at {fps} fps, {bitrate} bit/s, {} encoder{}",
                size.w,
                size.h,
                if hardware { "hardware" } else { "software" },
                if gpu.is_some() {
                    ", frames on the graphics card"
                } else {
                    ""
                }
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
            r.map_err(mf("WriteSample"))
        }
    }

    fn finalize(&mut self) -> Result<(), MediaError> {
        // SAFETY: plain call on a live writer.
        let r = unsafe { self.writer.Finalize() };
        self.failed |= r.is_err();
        r.map_err(mf("Finalize"))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let len = (8 + body.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn synthetic_mp4(stss_entries: Option<&[u32]>, fragmented: bool) -> Vec<u8> {
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&60_000u32.to_be_bytes()); // timescale = 60000
        let mut hdlr = vec![0u8; 16];
        hdlr[8..12].copy_from_slice(b"vide");
        // stts: 180 frames, delta = 1000 (60 fps at timescale 60000).
        let mut stts = vec![0u8; 16];
        stts[4..8].copy_from_slice(&1u32.to_be_bytes());
        stts[8..12].copy_from_slice(&180u32.to_be_bytes());
        stts[12..16].copy_from_slice(&1000u32.to_be_bytes());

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
    fn stss_keyframe_precheck_skips_mid_gop_and_keeps_idr() {
        let bytes = synthetic_mp4(Some(&[1, 61, 121]), false);
        let check = |frame| {
            let mut cur = Cursor::new(&bytes);
            mp4_reader_might_have_keyframe_at(&mut cur, bytes.len() as u64, frame)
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
            mp4_reader_might_have_keyframe_at(&mut Cursor::new(&no_stss), no_stss.len() as u64, 30),
            Some(true)
        );
        let frag = synthetic_mp4(Some(&[1]), true);
        assert_eq!(
            mp4_reader_might_have_keyframe_at(&mut Cursor::new(&frag), frag.len() as u64, 30),
            Some(true)
        );
    }
}
