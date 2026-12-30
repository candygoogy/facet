//! Clip inspection for tests and the harness's rec-test: decodes a recording of the test
//! pattern and reads its marks (frame counter, stripe) and the 1 kHz tone back.

#![allow(unsafe_code)]

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use snip_geometry::Size;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFMediaType, IMFSample, IMFSourceReader, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MFAudioFormat_Float, MFCreateMediaType,
    MFMediaType_Audio, MFMediaType_Video, MFSampleExtension_CleanPoint, MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING};

use crate::encoder::{MfRuntime, attributes, mf};
use crate::marks::{TONE_HZ, read_counter, read_stripe};
use crate::{MediaError, TICKS_PER_SECOND, Ticks, media_file};

/// What `inspect` found in a clip.
#[derive(Debug, Clone)]
pub struct ClipReport {
    /// The container's duration (else the end of the last frame).
    pub duration: Ticks,
    /// Video frames decoded.
    pub frames: u64,
    /// The picture size shown.
    pub size: Size,
    /// Frame numbers missing between consecutive frames (an unreadable counter counts as
    /// missing; numbers going backwards count one each).
    pub counter_gaps: u64,
    /// Frames showing the same number as the frame before.
    pub repeated: u64,
    /// The first readable frame number.
    pub first_counter: Option<u64>,
    /// The last readable frame number.
    pub last_counter: Option<u64>,
    /// Whether the clip has a sound track that decodes.
    pub has_audio: bool,
    /// The largest tone-minus-stripe offset, signed; `None` when no stripe had a tone near
    /// it (no sound check was possible).
    pub worst_av_offset_ms: Option<f32>,
    /// Pixels (over all frames) whose chroma, max(R,G,B) - min(R,G,B), is over 40. The pattern
    /// is grey, so any count means something else got into the picture.
    pub coloured_pixels: u64,
    /// Whether the file is a fragmented MP4.
    pub fragmented: bool,
    /// Each frame's time and counter, in stored order.
    pub marks: FrameMarks,
}

/// Each decoded frame's presentation time and counter (`None`: unreadable). Its `Debug`
/// prints only the count, so a failed assertion on a [`ClipReport`] stays short.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct FrameMarks(pub Vec<(Ticks, Option<u64>)>);

impl std::fmt::Debug for FrameMarks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FrameMarks({} frames)", self.0.len())
    }
}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const CHROMA_LIMIT: u8 = 40;
/// A tone is heard above this amplitude (about -26 dBFS).
const TONE_THRESHOLD: f32 = 0.05;
/// Tone and stripe further apart than this are not paired.
const PAIR_MS: f64 = 500.0;

/// Whether the MP4 at `path` is fragmented (a crash's leftover, never remuxed): a quick look
/// at its top-level boxes, nothing decoded. Fragmented clips do not seek exactly: the clip
/// window remuxes them ([`crate::remux_to_plain`]) before it plays them.
pub fn clip_is_fragmented(path: &Path) -> Result<bool, MediaError> {
    is_fragmented(path)
        .map_err(|e| MediaError::Disk(format!("cannot read {}: {e}", path.display())))
}

/// Writes `frames` frames of the test pattern's marks (`draw_marks` on grey, frame `n`
/// holding counter `n`, a stripe each second) at `fps` and `size` with a silent sound track
/// to `path`, a fragmented MP4 as a recording leaves it (remux it for a plain one). Frames go
/// in at their real pace, so the encoder never drops one. For tests and the harness.
#[doc(hidden)]
pub fn write_pattern_clip(
    path: &Path,
    size: Size,
    fps: u8,
    frames: u64,
    device: &crate::GraphicsDevice,
) -> Result<(), MediaError> {
    use crate::timeline::time_of;
    let mut writer = crate::VideoWriter::create(path, size, fps, device)?;
    let silence = vec![0.0f32; crate::AUDIO_RATE as usize / usize::from(fps.max(1)) * 2];
    let start = std::time::Instant::now();
    for n in 0..frames {
        let t = time_of(n, fps);
        let due = start + std::time::Duration::from_nanos(u64::try_from(t).unwrap_or(0) * 100);
        std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
        let frame = crate::SourceFrame {
            texture: pattern_texture(device, size, n, n.is_multiple_of(u64::from(fps)))?,
            capture_time: t,
            content_size: size,
        };
        writer.write_frame(&frame, t)?;
        writer.write_audio(&silence, t)?;
    }
    writer.finish()
}

