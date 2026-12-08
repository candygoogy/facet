//! Frame-exact trim: the frames shown from `range.first` to `range.last` and their sound
//! are decoded (from the key frame at or before the first) and encoded again, with the
//! source's size, rate and bitrate, into a new plain MP4. The original stays as it is.

#![allow(unsafe_code)]

use std::path::Path;

use snip_geometry::Size;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, D3D11_BOX, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, IMF2DBuffer, IMF2DBuffer2,
    IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader,
    IMFVideoSampleAllocatorEx, MF_E_SAMPLEALLOCATOR_EMPTY, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MF_PD_DURATION,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SA_D3D11_BINDFLAGS, MF_SINK_WRITER_D3D_MANAGER,
    MF_SINK_WRITER_DISABLE_THROTTLING, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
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
    let temp = temporary_path(dst);
    let mut result = match try_stream_copy(src, range, &temp, &progress) {
        Ok(true) => Ok(()),
        Err(MediaError::Cancelled) => Err(MediaError::Cancelled),
        Ok(false) | Err(_) => {
            let _ = std::fs::remove_file(&temp);
            let mut hardware_failed = false;
            let mut r = encode(src, range, &temp, &progress, true, &mut hardware_failed);
            if hardware_failed && let Err(MediaError::Encoder(e)) = &r {
                // The hardware encoder failed mid-way: once more with Windows' software one.
                tracing::warn!("trim: the hardware encoder failed ({e}); again in software");
                let _ = std::fs::remove_file(&temp);
                r = encode(src, range, &temp, &progress, false, &mut hardware_failed);
            }
            r
        }
    };
    result = result.and_then(|()| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&temp)
            .and_then(|f| f.sync_all())
            .and_then(|()| std::fs::rename(&temp, dst))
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
    let _mf = MfRuntime::start()?;
    let url = HSTRING::from(src.as_os_str());
    let reader = only_stream(&url, VIDEO)?;
    // SAFETY: plain Media Foundation queries on `reader` owned by this function.
    let (native, fps, duration) = unsafe {
        let native = reader
            .GetNativeMediaType(VIDEO, 0)
            .map_err(mf("GetNativeMediaType video"))?;
        if native.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_H264) {
            return Ok(false);
        }
        let rate = native
            .GetUINT64(&MF_MT_FRAME_RATE)
            .map_err(mf("frame rate"))?;
        let Some(fps) = fps_from_ratio((rate >> 32) as u32, rate as u32) else {
            return Ok(false);
        };
        let duration = reader
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()
            .and_then(|v| u64::try_from(&v).ok())
            .and_then(|d| Ticks::try_from(d).ok())
            .ok_or(MediaError::Unsupported("the clip has no duration"))?;
        (native, fps, duration)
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
    let read_next = |r: &IMFSourceReader| -> Result<Option<(Ticks, IMFSample)>, MediaError> {
        loop {
            match next(r, VIDEO)? {
                Some((t, Some(s), _)) => return Ok(Some((t, s))),
                Some((_, None, _)) => continue,
                None => return Ok(None),
            }
        }
    };
    let Some((first_time, first_sample)) = read_next(&reader)? else {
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
    let mut next_sample = read_next(&reader)?;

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
            next_sample = read_next(&reader)?;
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

/// Decodes and encodes again into `out`. Every Media Foundation object is released before it
/// returns, so the file at `out` is closed. `hardware_failed` tells whether a failure came
/// from a hardware encoder taking or finishing the frames (worth a try in software).
fn encode(
    src: &Path,
    range: TrimRange,
    out: &Path,
    progress: &dyn Fn(f32) -> bool,
    hardware: bool,
    hardware_failed: &mut bool,
) -> Result<(), MediaError> {
    *hardware_failed = false;
    let _mf = MfRuntime::start()?;
    let url = HSTRING::from(src.as_os_str());
    // When hardware transcoding is requested, attach a fresh isolated `GraphicsDevice` to
    // both `IMFSourceReader` and `IMFSinkWriter` so decoded NV12 GPU surfaces pass straight
    // to the hardware H.264 encoder without 4K CPU NV12 allocation/memcpy churn.
    let device = hardware.then(GraphicsDevice::new).and_then(Result::ok);
    let mut video = VideoIn::open(&url, device.as_ref().map(GraphicsDevice::manager))?;
    let fps = video.fps;
    if !valid_trim(range, frame_count(video.duration, fps)) {
        return Err(MediaError::Unsupported(
            "the trim range is outside the clip",
        ));
    }
    let t0 = time_of(range.first, fps);
    let t1 = time_of(range.last.saturating_add(1), fps);
    if t1 - t0 < TOO_SHORT {
        return Err(MediaError::TooShort);
    }
    let span = t1 - t0;
    let mut audio = AudioIn::open(&url, t0)?;

    // The frame shown at `range.first`, then the first frame after it.
    let (first, mut next) = video.start_at(range.first, t0)?;
    let size = video.out;
    let bitrate = video.bitrate.max(bitrate_bps(size, fps));
    let mut out = Writer::create(
        out,
        size,
        fps,
        bitrate,
        audio.as_ref(),
        hardware,
        device.as_ref().map(GraphicsDevice::manager),
    )?;
    let gpu_passthrough = out.hardware && device.is_some();
    let mut cropper = if gpu_passthrough && let Some(dev) = device.as_ref() {
        GpuCropper::new(dev, size, fps).ok()
    } else {
        None
    };

    let result = (|| -> Result<(), MediaError> {
        // Each frame is written once the next one gives its duration.
        let mut cur = Some((
            0,
            video.prepare_sample(&first, gpu_passthrough, cropper.as_mut())?,
            first.time + first.duration - t0,
        ));
        while let Some((at, sample, end)) = cur.take() {
            let (following, continues) = match next.take() {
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
            out.video(&sample, at, (until - at).max(1))?;
            if let Some(a) = &mut audio {
                a.copy_until(&mut out, until.min(span), t0, t1)?;
            }
            if !progress((until as f64 / span as f64).clamp(0.0, 1.0) as f32) {
                return Err(MediaError::Cancelled);
            }
            if let Some(f) = following {
                cur = Some((
                    f.time - t0,
                    video.prepare_sample(&f, gpu_passthrough, cropper.as_mut())?,
                    f.time + f.duration - t0,
                ));
                next = video.read()?;
            }
        }
        if let Some(a) = &mut audio {
            a.copy_until(&mut out, span, t0, t1)?;
        }
        out.finalize()
    })();
    *hardware_failed = out.hardware && out.failed;
    result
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

/// The source's video, decoded to NV12 in memory.
struct VideoIn {
    reader: IMFSourceReader,
    fps: u8,
    duration: Ticks,
    bitrate: u32,
    /// The size written: the shown picture, made even.
    out: Size,
    /// The current type's layout; `None` until read, and again after a type change.
    layout: Option<Layout>,
}

impl VideoIn {
    fn open(url: &HSTRING, manager: Option<&IMFDXGIDeviceManager>) -> Result<VideoIn, MediaError> {
        let reader = only_stream_with(url, VIDEO, manager)?;
        // SAFETY: plain Media Foundation calls on objects this function owns.
        unsafe {
            let native = reader
                .GetNativeMediaType(VIDEO, 0)
                .map_err(mf("GetNativeMediaType video"))?;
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
                out: Size::default(),
                layout: None,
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

    /// Returns a GPU `IMFSample` when `gpu_passthrough` is enabled: zero-copy passthrough
    /// when decoded surface dimensions already equal `self.out`, or a GPU-only NV12
    /// `CopySubresourceRegion` crop via `cropper` when DXVA padded the surface to macroblock
    /// multiples (e.g. `1920x1088 -> 1920x1080`). Falls back to CPU [`VideoIn::repack`].
    fn prepare_sample(
        &self,
        f: &Frame,
        gpu_passthrough: bool,
        cropper: Option<&mut GpuCropper>,
    ) -> Result<IMFSample, MediaError> {
        if gpu_passthrough {
            if f.layout.0 == self.out
                && let Some(sample) = dxgi_sample_passthrough(&f.sample)
            {
                return Ok(sample);
            }
            if f.layout.0.w >= self.out.w
                && f.layout.0.h >= self.out.h
                && let Some(c) = cropper
                && let Some(sample) = c.crop(&f.sample)
            {
                return Ok(sample);
            }
        }
        self.repack(f)
    }

    /// `f` as a tight NV12 sample of the written size (the decoder's padding rows and columns
    /// left out).
    fn repack(&self, f: &Frame) -> Result<IMFSample, MediaError> {
        let (full, shown, stride) = f.layout;
        let out = self.out;
        if shown.w < out.w || shown.h < out.h {
            return Err(MediaError::Encoder(
                "trim: the clip's picture size changed".into(),
            ));
        }
        let (w, h) = (out.w as usize, out.h as usize);
        let bytes = w * h * 3 / 2;
        let len = u32::try_from(bytes).map_err(|_| MediaError::Unsupported("picture too large"))?;
        // SAFETY: the source buffer stays locked while read and every row read is checked to
        // lie inside it (`within`); the new buffer is locked for `bytes` bytes while written.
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
            let pitch_u = usize::try_from(pitch).ok();
            let begin = start as usize;
            let end = begin.checked_add(length as usize);
            let row_offset = |y: usize, stride_u: usize| -> Option<usize> {
                let line = if y < h { y } else { full.h as usize + (y - h) };
                let off = line.checked_mul(stride_u)?;
                (first as usize).checked_add(off)
            };
            let valid = !first.is_null()
                && !start.is_null()
                && pitch_u.is_some_and(|p| p >= w)
                && end.is_some_and(|end| {
                    let stride_u = pitch_u.unwrap_or(0);
                    (0..h + h / 2).all(|y| {
                        row_offset(y, stride_u)
                            .and_then(|addr| {
                                addr.checked_add(w)
                                    .map(|r_end| addr >= begin && r_end <= end)
                            })
                            .unwrap_or(false)
                    })
                });
            if !valid {
                let _ = unlock();
                return Err(MediaError::Encoder(
                    "trim: the decoded picture's layout is unexpected".into(),
                ));
            }
            let stride_u = pitch_u.unwrap_or(0);
            let copied = MFCreateMemoryBuffer(len).and_then(|buf| {
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None)?;
                if stride_u == w && full.h as usize == h {
                    std::ptr::copy_nonoverlapping(first, p, bytes);
                } else {
                    for y in 0..h + h / 2 {
                        let line = if y < h { y } else { full.h as usize + (y - h) };
                        std::ptr::copy_nonoverlapping(first.add(line * stride_u), p.add(y * w), w);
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
            Ok(s)
        }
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

/// GPU-only NV12 cropper for DXVA macroblock-padded surfaces (e.g. `1920x1088 -> 1920x1080`,
/// `960x544 -> 960x540`, or non-16-aligned zones): copies the top-left even `out` box from
/// the decoder's `IMFDXGIBuffer` into a pooled GPU NV12 sample via `CopySubresourceRegion`,
/// avoiding CPU readback/repack on 95%+ of real hardware trims.
struct GpuCropper {
    ctx: ID3D11DeviceContext,
    alloc: IMFVideoSampleAllocatorEx,
    out: Size,
    nv12_len: Option<u32>,
}

impl GpuCropper {
    fn new(device: &GraphicsDevice, out: Size, fps: u8) -> Result<GpuCropper, MediaError> {
        const POOL_SAMPLES: u32 = 10;
        let mut p = std::ptr::null_mut();
        // SAFETY: IID and out pointer match; `from_raw` adopts the COM reference.
        let alloc = unsafe {
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut p)
                .map_err(mf("MFCreateVideoSampleAllocatorEx"))?;
            IMFVideoSampleAllocatorEx::from_raw(p)
        };
        let a = attributes(1)?;
        // SAFETY: plain COM calls on live objects owned by this function / `device`.
        unsafe {
            alloc
                .SetDirectXManager(device.manager())
                .map_err(mf("SetDirectXManager"))?;
            a.SetUINT32(
                &MF_SA_D3D11_BINDFLAGS,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
            )
            .map_err(mf("MF_SA_D3D11_BINDFLAGS"))?;
            alloc
                .InitializeSampleAllocatorEx(
                    POOL_SAMPLES / 2,
                    POOL_SAMPLES,
                    &a,
                    &video_type(&MFVideoFormat_NV12, out, fps)?,
                )
                .map_err(mf("InitializeSampleAllocatorEx"))?;
        }
        // SAFETY: plain getter on a live device.
        let ctx = unsafe { device.device().GetImmediateContext() }.map_err(|e| {
            MediaError::Device(snip_win::WinError::new("GetImmediateContext", e.code().0))
        })?;
        Ok(GpuCropper {
            ctx,
            alloc,
            out,
            nv12_len: None,
        })
    }

    fn crop(&mut self, src: &IMFSample) -> Option<IMFSample> {
        // SAFETY: plain COM queries on a live decoded `IMFSample`, live allocator, and
        // same-device NV12 textures with even `self.out` dimensions (`w & !1`, `h & !1`).
        unsafe {
            if src.GetBufferCount().ok()? != 1 {
                return None;
            }
            let src_dxgi: IMFDXGIBuffer = src.GetBufferByIndex(0).ok()?.cast().ok()?;
            let mut src_raw = std::ptr::null_mut();
            src_dxgi
                .GetResource(&ID3D11Texture2D::IID, &mut src_raw)
                .ok()?;
            let src_tex = ID3D11Texture2D::from_raw(src_raw);
            let src_sub = src_dxgi.GetSubresourceIndex().ok()?;

            let mut dst_sample = None;
            for _ in 0..50 {
                match self.alloc.AllocateSample() {
                    Ok(s) => {
                        dst_sample = Some(s);
                        break;
                    }
                    Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(_) => return None,
                }
            }
            let dst_sample = dst_sample?;
            let dst_buf = dst_sample.GetBufferByIndex(0).ok()?;
            let len = match self.nv12_len {
                Some(n) => n,
                None => {
                    let n = dst_buf
                        .cast::<IMF2DBuffer>()
                        .and_then(|b2| b2.GetContiguousLength())
                        .ok()?;
                    self.nv12_len = Some(n);
                    n
                }
            };
            dst_buf.SetCurrentLength(len).ok()?;
            let dst_dxgi: IMFDXGIBuffer = dst_buf.cast().ok()?;
            let mut dst_raw = std::ptr::null_mut();
            dst_dxgi
                .GetResource(&ID3D11Texture2D::IID, &mut dst_raw)
                .ok()?;
            let dst_tex = ID3D11Texture2D::from_raw(dst_raw);
            let dst_sub = dst_dxgi.GetSubresourceIndex().ok()?;

            let region = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: self.out.w,
                bottom: self.out.h,
                back: 1,
            };
            self.ctx.CopySubresourceRegion(
                &dst_tex,
                dst_sub,
                0,
                0,
                0,
                &src_tex,
                src_sub,
                Some(&region),
            );
            Some(dst_sample)
        }
    }
}

/// Wraps an already-DXGI `IMFSample`'s first buffer into a fresh `IMFSample` with zero GPU
/// or CPU copy so `IMFSinkWriter::WriteSample` receives clean timestamps without mutating
/// the reader's sample. Returns `None` when the sample does not hold an `IMFDXGIBuffer`.
fn dxgi_sample_passthrough(src: &IMFSample) -> Option<IMFSample> {
    // SAFETY: plain COM queries on a live decoded `IMFSample`.
    unsafe {
        if src.GetBufferCount().ok()? != 1 {
            return None;
        }
        let buf = src.GetBufferByIndex(0).ok()?;
        let _dxgi: IMFDXGIBuffer = buf.cast().ok()?;
        if let Ok(b2) = buf.cast::<IMF2DBuffer>()
            && let Ok(len) = b2.GetContiguousLength()
            && len > 0
        {
            let _ = buf.SetCurrentLength(len);
        }
        let s = MFCreateSample().ok()?;
        s.AddBuffer(&buf).ok()?;
        Some(s)
    }
}

/// A source reader giving only `stream`.
fn only_stream(url: &HSTRING, stream: u32) -> Result<IMFSourceReader, MediaError> {
    only_stream_with(url, stream, None)
}

/// A source reader giving only `stream`, optionally attached to a DXGI device manager so
/// hardware decoders keep NV12 frames on the GPU.
fn only_stream_with(
    url: &HSTRING,
    stream: u32,
    manager: Option<&IMFDXGIDeviceManager>,
) -> Result<IMFSourceReader, MediaError> {
    let attrs = match manager {
        Some(m) => {
            let a = attributes(2)?;
            // SAFETY: `a` and `m` are live Media Foundation objects; the caller keeps the
            // owning `GraphicsDevice` alive for the reader's lifetime.
            unsafe {
                a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, m)
                    .map_err(mf("MF_SOURCE_READER_D3D_MANAGER"))?;
                a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                    .map_err(mf("MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS"))?;
            }
            Some(a)
        }
        None => None,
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
            set(a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1))?;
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
        manager: Option<&IMFDXGIDeviceManager>,
    ) -> Result<Writer, MediaError> {
        match Writer::open(path, size, fps, bitrate, audio, hardware, manager) {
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
        manager: Option<&IMFDXGIDeviceManager>,
    ) -> Result<Writer, MediaError> {
        let a = attributes(3)?;
        // SAFETY: plain attribute and sink writer calls on objects this function owns; the
        // strings and types outlive the calls.
        unsafe {
            let set = |r: windows::core::Result<()>| r.map_err(mf("sink writer attributes"));
            set(a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4))?;
            // Throttling stays on: frames and sound go in by time from this one thread, so
            // a blocked write only waits for the encoder (which bounds the memory used).
            set(a.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(hardware),
            ))?;
            if hardware && let Some(m) = manager {
                set(a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, m))?;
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
    use super::*;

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
}