/// The test pattern's counter on the BGRA texture `texture` of `device`, read back from the
/// graphics card; `None` when it cannot be read. For tests (the clip window's test hook).
#[doc(hidden)]
pub fn texture_counter(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    texture: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
) -> Option<u64> {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_STAGING,
    };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: the out pointer is a live local.
    unsafe { texture.GetDesc(&mut desc) };
    if desc.Height < crate::marks::MARKS_MIN.h {
        return None;
    }
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging = None;
    // SAFETY: `desc` is a valid staging description; the out pointer is a live local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging)) }.ok()?;
    let staging = staging?;
    // SAFETY: both textures are on `device` with the same size and format; the mapping is
    // read within its pitch and the rows asked for, then unmapped.
    unsafe {
        let ctx = device.GetImmediateContext().ok()?;
        ctx.CopyResource(&staging, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .ok()?;
        let stride = mapped.RowPitch as usize;
        let rows = std::slice::from_raw_parts(
            mapped.pData.cast::<u8>(),
            stride * crate::marks::MARKS_MIN.h as usize,
        );
        let n = crate::marks::read_counter(rows, stride);
        ctx.Unmap(&staging, 0);
        n
    }
}

/// The pattern's frame `n` as a BGRA texture on `device`.
fn pattern_texture(
    device: &crate::GraphicsDevice,
    size: Size,
    n: u64,
    stripe: bool,
) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, MediaError> {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    let stride = size.w as usize * 4;
    let mut bgra = vec![128u8; stride * size.h as usize];
    crate::marks::draw_marks(&mut bgra, stride, size, n, stripe);
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.w,
        Height: size.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: bgra.as_ptr().cast(),
        SysMemPitch: stride as u32,
        SysMemSlicePitch: 0,
    };
    let mut texture = None;
    // SAFETY: `desc` and `data` describe `bgra`, which outlives the call; the out pointer is
    // a live local.
    unsafe {
        device
            .device()
            .CreateTexture2D(&desc, Some(&data), Some(&mut texture))
    }
    .map_err(|e| crate::device::dev_err("CreateTexture2D(pattern)", &e))?;
    texture.ok_or(MediaError::Unsupported("no pattern texture"))
}

/// Decodes the clip at `path` and reports its frames, marks and sound.
pub fn inspect(path: &Path) -> Result<ClipReport, MediaError> {
    let fragmented = is_fragmented(path)
        .map_err(|e| MediaError::Disk(format!("cannot read {}: {e}", path.display())))?;
    let _mf = MfRuntime::start()?;
    let url = HSTRING::from(path.as_os_str());
    let video = read_video(&url)?;
    let audio = read_audio(&url)?;
    let duration = container_duration(&url)
        .filter(|d| *d > 0)
        .unwrap_or(video.end);
    let (counter_gaps, repeated) = counter_stats(&video.counters);
    let worst_av_offset_ms = match &audio {
        Some(a) => {
            let onsets: Vec<Ticks> = tone_onsets(&a.mono, a.rate)
                .into_iter()
                .map(|i| a.start + i as i64 * TICKS_PER_SECOND / i64::from(a.rate))
                .collect();
            worst_offset_ms(&stripe_starts(&video.stripes), &onsets)
        }
        None => None,
    };
    Ok(ClipReport {
        duration,
        frames: video.counters.len() as u64,
        size: video.size,
        counter_gaps,
        repeated,
        first_counter: video.counters.iter().find_map(|c| *c),
        last_counter: video.counters.iter().rev().find_map(|c| *c),
        has_audio: audio.is_some(),
        worst_av_offset_ms,
        coloured_pixels: video.coloured,
        fragmented,
        marks: FrameMarks(
            video
                .stripes
                .iter()
                .zip(&video.counters)
                .map(|(&(t, _), &c)| (t, c))
                .collect(),
        ),
    })
}

/// Whether the MP4 at `path` is fragmented: a top-level `moof`, or `mvex` in `moov` (a clip
/// cut off before its first fragment).
fn is_fragmented(path: &Path) -> std::io::Result<bool> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos))?;
        let mut head = [0u8; 8];
        f.read_exact(&mut head)?;
        let (size, kind) = head.split_at(4);
        let mut size = u64::from(u32::from_be_bytes([size[0], size[1], size[2], size[3]]));
        let mut header = 8u64;
        if size == 1 {
            let mut large = [0u8; 8];
            f.read_exact(&mut large)?;
            size = u64::from_be_bytes(large);
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header {
            break;
        }
        match kind {
            b"moof" => return Ok(true),
            b"moov" if size <= 64 << 20 => {
                let mut body = vec![0u8; (size - header) as usize];
                f.read_exact(&mut body)?;
                if has_child(&body, b"mvex") {
                    return Ok(true);
                }
            }
            _ => {}
        }
        pos += size;
    }
    Ok(false)
}

/// Whether the box contents `body` hold a direct child box of `kind`.
fn has_child(body: &[u8], kind: &[u8; 4]) -> bool {
    let mut at = 0usize;
    while let Some(head) = body.get(at..at + 8) {
        if &head[4..8] == kind {
            return true;
        }
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if size < 8 {
            return false;
        }
        at += size;
    }
    false
}

/// Missing and repeated frame numbers, from each frame's counter (`None`: unreadable).
fn counter_stats(counters: &[Option<u64>]) -> (u64, u64) {
    let (mut gaps, mut repeated) = (0u64, 0u64);
    let mut prev: Option<u64> = None;
    for c in counters {
        let Some(c) = *c else { continue };
        if let Some(p) = prev {
            match c.cmp(&p) {
                std::cmp::Ordering::Greater => gaps += c - p - 1,
                std::cmp::Ordering::Equal => repeated += 1,
                std::cmp::Ordering::Less => gaps += 1,
            }
        }
        prev = Some(c);
    }
    (gaps, repeated)
}

/// Times of frames where the stripe appears (showing, and not on the frame before).
fn stripe_starts(stripes: &[(Ticks, bool)]) -> Vec<Ticks> {
    let mut before = false;
    let mut out = Vec::new();
    for &(t, on) in stripes {
        if on && !before {
            out.push(t);
        }
        before = on;
    }
    out
}

/// Amplitude of `TONE_HZ` in `x` (Goertzel).
fn tone_amplitude(x: &[f32], rate: u32) -> f32 {
    let w = std::f64::consts::TAU * f64::from(TONE_HZ) / f64::from(rate);
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s = f64::from(v) + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = (s1 * s1 + s2 * s2 - c * s1 * s2).max(0.0);
    (2.0 * power.sqrt() / x.len().max(1) as f64) as f32
}

/// Sample indices where the 1 kHz tone starts after at least 200 ms without it.
fn tone_onsets(mono: &[f32], rate: u32) -> Vec<usize> {
    // Two cycles of the tone per window, a millisecond per step.
    let n = (rate as usize / TONE_HZ as usize * 2).max(2);
    let hop = (rate as usize / 1000).max(1);
    let quiet = rate as usize / 5;
    let amp = |i: usize| tone_amplitude(&mono[i..i + n], rate);
    let mut out = Vec::new();
    let mut last_heard: Option<usize> = None;
    let mut i = 0;
    while i + n <= mono.len() {
        if amp(i) >= TONE_THRESHOLD {
            if last_heard.is_none_or(|l| i - l >= quiet) {
                // The start is where a window holds half the tone: half the peak amplitude.
                let end = (i + 20 * hop).min(mono.len() - n);
                let peak = (i..=end).step_by(hop).map(amp).fold(0.0f32, f32::max);
                let from = i.saturating_sub(n);
                let first = (from..=i).find(|&j| amp(j) >= peak / 2.0).unwrap_or(i);
                out.push(first + n / 2);
            }
            last_heard = Some(i);
        }
        i += hop;
    }
    out
}

/// The signed offset (tone minus stripe) of largest size over the paired stripes; `None` if
/// no stripe had a tone near it.
fn worst_offset_ms(stripes: &[Ticks], onsets: &[Ticks]) -> Option<f32> {
    let mut worst: Option<f64> = None;
    for &s in stripes {
        let nearest = onsets
            .iter()
            .map(|&o| (o - s) as f64 / 10_000.0)
            .filter(|d| d.abs() <= PAIR_MS)
            .min_by(|a, b| a.abs().total_cmp(&b.abs()));
        if let Some(d) = nearest
            && worst.is_none_or(|w| d.abs() > w.abs())
        {
            worst = Some(d);
        }
    }
    worst.map(|w| w as f32)
}

/// A source reader giving only `stream`, converted to `major`/`subtype`.
fn reader(
    url: &HSTRING,
    stream: u32,
    major: &GUID,
    subtype: &GUID,
) -> Result<IMFSourceReader, MediaError> {
    let a = attributes(1)?;
    // SAFETY: plain Media Foundation calls on objects this function owns.
    unsafe {
        a.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
            .map_err(mf("video processing"))?;
        let r = media_file::reader(url, Some(&a)).map_err(mf("MFCreateSourceReaderFromURL"))?;
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(mf("SetStreamSelection"))?;
        r.SetStreamSelection(stream, true)
            .map_err(mf("SetStreamSelection"))?;
        let t = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, major).map_err(mf("type"))?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype).map_err(mf("type"))?;
        r.SetCurrentMediaType(stream, None, &t)
            .map_err(mf("SetCurrentMediaType"))?;
        Ok(r)
    }
}

/// The next sample of `stream`: `Ok(None)` at the end.
fn next(
    r: &IMFSourceReader,
    stream: u32,
) -> Result<Option<(Ticks, Option<IMFSample>)>, MediaError> {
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
        return Err(MediaError::Encoder("the source reader failed".into()));
    }
    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 && sample.is_none() {
        return Ok(None);
    }
    Ok(Some((time, sample)))
}

/// The decoded picture's buffer size and shown size, and its default stride.
pub(crate) fn picture_layout(t: &IMFMediaType) -> Result<(Size, Size, Option<i32>), MediaError> {
    // SAFETY: plain getters on a live media type; the blob fits `area`.
    unsafe {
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

struct VideoScan {
    counters: Vec<Option<u64>>,
    stripes: Vec<(Ticks, bool)>,
    coloured: u64,
    size: Size,
    end: Ticks,
}

fn read_video(url: &HSTRING) -> Result<VideoScan, MediaError> {
    let r = reader(url, VIDEO, &MFMediaType_Video, &MFVideoFormat_RGB32)?;
    let mut scan = VideoScan {
        counters: Vec::new(),
        stripes: Vec::new(),
        coloured: 0,
        size: Size::default(),
        end: 0,
    };
    let mut top_down = Vec::new();
    while let Some((time, sample)) = next(&r, VIDEO)? {
        let Some(sample) = sample else { continue };
        // The type can change after the first frame (the decoder learns the real size).
        // SAFETY: plain getter on a live reader.
        let t = unsafe { r.GetCurrentMediaType(VIDEO) }.map_err(mf("GetCurrentMediaType"))?;
        let (full, shown, stride) = picture_layout(&t)?;
        scan.size = shown;
        let row = shown.w as usize * 4;
        top_down.resize(row * shown.h as usize, 0);
        copy_rows(&sample, full, shown, stride, &mut top_down)?;
        scan.counters.push(read_counter(&top_down, row));
        scan.stripes
            .push((time, read_stripe(&top_down, row, shown.w)));
        scan.coloured += top_down
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| {
                let (hi, lo) = (p[0].max(p[1]).max(p[2]), p[0].min(p[1]).min(p[2]));
                hi - lo > CHROMA_LIMIT
            })
            .count() as u64;
        // SAFETY: plain getter on a live sample.
        let d = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
        scan.end = scan.end.max(time + d);
    }
    Ok(scan)
}

/// Copies the shown rows of an RGB32 frame, top row first, into `out` (`shown.w * 4` a row).
fn copy_rows(
    sample: &IMFSample,
    full: Size,
    shown: Size,
    stride: Option<i32>,
    out: &mut [u8],
) -> Result<(), MediaError> {
    let row = shown.w as usize * 4;
    // SAFETY: the buffer stays locked while read; each row read starts at scanline 0 plus a
    // pitch the buffer gave (or the type's stride, whose sign gives the row order) and reads
    // `row` bytes, within a `full`-sized RGB32 picture since `shown` fits in `full`.
    unsafe {
        let buf = sample
            .ConvertToContiguousBuffer()
            .map_err(mf("ConvertToContiguousBuffer"))?;
        let two_d = windows::core::Interface::cast::<IMF2DBuffer>(&buf).ok();
        let (mut first, mut pitch) = (std::ptr::null_mut::<u8>(), 0i32);
        match &two_d {
            Some(b) => b.Lock2D(&mut first, &mut pitch).map_err(mf("Lock2D"))?,
            None => {
                let mut p = std::ptr::null_mut();
                buf.Lock(&mut p, None, None).map_err(mf("Lock"))?;
                pitch = stride.unwrap_or(full.w as i32 * 4);
                first = if pitch < 0 {
                    p.add(pitch.unsigned_abs() as usize * (full.h as usize - 1))
                } else {
                    p
                };
            }
        }
        for (y, dst) in out.chunks_exact_mut(row).enumerate() {
            let src = first.offset(y as isize * pitch as isize);
            std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), row);
        }
        match &two_d {
            Some(b) => b.Unlock2D().map_err(mf("Unlock2D"))?,
            None => buf.Unlock().map_err(mf("Unlock"))?,
        }
    }
    Ok(())
}

struct AudioScan {
    /// Time of the first sound sample.
    start: Ticks,
    rate: u32,
    /// The channels' mean.
    mono: Vec<f32>,
}

/// The sound track decoded to mono; `None` without one.
fn read_audio(url: &HSTRING) -> Result<Option<AudioScan>, MediaError> {
    let Ok(r) = reader(url, AUDIO, &MFMediaType_Audio, &MFAudioFormat_Float) else {
        return Ok(None);
    };
    // SAFETY: plain getters on a live reader and type.
    let (rate, channels) = unsafe {
        let t = r
            .GetCurrentMediaType(AUDIO)
            .map_err(mf("GetCurrentMediaType"))?;
        (
            t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                .map_err(mf("sample rate"))?,
            t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                .map_err(mf("channels"))? as usize,
        )
    };
    let mut start: Option<Ticks> = None;
    let mut mono: Vec<f32> = Vec::new();
    while let Some((time, sample)) = next(&r, AUDIO)? {
        let Some(sample) = sample else { continue };
        let t0 = *start.get_or_insert(time);
        // Each block at its own time; a hole becomes silence.
        let at = ((time - t0) as i128 * i128::from(rate) / i128::from(TICKS_PER_SECOND)) as usize;
        if at > mono.len() {
            mono.resize(at, 0.0);
        }
        // SAFETY: the buffer stays locked while its `len` bytes are read as f32 samples
        // (the type asked for is float; Media Foundation aligns its buffers).
        unsafe {
            let buf = sample
                .ConvertToContiguousBuffer()
                .map_err(mf("ConvertToContiguousBuffer"))?;
            let (mut p, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
            buf.Lock(&mut p, None, Some(&mut len)).map_err(mf("Lock"))?;
            let f = std::slice::from_raw_parts(p.cast::<f32>(), len as usize / 4);
            mono.extend(
                f.chunks_exact(channels.max(1))
                    .map(|c| c.iter().sum::<f32>() / c.len() as f32),
            );
            buf.Unlock().map_err(mf("Unlock"))?;
        }
    }
    Ok(start.map(|start| AudioScan { start, rate, mono }))
}

/// The container's duration.
fn container_duration(url: &HSTRING) -> Option<Ticks> {
    let r = media_file::reader(url, None).ok()?;
    // SAFETY: plain Media Foundation calls on a reader this function owns.
    unsafe {
        let v = r
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .ok()?;
        u64::try_from(&v).ok().and_then(|d| Ticks::try_from(d).ok())
    }
}

/// One coded video frame as the clip stores it.
#[derive(Debug, Clone)]
pub struct CodedFrame {
    /// Its presentation time.
    pub time: Ticks,
    /// Whether the container marks it as a key frame (a seek may start decoding there).
    pub key: bool,
    /// The H.264 NAL unit types in it, in order (5: an IDR slice, 1: another slice).
    pub nal_types: Vec<u8>,
}

impl CodedFrame {
    /// Whether it is an IDR picture: decoding can start there.
    pub fn idr(&self) -> bool {
        self.nal_types.contains(&5)
    }
}

/// The clip's coded video frames in stored order, not decoded.
pub fn coded_frames(path: &Path) -> Result<Vec<CodedFrame>, MediaError> {
    let _mf = MfRuntime::start()?;
    let r = coded_reader(path)?;
    let mut out = Vec::new();
    while let Some((time, sample)) = next(&r, VIDEO)? {
        if let Some(sample) = sample {
            out.push(coded(&sample, time)?);
        }
    }
    Ok(out)
}

/// Where a seek to `t` makes decoding start: the first coded frame the clip gives after it
/// (`None` past the end). Each call opens the clip afresh (see [`counter_at`]).
pub fn seek_landing(path: &Path, t: Ticks) -> Result<Option<CodedFrame>, MediaError> {
    let _mf = MfRuntime::start()?;
    let r = coded_reader(path)?;
    seek(&r, t)?;
    while let Some((time, sample)) = next(&r, VIDEO)? {
        if let Some(sample) = sample {
            return Ok(Some(coded(&sample, time)?));
        }
    }
    Ok(None)
}

/// A reader giving the video stream's stored (compressed) samples: no type is set.
fn coded_reader(path: &Path) -> Result<IMFSourceReader, MediaError> {
    let url = HSTRING::from(path.as_os_str());
    let r = media_file::reader(&url, None).map_err(mf("MFCreateSourceReaderFromURL"))?;
    // SAFETY: plain Media Foundation calls on a reader this function owns.
    unsafe {
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(mf("SetStreamSelection"))?;
        r.SetStreamSelection(VIDEO, true)
            .map_err(mf("SetStreamSelection"))?;
        Ok(r)
    }
}

/// A stored video sample as a `CodedFrame`.
fn coded(sample: &IMFSample, time: Ticks) -> Result<CodedFrame, MediaError> {
    // SAFETY: the buffer stays locked while its `len` bytes are read.
    unsafe {
        let key = sample
            .GetUINT32(&MFSampleExtension_CleanPoint)
            .is_ok_and(|v| v != 0);
        let buf = sample
            .ConvertToContiguousBuffer()
            .map_err(mf("ConvertToContiguousBuffer"))?;
        let (mut p, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
        buf.Lock(&mut p, None, Some(&mut len)).map_err(mf("Lock"))?;
        let nal_types = nal_types(std::slice::from_raw_parts(p, len as usize));
        buf.Unlock().map_err(mf("Unlock"))?;
        Ok(CodedFrame {
            time,
            key,
            nal_types,
        })
    }
}

/// Seeks `r` to `t` (Media Foundation lands at or before it).
fn seek(r: &IMFSourceReader, t: Ticks) -> Result<(), MediaError> {
    let at = PROPVARIANT::from(t);
    // SAFETY: `at` is a VT_I8 position in 100 ns units (GUID_NULL) and outlives the call.
    unsafe { r.SetCurrentPosition(&GUID::zeroed(), &at) }.map_err(mf("SetCurrentPosition"))
}

/// The NAL unit types in an H.264 sample: start-code delimited (Annex B), else with 4-byte
/// lengths.
fn nal_types(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]) {
        let mut i = 0;
        while i + 3 < data.len() {
            if data[i..i + 3] == [0, 0, 1] {
                out.push(data[i + 3] & 0x1f);
                i += 3;
            } else {
                i += 1;
            }
        }
    } else {
        let mut i = 0;
        while let Some(l) = data.get(i..i + 4) {
            let len = u32::from_be_bytes([l[0], l[1], l[2], l[3]]) as usize;
            if let Some(&h) = data.get(i + 4) {
                out.push(h & 0x1f);
            }
            i += 4 + len;
        }
    }
    out
}

/// Seeks to `t` as a player does and gives the frame counter of the frame shown at `t`
/// (`None` when unreadable or past the end). Each call opens the clip afresh: on a
/// fragmented MP4, Media Foundation's source now and then (about one run of 16 seeks in 20
/// on one reader) answers a seek into the last second or two with the end of the stream;
/// a fresh reader never did in 1600 seeks.
pub fn counter_at(path: &Path, t: Ticks) -> Result<Option<u64>, MediaError> {
    let _mf = MfRuntime::start()?;
    let url = HSTRING::from(path.as_os_str());
    let r = reader(&url, VIDEO, &MFMediaType_Video, &MFVideoFormat_RGB32)?;
    seek(&r, t)?;
    // The seek lands at or before `t`; decoding runs on to the frame covering `t` (or the
    // first one past it, should the seek land late).
    while let Some((time, sample)) = next(&r, VIDEO)? {
        let Some(sample) = sample else { continue };
        // SAFETY: plain getter on a live sample.
        let d = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
        if time + d <= t {
            continue;
        }
        // SAFETY: plain getter on a live reader.
        let ty = unsafe { r.GetCurrentMediaType(VIDEO) }.map_err(mf("GetCurrentMediaType"))?;
        let (full, size, stride) = picture_layout(&ty)?;
        let row = size.w as usize * 4;
        let mut rows = vec![0; row * size.h as usize];
        copy_rows(&sample, full, size, stride, &mut rows)?;
        return Ok(read_counter(&rows, row));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_reads_samples_and_duration_inside_a_deep_folder()
    -> Result<(), Box<dyn std::error::Error>> {
        let _mf = MfRuntime::start()?;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target/tmp");
        std::fs::create_dir_all(&root)?;
        let dir = root.join(format!("verify-{}-{}", std::process::id(), "x".repeat(231)));
        std::fs::create_dir(&dir)?;
        // Two 8 kHz PCM samples, without a sound device or a video encoder.
        let source = dir.join("sound-for-verification.wav");
        let wav = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\
                    \x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0\0\x40\0\xc0";
        std::fs::write(&source, wav)?;
        let url = HSTRING::from(source.as_os_str());
        let duration = container_duration(&url);
        let audio = read_audio(&url);
        std::fs::remove_file(source)?;
        std::fs::remove_dir(dir)?;
        assert_eq!(duration, Some(2 * TICKS_PER_SECOND / 8000));
        let audio = audio?.ok_or("the sound track was lost")?;
        assert_eq!(audio.rate, 8000);
        assert_eq!(audio.start, 0);
        assert_eq!(audio.mono, [0.5, -0.5]);
        Ok(())
    }
}
