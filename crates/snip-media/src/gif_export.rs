//! GIF export: up to the first `max_seconds` of a clip (or of a trim range), at 24 or 12
//! frames a second, scaled to 480, 640 or 800 pixels wide, looping forever (D2).
//!
//! The clip is decoded on the graphics card (Media Foundation's source reader on
//! `GraphicsDevice`'s device manager); only the frames the GIF shows are scaled and turned
//! into BGRA by the D3D11 video processor and read back. Each GIF frame gets its own palette
//! (`gif::Frame::from_rgba_speed`: exact when the frame has at most 256 colours, as screen
//! content often has, else NeuQuant), and quantising and LZW run on several threads while
//! this one decodes; a writer thread puts the frames in order.
//!
//! GIF frame k shows source frame `gif_frames(..)[k]` (counted from the range's first
//! frame): the last decoded picture that starts at or before that frame's time, so clips
//! with frames left out (a still screen) work too.

#![allow(unsafe_code)]

use std::collections::BTreeMap;
use std::io::{BufWriter, Write, sink};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};

use snip_geometry::Size;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFDXGIBuffer, IMFSample, IMFSourceReader, MF_LOW_LATENCY, MF_MT_FRAME_RATE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF2DBuffer_LockFlags_Read, MFCreateMediaType, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING, Interface};

use crate::device::{GraphicsDevice, MediaError, dev_err};
use crate::encoder::{MfRuntime, attributes, mf};
use crate::keyframes::KeyFrames;
use crate::media_file;
use crate::remux::{reserve_temporary, temporary_path};
use crate::timeline::{
    FALLBACK_FPS, GIF_DEFAULT_QUALITY, GIF_DEFAULT_WIDTH, GIF_MAX_SECONDS, GifQuality, Ticks,
    TrimRange, fps_from_ratio, frame_count, frame_duration, gif_delays, gif_frames, gif_size,
    last_time_of, nearest_frame, time_of,
};
use crate::verify::picture_layout;

/// How a GIF is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GifOptions {
    /// High: 24 frames a second; Low: 12.
    pub quality: GifQuality,
    /// Wanted width in pixels (480, 640 or 800); a narrower clip keeps its own size.
    pub width: u32,
    /// The longest GIF, in seconds (`GIF_MAX_SECONDS`).
    pub max_seconds: u32,
}

impl Default for GifOptions {
    fn default() -> GifOptions {
        GifOptions {
            quality: GIF_DEFAULT_QUALITY,
            width: GIF_DEFAULT_WIDTH,
            max_seconds: GIF_MAX_SECONDS,
        }
    }
}

/// NeuQuant's sampling step (1 best and slowest, 30 fastest); 10 is the crate's own advice.
const QUANT_SPEED: i32 = 10;
/// The estimate encodes one GIF frame in this many.
const ESTIMATE_EVERY: usize = 10;
/// Most quantising threads (the decoding stays the slower side).
const MOST_WORKERS: usize = 8;
/// Input views kept for the decoder's surfaces.
const VIEW_CACHE: usize = 32;
/// Staging textures in turn: a picture is read back while later ones are still being
/// scaled and copied, so the read rarely waits for the graphics card.
const RING: usize = 3;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Writes the GIF of `src` (within `range`, if given) to `dst`, through a temporary file
/// beside it that replaces `dst` at the end. `progress` gets 0 to 1 as the work goes and
/// returns `false` to cancel. A cancelled or failed export leaves no file. Run it on a
/// worker thread (it sets up multithreaded COM on the thread).
pub fn export_gif(
    src: &Path,
    range: Option<TrimRange>,
    opts: GifOptions,
    dst: &Path,
    progress: impl Fn(f32) -> bool,
) -> Result<(), MediaError> {
    let target = crate::Destination::checked(dst).map_err(|e| MediaError::Disk(e.to_string()))?;
    export_gif_to(src, range, opts, target, progress)
}

/// Encode using the destination checked when the Save dialog returned.
pub fn export_gif_to(
    src: &Path,
    range: Option<TrimRange>,
    opts: GifOptions,
    target: crate::Destination<'_>,
    progress: impl Fn(f32) -> bool,
) -> Result<(), MediaError> {
    let dst = target.path();
    place_gif(target, |mut file| {
        let disk = |e: std::io::Error| MediaError::Disk(format!("{}: {e}", dst.display()));
        let write = |kept, file| -> Result<_, MediaError> {
            let mut sink = BufWriter::with_capacity(64 * 1024, file);
            encode(src, range, opts, 1, &mut sink, &progress, kept)?;
            Ok(sink)
        };
        let kept = KeptDevice::take()?;
        let (reused, generation) = (kept.reused, kept.generation);
        // A failure on a device kept from an earlier run (gone with a graphics reset) is
        // tried once more on a new one; a cancel or a disk error is not.
        let written = match write(kept, file.try_clone().map_err(disk)?) {
            Err(e) if reused && !matches!(e, MediaError::Cancelled | MediaError::Disk(_)) => {
                tracing::warn!(
                    kind = e.category(),
                    "GIF: export failed on the kept device, retrying"
                );
                use std::io::Seek;
                file.set_len(0).map_err(disk)?;
                file.rewind().map_err(disk)?;
                let fresh = prepare(&progress, || KeptDevice::replacement(generation))?;
                write(fresh, file)?
            }
            r => r?,
        };
        let file = written.into_inner().map_err(|e| disk(e.into_error()))?;
        file.sync_all().map_err(disk)?;
        drop(file);
        if !progress(1.0) {
            return Err(MediaError::Cancelled);
        }
        Ok(())
    })
}

fn place_gif(
    target: crate::Destination<'_>,
    write: impl FnOnce(std::fs::File) -> Result<(), MediaError>,
) -> Result<(), MediaError> {
    let dst = target.path();
    let disk = |e: std::io::Error| MediaError::Disk(format!("{}: {e}", dst.display()));
    let (temp, file) = reserve_temporary(|| temporary_path(dst)).map_err(disk)?;
    let result = write(file).and_then(|()| target.place(&temp).map_err(disk));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// About how many bytes `export_gif` would write: every tenth GIF frame is made, each from
/// the key frame at or before its time (see [`sample`]), and their size is scaled up to all
/// the frames. `cancel` returning `true` stops it (`Err(Cancelled)`). Run it on a worker
/// thread.
pub fn estimate_gif_bytes(
    src: &Path,
    range: Option<TrimRange>,
    opts: GifOptions,
    cancel: impl Fn() -> bool,
) -> Result<u64, MediaError> {
    let done = estimate(src, range, opts, &cancel)?;
    Ok(extrapolate(&done, done.frames as u64))
}

/// Count the sampled GIF without keeping its bytes. If a device kept from an earlier
/// run fails after a graphics reset, try once more on a new device.
fn estimate(
    src: &Path,
    range: Option<TrimRange>,
    opts: GifOptions,
    cancel: &dyn Fn() -> bool,
) -> Result<Done, MediaError> {
    let progress = |_| !cancel();
    let kept = prepare(&progress, KeptDevice::take)?;
    let (reused, generation) = (kept.reused, kept.generation);
    match encode(
        src,
        range,
        opts,
        ESTIMATE_EVERY,
        &mut sink(),
        &progress,
        kept,
    ) {
        Err(e) if reused && !matches!(e, MediaError::Cancelled) => {
            tracing::warn!(
                kind = e.category(),
                "GIF: estimate failed on the kept device, retrying"
            );
            let fresh = prepare(&progress, || KeptDevice::replacement(generation))?;
            encode(
                src,
                range,
                opts,
                ESTIMATE_EVERY,
                &mut sink(),
                &progress,
                fresh,
            )
        }
        r => r,
    }
}

/// A width change or a panel close can come before or during setup. In
/// particular, do not open the clip again on a replacement device after Cancel.
fn prepare<T>(
    progress: &dyn Fn(f32) -> bool,
    make: impl FnOnce() -> Result<T, MediaError>,
) -> Result<T, MediaError> {
    if !progress(0.0) {
        return Err(MediaError::Cancelled);
    }
    let ready = make()?;
    if !progress(0.0) {
        return Err(MediaError::Cancelled);
    }
    Ok(ready)
}

/// The bytes of a GIF of `frames` frames, from the frames `done` made (one in
/// `ESTIMATE_EVERY`): its header, the frames' mean size times `frames`, the trailer.
fn extrapolate(done: &Done, frames: u64) -> u64 {
    // The trailer is one byte; the frames are what lies between it and the header.
    let body = done.bytes.saturating_sub(done.header + 1);
    let made = (done.made as u64).max(1);
    done.header + body * frames / made + 1
}

/// About how many bytes `export_gif` would write at `width`, at High and at Low.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GifSizes {
    /// At High (24 frames a second).
    pub high: u64,
    /// At Low (12 frames a second).
    pub low: u64,
}

/// [`estimate_gif_bytes`] for both qualities at `width` from one decoding: Low's frame k is
/// High's frame 2k (`gif_frames`), so Low's frames are half of High's, and each costs
/// about what a High frame costs (every frame has its own palette; only the delay, of a
/// fixed size, differs). Run it on a worker thread.
pub fn estimate_gif_sizes(
    src: &Path,
    range: Option<TrimRange>,
    width: u32,
    max_seconds: u32,
    cancel: impl Fn() -> bool,
) -> Result<GifSizes, MediaError> {
    let opts = GifOptions {
        quality: GifQuality::High,
        width,
        max_seconds,
    };
    let done = estimate(src, range, opts, &cancel)?;
    let frames = done.frames as u64;
    Ok(GifSizes {
        high: extrapolate(&done, frames),
        low: extrapolate(&done, frames.div_ceil(2)),
    })
}

/// The graphics device of the last GIF run that went well, kept for the next (the estimate
/// of each width, then the export) until [`release_gif_device`]: making one costs tens of
/// milliseconds.
static KEPT: Mutex<Slot> = Mutex::new(Slot {
    kept: None,
    generation: 0,
});

/// What [`KEPT`] holds: the device, and how many times one was let go
/// ([`release_gif_device`]); a run that started before the last release keeps nothing.
struct Slot {
    kept: Option<Kept>,
    generation: u64,
}

/// A device and a Media Foundation start, which keeps the device manager's runtime up while
/// the device waits in [`KEPT`].
struct Kept {
    // Before `_mf`: fields drop in order, and Media Foundation shuts down last.
    device: GraphicsDevice,
    _mf: MfRuntime,
}

// SAFETY: the device is multithread-protected and the DXGI device manager is free-threaded;
// only one run at a time holds a `Kept` (it is taken out of `KEPT`), and `MfRuntime` holds no
// state of the thread that made it (`MFShutdown` may run on any thread).
unsafe impl Send for Kept {}

impl Kept {
    fn new() -> Result<Kept, MediaError> {
        let mf = MfRuntime::start()?;
        Ok(Kept {
            device: GraphicsDevice::new()?,
            _mf: mf,
        })
    }
}

/// The device a GIF run uses: the kept one, else a new one.
struct KeptDevice {
    kept: Kept,
    /// It was kept from an earlier run.
    reused: bool,
    /// [`Slot::generation`] when the run took it.
    generation: u64,
}

impl KeptDevice {
    fn take() -> Result<KeptDevice, MediaError> {
        Self::take_with(Kept::new)
    }

    fn take_with(create: impl FnOnce() -> Result<Kept, MediaError>) -> Result<Self, MediaError> {
        // The panel can close while the worker creates a device. Remember
        // the start of this run even when the slot is empty.
        let (taken, generation) = KEPT
            .lock()
            .map_or((None, u64::MAX), |mut k| (k.kept.take(), k.generation));
        Ok(Self {
            reused: taken.is_some(),
            kept: match taken {
                Some(device) => device,
                None => create()?,
            },
            generation,
        })
    }

    /// A retry belongs to the same run even if the panel has since closed.
    fn replacement(generation: u64) -> Result<Self, MediaError> {
        Ok(Self {
            kept: Kept::new()?,
            reused: false,
            generation,
        })
    }

    /// Kept for the next run, unless another run's device is kept already or the kept
    /// device was let go since this run took its own (a release wins over a late keep).
    fn keep(self) {
        if let Ok(mut k) = KEPT.lock()
            && k.kept.is_none()
            && k.generation == self.generation
        {
            k.kept = Some(self.kept);
        }
    }
}

/// Lets the device kept between GIF runs go (the GIF panel closed).
pub fn release_gif_device() {
    let kept = KEPT.lock().ok().and_then(|mut k| {
        k.generation = k.generation.wrapping_add(1);
        k.kept.take()
    });
    drop(kept);
}

/// What `encode` made.
struct Done {
    /// Total bytes written, including the trailer.
    bytes: u64,
    /// Bytes before the first frame (header, screen descriptor, loop extension).
    header: u64,
    /// GIF frames in the whole GIF.
    frames: usize,
    /// GIF frames actually written to `sink` (all, or one in `every`).
    made: usize,
}

/// A frame for the quantisers: order, BGRA pixels, delay.
type Job = (usize, Vec<u8>, u16);
/// Recycled BGRA frame pixel buffers shared between the scaler and quantisers.
type BufferPool = Mutex<Vec<Vec<u8>>>;
/// A frame for the writer: order, the finished frame (`None`: the frame before it again, for a
/// source picture shown by several GIF frames), delay.
type Made = (usize, Option<gif::Frame<'static>>, u16);

/// Makes the GIF into `sink` on `kept`'s device, writing GIF frames 0, `every`,
/// 2 `every`, … (every one decoded with `every` 1, else sampled at key frames). The device is
/// kept after a success or a cancelled estimate. Borrowing the sink until the
/// threads finish lets estimates and exports share one copy of the encoder.
fn encode(
    src: &Path,
    range: Option<TrimRange>,
    opts: GifOptions,
    every: usize,
    sink: &mut (dyn Write + Send),
    progress: &dyn Fn(f32) -> bool,
    kept: KeptDevice,
) -> Result<Done, MediaError> {
    if let Some(r) = range
        && r.first > r.last
    {
        return Err(MediaError::Unsupported("empty GIF range"));
    }
    // This thread's COM and Media Foundation start (the kept device's may be another's).
    let _mf = MfRuntime::start()?;
    let done = encode_on(src, range, opts, every, sink, progress, &kept.kept.device);
    // A new width can cancel a healthy estimate. Its decoder and workers
    // have finished, and keep still checks the panel's generation.
    if done.is_ok() || (every > 1 && matches!(done, Err(MediaError::Cancelled))) {
        kept.keep();
    }
    done
}

fn encode_on(
    src: &Path,
    range: Option<TrimRange>,
    opts: GifOptions,
    every: usize,
    sink: &mut (dyn Write + Send),
    progress: &dyn Fn(f32) -> bool,
    device: &GraphicsDevice,
) -> Result<Done, MediaError> {
    // An estimate seeks to each key frame it takes: the decoder hands each over at once.
    let mut video = Video::open(src, device, every > 1)?;
    let size = gif_size(video.shown, opts.width);
    let w16 = u16::try_from(size.w).map_err(|_| MediaError::Unsupported("GIF too wide"))?;
    let h16 = u16::try_from(size.h).map_err(|_| MediaError::Unsupported("GIF too tall"))?;
    let scale = || Scaler::new(device.device(), size);
    let mut scaler = if every > 1 {
        prepare(progress, scale)?
    } else {
        scale()?
    };

    let gif_fps = opts.quality.fps();
    let fps = video.fps;
    let first = range.map_or(0, |r| r.first);
    // Frames in the range, bounded by the container's length (plus slack: the end of the
    // decoded frames is what finally counts).
    let in_clip = video
        .duration
        .map_or(u64::MAX, |d| {
            frame_count(d, fps).saturating_add(u64::from(fps))
        })
        .saturating_sub(first);
    let count = range
        .map_or(u64::MAX, |r| (r.last - r.first).saturating_add(1))
        .min(in_clip);
    let picks: Vec<u64> = gif_frames(count, fps, gif_fps, opts.max_seconds)
        .into_iter()
        .map(|f| first + f)
        .collect();
    let delays = gif_delays(picks.len(), gif_fps);
    if first > 0 {
        video.seek(time_of(first, fps));
    }

    let workers = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .saturating_sub(1)
        .clamp(1, MOST_WORKERS);
    with_workers(workers, w16, h16, sink, |sending| {
        if every <= 1 {
            decode(&mut video, &mut scaler, &picks, &delays, sending, progress)
        } else {
            estimate_pictures(src, &video, first, &picks, every, progress).and_then(|stored| {
                let s = &stored;
                sample(
                    &mut video,
                    &mut scaler,
                    &picks,
                    &delays,
                    every,
                    s,
                    sending,
                    progress,
                )
            })
        }
    })
}

/// The decoder feeds the quantisers and writer only after all of them
/// have started. An early return drops the senders and releases any
/// workers that are already waiting for their first picture.
fn with_workers(
    workers: usize,
    w16: u16,
    h16: u16,
    sink: &mut (dyn Write + Send),
    send: impl FnOnce(
        (&SyncSender<Job>, &SyncSender<Made>, &BufferPool),
    ) -> Result<(usize, usize), MediaError>,
) -> Result<Done, MediaError> {
    let stop = AtomicBool::new(false);
    let stop = &stop;
    let (job_tx, job_rx) = sync_channel::<Job>(workers * 2);
    let job_rx = Arc::new(Mutex::new(job_rx));
    let (done_tx, done_rx) = sync_channel::<Made>(workers * 2);
    let max_pool = workers * 2 + RING;
    let buf_pool = Arc::new(Mutex::new(Vec::<Vec<u8>>::with_capacity(max_pool)));

    std::thread::scope(|s| {
        let mut pool = Vec::with_capacity(workers);
        for _ in 0..workers {
            let (rx, tx, bufs) = (Arc::clone(&job_rx), done_tx.clone(), Arc::clone(&buf_pool));
            pool.push(crate::clip_worker::spawn(s, "GIF quantiser", move || {
                quantise(&rx, &tx, &bufs, max_pool, w16, h16, stop)
            })?);
        }
        // Only the threads (and the decoder, until it ends) hold the channels' other ends:
        // when they all stop, the side feeding them sees it instead of waiting forever.
        drop(job_rx);
        let writer = crate::clip_worker::spawn(s, "GIF writer", move || {
            write_frames(sink, w16, h16, done_rx, stop)
        })?;

        let decoded = send((&job_tx, &done_tx, &buf_pool));
        if decoded.is_err() {
            stop.store(true, Ordering::Release);
        }
        drop((job_tx, done_tx));
        let mut panicked = false;
        for h in pool {
            panicked |= h.join().is_err();
        }
        let written = writer
            .join()
            .map_err(|_| MediaError::Encoder("the GIF writer stopped".into()))?;
        match (decoded, written) {
            (Ok((frames, made)), Ok((sink, header, n))) => {
                if panicked || n != made {
                    Err(MediaError::Encoder("GIF frames went missing".into()))
                } else if made == 0 {
                    Err(MediaError::Unsupported("no frames to make a GIF of"))
                } else {
                    Ok(Done {
                        bytes: sink.n,
                        header,
                        frames,
                        made,
                    })
                }
            }
            (Err(MediaError::Cancelled), _) => Err(MediaError::Cancelled),
            // A writer failure (a full disk) explains a decoder that found the queue closed;
            // a writer told to stop says nothing about why.
            (_, Err(e)) if !matches!(e, MediaError::Cancelled) => Err(e),
            (Err(e), _) | (Ok(_), Err(e)) => Err(e),
        }
    })
}

/// Decodes the clip and sends the picked pictures to the quantisers (a picture shown again
/// straight to the writer, as a repeat). Returns the GIF's frame count and how many were sent.
fn decode(
    video: &mut Video,
    scaler: &mut Scaler,
    picks: &[u64],
    delays: &[u16],
    (jobs, made, buf_pool): (&SyncSender<Job>, &SyncSender<Made>, &BufferPool),
    progress: &dyn Fn(f32) -> bool,
) -> Result<(usize, usize), MediaError> {
    let stopped = || MediaError::Encoder("the GIF encoder stopped".into());
    let fps = video.fps;
    let mut pending = video.read()?;
    let mut shown: Option<Decoded> = None;
    let mut end: Ticks = pending.as_ref().map_or(0, |p| p.end);
    // The time of the picture last sent: the same picture again is a repeat.
    let mut last: Option<Ticks> = None;
    // Pictures scaled and being copied back: staging slot, order, delay.
    let mut in_flight = std::collections::VecDeque::with_capacity(RING);
    let mut submitted = 0usize;
    let mut sent = 0usize;
    let mut frames = 0usize;
    for (k, (&pick, &delay)) in picks.iter().zip(delays).enumerate() {
        let share = k as f32 / picks.len() as f32;
        if !progress(share) {
            return Err(MediaError::Cancelled);
        }
        // The frame shown at `pick`: the last stored with a number at most `pick`.
        let mut reads = 0;
        while let Some(p) = pending.take_if(|p| nearest_frame(p.time, fps) <= pick) {
            // The first seek can land far behind the pick or fail altogether.
            // Check Cancel while catching up without advancing the percentage.
            reads += 1;
            if reads == 4 {
                if !progress(share) {
                    return Err(MediaError::Cancelled);
                }
                reads = 0;
            }
            shown = Some(p);
            pending = video.read()?;
            if let Some(p) = &pending {
                end = end.max(p.end);
            }
        }
        // Past the last decoded picture's end: the clip is over.
        if pending.is_none() && pick >= frame_count(end, fps) {
            break;
        }
        let Some(picture) = shown.as_ref().or(pending.as_ref()) else {
            break;
        };
        frames = k + 1;
        if last == Some(picture.time) {
            made.send((sent, None, delay)).map_err(|_| stopped())?;
        } else {
            let slot = submitted % RING;
            scaler.submit(&picture.sample, video, slot)?;
            submitted += 1;
            last = Some(picture.time);
            in_flight.push_back((slot, sent, delay));
            // At most RING - 1 left in flight, so the next slot is free.
            while in_flight.len() >= RING {
                if let Some((slot, seq, delay)) = in_flight.pop_front() {
                    let px = scaler.collect(slot, buf_pool)?;
                    jobs.send((seq, px, delay)).map_err(|_| stopped())?;
                }
            }
        }
        sent += 1;
    }
    while let Some((slot, seq, delay)) = in_flight.pop_front() {
        let px = scaler.collect(slot, buf_pool)?;
        jobs.send((seq, px, delay)).map_err(|_| stopped())?;
    }
    Ok((frames, sent))
}

/// For an estimate, `decode` without decoding every frame. `estimate_pictures` gives the
/// GIF's frame count and the key frames for GIF frames 0, `every`, 2 `every`, …
/// Each of those is made from the key frame its picture is decoded from
/// (a seek and one decode, as the trim strip's thumbnails are), and a key frame taken again
/// is a repeat, as a picture shown by several GIF frames is in `decode`. Returns the GIF's
/// frame count and how many were sent.
#[allow(clippy::too_many_arguments)]
fn sample(
    video: &mut Video,
    scaler: &mut Scaler,
    picks: &[u64],
    delays: &[u16],
    every: usize,
    stored: &[Stored],
    (jobs, made, buf_pool): (&SyncSender<Job>, &SyncSender<Made>, &BufferPool),
    progress: &dyn Fn(f32) -> bool,
) -> Result<(usize, usize), MediaError> {
    let stopped = || MediaError::Encoder("the GIF encoder stopped".into());
    let fps = video.fps;
    let (Some(&last_pick), Some(last_stored)) = (picks.last(), stored.last()) else {
        // Nothing listed: decode it all, as the export does.
        return decode(
            video,
            scaler,
            picks,
            delays,
            (jobs, made, buf_pool),
            progress,
        );
    };
    // The GIF's frames are the picks before the end of the clip's last picture (all of them
    // when a picture comes after the last pick).
    let frames = if nearest_frame(last_stored.time, fps) > last_pick {
        picks.len()
    } else {
        let end = stored.iter().map(|p| p.end).max().unwrap_or(0);
        picks.partition_point(|&p| p < frame_count(end, fps))
    };
    // The key frame last sent: the same again is a repeat.
    let mut last: Option<Ticks> = None;
    let mut in_flight = std::collections::VecDeque::with_capacity(RING);
    let mut submitted = 0usize;
    let mut sent = 0usize;
    for k in (0..frames).step_by(every) {
        if !progress(k as f32 / frames as f32) {
            return Err(MediaError::Cancelled);
        }
        let (Some(&pick), Some(&delay)) = (picks.get(k), delays.get(k)) else {
            break;
        };
        // The picture shown at `pick` (the first one before the clip's first), and its key
        // frame.
        let shown = stored
            .partition_point(|p| nearest_frame(p.time, fps) <= pick)
            .saturating_sub(1);
        let key = stored[..=shown]
            .iter()
            .rev()
            .find(|p| p.key)
            .unwrap_or(&stored[0])
            .time;
        let picture = if last == Some(key) {
            None
        } else {
            video.seek(key);
            video.read()?
        };
        match picture {
            Some(p) => {
                let slot = submitted % RING;
                scaler.submit(&p.sample, video, slot)?;
                submitted += 1;
                last = Some(key);
                in_flight.push_back((slot, sent, delay));
                while in_flight.len() >= RING {
                    if let Some((slot, seq, delay)) = in_flight.pop_front() {
                        let px = scaler.collect(slot, buf_pool)?;
                        jobs.send((seq, px, delay)).map_err(|_| stopped())?;
                    }
                }
            }
            // The key frame sent last again (or none decoded): the picture before repeats.
            None if last.is_some() => made.send((sent, None, delay)).map_err(|_| stopped())?,
            None => return Err(MediaError::Unsupported("no frames to make a GIF of")),
        }
        sent += 1;
    }
    while let Some((slot, seq, delay)) = in_flight.pop_front() {
        let px = scaler.collect(slot, buf_pool)?;
        jobs.send((seq, px, delay)).map_err(|_| stopped())?;
    }
    Ok((frames, sent))
}

/// A picture as the file stores it.
struct Stored {
    time: Ticks,
    end: Ticks,
    /// Decoding can start at it.
    key: bool,
}

/// Only the last group of pictures needs durations. If a later key
/// already proves the requested range fits, the estimate needs just
/// the keys at or before the sampled pictures' last ticks and that key.
fn indexed_prefix(
    fps: u8,
    duration: Ticks,
    picks: &[u64],
    every: usize,
    previous: impl Fn(Ticks) -> Option<Ticks>,
) -> Option<(Vec<Stored>, Ticks)> {
    if picks.len() <= every {
        return None;
    }
    // A source without a sync table can echo any time it is asked about.
    let key_at = |at| previous(at).filter(|&key| key < at);
    let last = last_time_of(*picks.last()?, fps);
    let tail = if last < duration - 1 {
        key_at(duration - 1)
            .filter(|&t| t > last)
            .or_else(|| key_at(last))?
    } else {
        key_at(duration - 1)?
    };
    if tail <= time_of(picks[0], fps) {
        return None;
    }
    let mut keys: Vec<Stored> = Vec::new();
    for &pick in picks.iter().step_by(every) {
        let at = last_time_of(pick, fps);
        if at >= tail {
            break;
        }
        let time = key_at(at)?;
        if let Some(last) = keys.last() {
            if time < last.time {
                return None;
            }
            if time == last.time {
                continue;
            }
        }
        keys.push(Stored {
            time,
            end: time,
            key: true,
        });
    }
    Some((keys, tail))
}

/// Read the end of the last stored picture even when the container lasts
/// longer (for example, because of sound). If seeking disagrees with the
/// index, walk the original range as for a source without an index.
fn estimate_pictures(
    path: &Path,
    video: &Video,
    first: u64,
    picks: &[u64],
    every: usize,
    progress: &dyn Fn(f32) -> bool,
) -> Result<Vec<Stored>, MediaError> {
    let fps = video.fps;
    let last = picks.last().copied().unwrap_or(first);
    if let Some(duration) = video.duration
        && let Some(index) = video.key_frames()
        && let Some((mut keys, start)) =
            indexed_prefix(fps, duration, picks, every, |t| Some(index.around(t)?.0))
    {
        if nearest_frame(start, fps) > last {
            // The final indexed picture is beyond the requested range.
            // No duration is needed for it or for the earlier keys.
            keys.push(Stored {
                time: start,
                end: start,
                key: true,
            });
            return Ok(keys);
        }
        match stored_pictures(path, fps, start, last, progress) {
            Ok(tail) if tail.first().is_some_and(|p| p.key && p.time == start) => {
                keys.extend(tail);
                return Ok(keys);
            }
            Err(MediaError::Cancelled) => return Err(MediaError::Cancelled),
            _ => (),
        }
    }
    stored_pictures(path, fps, time_of(first, fps), last, progress)
}

/// The pictures of the clip at `path` from the key frame at or before `from` up to the first
/// one numbered past `last` (or the end), read without decoding them, which costs little
/// next to decoding.
fn stored_pictures(
    path: &Path,
    fps: u8,
    from: Ticks,
    last: u64,
    progress: &dyn Fn(f32) -> bool,
) -> Result<Vec<Stored>, MediaError> {
    let url = HSTRING::from(path.as_os_str());
    // SAFETY: plain Media Foundation calls on a reader this function owns.
    let reader = unsafe {
        let reader = media_file::reader(&url, None)
            .map_err(|e| MediaError::Disk(format!("{}: {e}", path.display())))?;
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(mf("SetStreamSelection"))?;
        reader
            .SetStreamSelection(VIDEO, true)
            .map_err(mf("SetStreamSelection"))?;
        reader
    };
    if from > 0 {
        seek_reader(&reader, from);
    }
    let mut stored = Vec::new();
    loop {
        if stored.len() % 64 == 0 && !progress(0.0) {
            return Err(MediaError::Cancelled);
        }
        let (mut flags, mut time) = (0u32, 0i64);
        let mut sample: Option<IMFSample> = None;
        // SAFETY: every out pointer is valid for the call.
        unsafe {
            reader.ReadSample(
                VIDEO,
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
        if let Some(sample) = sample {
            // SAFETY: plain getters on a live sample.
            let (d, key) = unsafe {
                (
                    sample.GetSampleDuration().ok().filter(|&d| d > 0),
                    sample
                        .GetUINT32(&MFSampleExtension_CleanPoint)
                        .is_ok_and(|k| k != 0),
                )
            };
            stored.push(Stored {
                time,
                end: time + d.unwrap_or(frame_duration(fps)),
                key,
            });
            if nearest_frame(time, fps) > last {
                break;
            }
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
    }
    Ok(stored)
}

/// A quantising thread: BGRA to a palette frame, LZW-compressed.
fn quantise(
    jobs: &Mutex<Receiver<Job>>,
    done: &SyncSender<Made>,
    buf_pool: &BufferPool,
    max_pool: usize,
    w: u16,
    h: u16,
    stop: &AtomicBool,
) {
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let job = match jobs.lock() {
            Ok(rx) => rx.recv(),
            Err(_) => return,
        };
        let Ok((seq, mut px, delay)) = job else {
            return;
        };
        if stop.load(Ordering::Acquire) {
            return;
        }
        let mut frame = if let Some(exact) = exact_palette_from_bgra(w, h, &px) {
            exact
        } else {
            for p in px.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
                p[3] = 255;
            }
            // `px` holds exactly w * h pixels (the scaler's output) and the speed is in 1..=30,
            // the two conditions `from_rgba_speed` checks.
            gif::Frame::from_rgba_speed(w, h, &mut px, QUANT_SPEED)
        };
        // Recycle the pixel buffer right after quantisation (before LZW) to avoid reallocating
        // and zero-filling megabytes per frame.
        if let Ok(mut pool) = buf_pool.lock()
            && pool.len() < max_pool
        {
            pool.push(px);
        }
        if stop.load(Ordering::Acquire) {
            return;
        }
        frame.make_lzw_pre_encoded();
        if done.send((seq, Some(frame), delay)).is_err() {
            return;
        }
    }
}

/// Fast exact-palette quantiser for opaque BGRA frames with at most 256 distinct RGB colours.
/// Avoids BGRA-to-RGBA swapping and `gif::Frame::from_rgba_speed`'s `BTreeSet`/`BTreeMap`
/// passes. Probes the first 4,096 pixels on the stack so frames with >256 colours bail out
/// with zero heap allocations and fall back to NeuQuant.
fn exact_palette_from_bgra(w: u16, h: u16, px: &[u8]) -> Option<gif::Frame<'static>> {
    const TABLE_SIZE: usize = 512;
    const TABLE_MASK: usize = TABLE_SIZE - 1;
    const HEAD_CAP: usize = 4096;

    let pixels = px.as_chunks::<4>().0;
    let total = usize::from(w) * usize::from(h);
    if total == 0 || pixels.len() != total {
        return None;
    }

    let mut keys = [0u32; TABLE_SIZE];
    let mut vals = [0u8; TABLE_SIZE];
    let mut palette = [0u8; 256 * 3];
    let mut palette_len = 0usize;
    let mut last_key = 0u32;
    let mut last_idx = 0u8;

    let mut lookup = |p: &[u8; 4]| -> Option<u8> {
        // Non-zero top byte distinguishes valid entries from empty (0) slots.
        let key = u32::from_le_bytes(*p) | 0xff00_0000;
        if key == last_key {
            return Some(last_idx);
        }
        let mut slot = ((key.wrapping_mul(0x9e37_79b1)) >> 23) as usize & TABLE_MASK;
        loop {
            let k = keys[slot];
            if k == key {
                let idx = vals[slot];
                last_key = key;
                last_idx = idx;
                return Some(idx);
            }
            if k == 0 {
                if palette_len == 256 {
                    return None;
                }
                let idx = palette_len as u8;
                let off = palette_len * 3;
                palette[off] = p[2];
                palette[off + 1] = p[1];
                palette[off + 2] = p[0];
                palette_len += 1;
                keys[slot] = key;
                vals[slot] = idx;
                last_key = key;
                last_idx = idx;
                return Some(idx);
            }
            slot = (slot + 1) & TABLE_MASK;
        }
    };

    let head_len = total.min(HEAD_CAP);
    let mut head = [0u8; HEAD_CAP];
    for (dst, p) in head[..head_len].iter_mut().zip(&pixels[..head_len]) {
        *dst = lookup(p)?;
    }

    let mut indices = Vec::with_capacity(total);
    indices.extend_from_slice(&head[..head_len]);
    // Solid stretches of screen content need only one lookup per block. A difference
    // in alpha alone takes the mixed path, where lookup still ignores it.
    let (groups, rest) = pixels[head_len..].as_chunks::<8>();
    for group in groups {
        if *group == [group[0]; 8] {
            indices.extend_from_slice(&[lookup(&group[0])?; 8]);
        } else {
            let mut block = [0; 8];
            for (dst, p) in block.iter_mut().zip(group) {
                *dst = lookup(p)?;
            }
            indices.extend_from_slice(&block);
        }
    }
    for p in rest {
        indices.push(lookup(p)?);
    }

    Some(gif::Frame::from_palette_pixels(
        w,
        h,
        indices,
        palette[..palette_len * 3].to_vec(),
        None,
    ))
}

/// Counts the bytes written through it.
struct Counting<W> {
    inner: W,
    n: u64,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.n += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn gif_err(e: gif::EncodingError) -> MediaError {
    match e {
        gif::EncodingError::Io(e) => MediaError::Disk(e.to_string()),
        e => MediaError::Encoder(format!("GIF: {e}")),
    }
}

/// The writing thread: the GIF header, then the frames in order. Returns the sink, the
/// header's length and the frames written.
fn write_frames<W: Write>(
    sink: W,
    w: u16,
    h: u16,
    frames: Receiver<Made>,
    stop: &AtomicBool,
) -> Result<(Counting<W>, u64, usize), MediaError> {
    let fail = |e| {
        stop.store(true, Ordering::Relaxed);
        gif_err(e)
    };
    let mut enc = gif::Encoder::new(Counting { inner: sink, n: 0 }, w, h, &[]).map_err(fail)?;
    enc.set_repeat(gif::Repeat::Infinite).map_err(fail)?;
    let header = enc.get_ref().n;
    let (mut next, mut held) = (0usize, BTreeMap::new());
    let mut previous: Option<gif::Frame<'static>> = None;
    for (seq, f, delay) in frames {
        if stop.load(Ordering::Relaxed) {
            return Err(MediaError::Cancelled);
        }
        // An in-order frame can go straight to the encoder. Hold only
        // frames whose predecessors are still being quantised.
        if seq != next {
            held.insert(seq, (f, delay));
            continue;
        }
        let mut ready = Some((f, delay));
        while let Some((f, delay)) = ready {
            let frame = match f {
                Some(f) => previous.insert(f),
                None => match previous.as_mut() {
                    Some(p) => p,
                    None => return Err(MediaError::Encoder("a GIF repeat came first".into())),
                },
            };
            frame.delay = delay;
            enc.write_lzw_pre_encoded_frame(frame).map_err(fail)?;
            next += 1;
            ready = held.remove(&next);
        }
    }
    let sink = enc.into_inner().map_err(fail)?;
    Ok((sink, header, next))
}

/// Decodes and downscales `frames` (frame indices at the clip's frame rate) from `path`
/// into opaque BGRA bitmaps of height `height` (preserving aspect ratio) on the isolated
/// D3D11 device `device` (the process's kept one, [`crate::media_device`]), completely off
/// the UI thread so trim-strip loading never creates a second `IMFMediaEngine` or contends
/// with UI Direct2D.
pub fn strip_thumbnails(
    path: &Path,
    device: &GraphicsDevice,
    frames: &[u64],
    height: u32,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<snip_geometry::Bitmap>, MediaError> {
    if frames.is_empty() {
        return Ok(Vec::new());
    }
    if cancelled() {
        return Err(MediaError::Cancelled);
    }
    let _mf = MfRuntime::start()?;
    // As for a GIF estimate, a seek usually needs just the first picture.
    // Avoid reading ahead before the next seek. A decoder can reject low
    // latency at setup or on a later read, so retry on the regular reader.
    let load = |low_latency| {
        let video = Video::open(path, device, low_latency)?;
        decode_strip(video, device, frames, height, cancelled)
    };
    match load(true) {
        Err(e) if !matches!(e, MediaError::Cancelled) && !cancelled() => load(false),
        result => result,
    }
}

fn decode_strip(
    mut video: Video,
    device: &GraphicsDevice,
    frames: &[u64],
    height: u32,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<snip_geometry::Bitmap>, MediaError> {
    let h = height.max(1);
    let w = (u64::from(h) * u64::from(video.shown.w) / u64::from(video.shown.h.max(1)))
        .clamp(1, 4096) as u32;
    let out = Size { w, h };
    let mut scaler = Scaler::new(device.device(), out)?;
    let pool = BufferPool::new(Vec::new());
    let mut result: Vec<snip_geometry::Bitmap> = Vec::with_capacity(frames.len());
    let mut in_flight = std::collections::VecDeque::with_capacity(RING);
    let mut submitted = 0usize;
    let mut last_sample: Option<Decoded> = None;
    let mut prev_submitted_time: Option<Ticks> = None;
    // When trim-strip cells are at least 1 s apart (Facet's 1 s IDR GOP), accept the decoded
    // IDR keyframe landed on by `seek(target)` directly instead of decoding 30-59 throwaway
    // P-frames per cell; short clips (< 1 s spacing) keep exact frame-by-frame decoding.
    let keyframe_snap = frames.len() >= 2
        && frames
            .windows(2)
            .all(|w| w[1] > w[0] && (w[1] - w[0]) >= u64::from(video.fps));

    let drain_one = |scaler: &mut Scaler,
                     in_flight: &mut std::collections::VecDeque<usize>,
                     result: &mut Vec<snip_geometry::Bitmap>|
     -> Result<(), MediaError> {
        if let Some(slot) = in_flight.pop_front() {
            let mut bgra = scaler.collect(slot, &pool)?;
            // `VideoProcessorBlt` to BGRA leaves alpha undefined/0 on some drivers; force
            // opaque alpha for Direct2D `D2D1_ALPHA_MODE_PREMULTIPLIED` upload.
            for px in bgra.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            result.push(snip_geometry::Bitmap { size: out, bgra });
        }
        Ok(())
    };

    for &frame_idx in frames {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        let target = crate::timeline::time_of(frame_idx, video.fps);
        let need_seek = match &last_sample {
            None => target > 0,
            // Facet encodes 1 IDR keyframe per second: seeking whenever `target` is more
            // than 1 s ahead avoids linearly decoding hundreds of 4K frames on longer clips.
            Some(s) => target < s.time || target.saturating_sub(s.end) > crate::TICKS_PER_SECOND,
        };
        if need_seek {
            video.seek(target);
            last_sample = None;
        }
        let mut chosen: Option<Decoded> = last_sample.take();
        if need_seek && keyframe_snap {
            if let Some(first_idr) = video.read()? {
                let fresh = prev_submitted_time.is_none_or(|pt| first_idr.time > pt);
                let within_gop = target.saturating_sub(first_idr.time) <= crate::TICKS_PER_SECOND;
                chosen = Some(first_idr);
                if !(fresh && within_gop) {
                    while chosen.as_ref().is_none_or(|d| d.end <= target) {
                        if cancelled() {
                            return Err(MediaError::Cancelled);
                        }
                        match video.read()? {
                            Some(d) => chosen = Some(d),
                            None => break,
                        }
                    }
                }
            }
        } else {
            while chosen.as_ref().is_none_or(|d| d.end <= target) {
                if cancelled() {
                    return Err(MediaError::Cancelled);
                }
                match video.read()? {
                    Some(d) => chosen = Some(d),
                    None => break,
                }
            }
        }
        if let Some(d) = chosen {
            let slot = submitted % RING;
            scaler.submit(&d.sample, &video, slot)?;
            submitted += 1;
            prev_submitted_time = Some(d.time);
            in_flight.push_back(slot);
            while in_flight.len() >= RING {
                drain_one(&mut scaler, &mut in_flight, &mut result)?;
            }
            last_sample = Some(d);
        } else {
            while !in_flight.is_empty() {
                drain_one(&mut scaler, &mut in_flight, &mut result)?;
            }
            if let Some(prev) = result.last() {
                result.push(prev.clone());
            } else {
                return Err(MediaError::Unsupported("clip has no decodable frames"));
            }
        }
    }
    while !in_flight.is_empty() {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        drain_one(&mut scaler, &mut in_flight, &mut result)?;
    }
    Ok(result)
}

/// Moves `reader` to the key frame at or before `t`; on failure it reads on from where it is.
fn seek_reader(reader: &IMFSourceReader, t: Ticks) {
    let mut at = PROPVARIANT::default();
    // SAFETY: sets the tag and its matching member of a zeroed PROPVARIANT; the reader is
    // live and the value outlives the call.
    let r = unsafe {
        let v = &mut *at.Anonymous.Anonymous;
        v.vt = VT_I8;
        v.Anonymous.hVal = t;
        reader.SetCurrentPosition(&GUID::zeroed(), &at)
    };
    if let Err(e) = r {
        tracing::warn!("GIF: seek failed ({e}); decoding from the start");
    }
}

/// A decoded picture.
struct Decoded {
    sample: IMFSample,
    time: Ticks,
    end: Ticks,
}

/// The clip's video stream, decoded to NV12 (on the graphics card when it can).
struct Video {
    reader: IMFSourceReader,
    fps: u8,
    /// The picture's shown size (the decoder's buffer may be larger).
    shown: Size,
    /// The decoded buffer's size and row pitch, for pictures in system memory.
    full: Size,
    stride: Option<i32>,
    duration: Option<Ticks>,
}

impl Video {
    /// The clip at `path`, decoded on `device`; with `low_latency` each picture comes out
    /// of the decoder as soon as it is decoded (no frames held back), for decoding that
    /// seeks often.
    fn open(path: &Path, device: &GraphicsDevice, low_latency: bool) -> Result<Video, MediaError> {
        let url = HSTRING::from(path.as_os_str());
        let a = attributes(3)?;
        // SAFETY: plain Media Foundation calls on objects this function owns; the device
        // manager outlives the reader (the caller keeps `device` for the whole export).
        unsafe {
            a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, device.manager())
                .map_err(mf("MF_SOURCE_READER_D3D_MANAGER"))?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .map_err(mf("MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS"))?;
            if low_latency {
                a.SetUINT32(&MF_LOW_LATENCY, 1)
                    .map_err(mf("MF_LOW_LATENCY"))?;
            }
            let reader = media_file::reader(&url, Some(&a))
                .map_err(|e| MediaError::Disk(format!("{}: {e}", path.display())))?;
            reader
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .map_err(mf("SetStreamSelection"))?;
            reader
                .SetStreamSelection(VIDEO, true)
                .map_err(mf("SetStreamSelection"))?;
            let native = reader
                .GetNativeMediaType(VIDEO, 0)
                .map_err(mf("GetNativeMediaType"))?;
            let (_, shown, _) = picture_layout(&native)?;
            let fps = native
                .GetUINT64(&MF_MT_FRAME_RATE)
                .ok()
                .and_then(|r| fps_from_ratio((r >> 32) as u32, r as u32))
                .unwrap_or(FALLBACK_FPS);
            let t = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(mf("type"))?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(mf("type"))?;
            reader
                .SetCurrentMediaType(VIDEO, None, &t)
                .map_err(mf("SetCurrentMediaType NV12"))?;
            let current = reader
                .GetCurrentMediaType(VIDEO)
                .map_err(mf("GetCurrentMediaType"))?;
            let (full, _, stride) = picture_layout(&current)?;
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|v| u64::try_from(&v).ok())
                .and_then(|d| Ticks::try_from(d).ok())
                .filter(|&d| d > 0);
            if shown.w < 2 || shown.h < 2 {
                return Err(MediaError::Unsupported("empty video"));
            }
            Ok(Video {
                reader,
                fps,
                shown,
                full,
                stride,
                duration,
            })
        }
    }

    fn key_frames(&self) -> Option<KeyFrames> {
        // SAFETY: query the compressed type on the reader's selected stream.
        let native = unsafe { self.reader.GetNativeMediaType(VIDEO, 0).ok()? };
        // SAFETY: plain attribute query on a live type.
        if unsafe { native.GetGUID(&MF_MT_SUBTYPE).ok()? } != MFVideoFormat_H264 {
            return None;
        }
        KeyFrames::for_reader(&self.reader)
    }

    /// Moves to the key frame at or before `t`. On failure decoding goes on from the start
    /// (slower, same result).
    fn seek(&mut self, t: Ticks) {
        seek_reader(&self.reader, t);
    }

    /// The next picture; `None` at the end.
    fn read(&mut self) -> Result<Option<Decoded>, MediaError> {
        loop {
            let (mut flags, mut time) = (0u32, 0i64);
            let mut sample = None;
            // SAFETY: every out pointer is valid for the call.
            unsafe {
                self.reader.ReadSample(
                    VIDEO,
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
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                // SAFETY: plain getter on a live reader.
                let t = unsafe { self.reader.GetCurrentMediaType(VIDEO) }
                    .map_err(mf("GetCurrentMediaType"))?;
                (self.full, _, self.stride) = picture_layout(&t)?;
            }
            if let Some(sample) = sample {
                // SAFETY: plain getter on a live sample.
                let d = unsafe { sample.GetSampleDuration() }
                    .ok()
                    .filter(|&d| d > 0)
                    .unwrap_or(frame_duration(self.fps));
                return Ok(Some(Decoded {
                    sample,
                    time,
                    end: time + d,
                }));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
        }
    }
}

/// The D3D11 video processor: a decoded NV12 picture (BT.709 limited range) to BGRA at the
/// GIF's size, read back.
struct Scaler {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext1,
    out: Size,
    target: ID3D11Texture2D,
    staging: Vec<ID3D11Texture2D>,
    /// For the input size: enumerator, processor, the target's output view.
    processor: Option<(
        Size,
        ID3D11VideoProcessorEnumerator,
        ID3D11VideoProcessor,
        ID3D11VideoProcessorOutputView,
    )>,
    views: Vec<(ID3D11Texture2D, u32, ID3D11VideoProcessorInputView)>,
    /// Last source rect bound on `processor`, avoiding redundant COM calls per frame.
    last_source_rect: Option<RECT>,
    /// An NV12 texture for pictures the decoder left in system memory.
    upload: Option<(Size, ID3D11Texture2D)>,
}

fn texture(
    device: &ID3D11Device,
    size: Size,
    format: DXGI_FORMAT,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D, MediaError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.w,
        Height: size.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut t = None;
    // SAFETY: `desc` is valid; no initial data; the out pointer is valid.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }
        .map_err(|e| dev_err("CreateTexture2D", &e))?;
    t.ok_or(MediaError::Unsupported("no texture"))
}

impl Scaler {
    fn new(device: &ID3D11Device, out: Size) -> Result<Scaler, MediaError> {
        let vdev: ID3D11VideoDevice = device
            .cast()
            .map_err(|e| dev_err("ID3D11VideoDevice", &e))?;
        // SAFETY: plain getter on a live device.
        let ctx = unsafe { device.GetImmediateContext() }.map_err(|e| dev_err("context", &e))?;
        let vctx: ID3D11VideoContext1 =
            ctx.cast().map_err(|e| dev_err("ID3D11VideoContext1", &e))?;
        let bgra = DXGI_FORMAT_B8G8R8A8_UNORM;
        Ok(Scaler {
            device: device.clone(),
            target: texture(
                device,
                out,
                bgra,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_RENDER_TARGET.0 as u32,
                0,
            )?,
            staging: (0..RING)
                .map(|_| {
                    texture(
                        device,
                        out,
                        bgra,
                        D3D11_USAGE_STAGING,
                        0,
                        D3D11_CPU_ACCESS_READ.0 as u32,
                    )
                })
                .collect::<Result<_, _>>()?,
            ctx,
            vdev,
            vctx,
            out,
            processor: None,
            views: Vec::new(),
            last_source_rect: None,
            upload: None,
        })
    }

    /// The processor for NV12 inputs of `size`, made again when the size changes.
    fn processor(
        &mut self,
        size: Size,
    ) -> Result<
        (
            ID3D11VideoProcessorEnumerator,
            ID3D11VideoProcessor,
            ID3D11VideoProcessorOutputView,
        ),
        MediaError,
    > {
        if let Some((s, e, p, o)) = &self.processor
            && *s == size
        {
            return Ok((e.clone(), p.clone(), o.clone()));
        }
        self.views.clear();
        self.last_source_rect = None;
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: size.w,
            InputHeight: size.h,
            OutputFrameRate: rate,
            OutputWidth: self.out.w,
            OutputHeight: self.out.h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
        };
        let full = RECT {
            left: 0,
            top: 0,
            right: self.out.w as i32,
            bottom: self.out.h as i32,
        };
        let ov = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        // SAFETY: `desc`, `ov` and the rectangle outlive the calls; the out pointer is valid;
        // the processor and target are live.
        let (e, p, o) = unsafe {
            let e = self
                .vdev
                .CreateVideoProcessorEnumerator(&desc)
                .map_err(|e| dev_err("CreateVideoProcessorEnumerator", &e))?;
            let p = self
                .vdev
                .CreateVideoProcessor(&e, 0)
                .map_err(|e| dev_err("CreateVideoProcessor", &e))?;
            let mut o = None;
            self.vdev
                .CreateVideoProcessorOutputView(&self.target, &e, &ov, Some(&mut o))
                .map_err(|e| dev_err("CreateVideoProcessorOutputView", &e))?;
            let o = o.ok_or(MediaError::Unsupported("no output view"))?;
            let v = &self.vctx;
            v.VideoProcessorSetStreamFrameFormat(&p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            v.VideoProcessorSetStreamAutoProcessingMode(&p, 0, false);
            v.VideoProcessorSetStreamColorSpace1(
                &p,
                0,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            v.VideoProcessorSetOutputColorSpace1(&p, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            v.VideoProcessorSetStreamDestRect(&p, 0, true, Some(&full));
            v.VideoProcessorSetOutputTargetRect(&p, true, Some(&full));
            (e, p, o)
        };
        self.processor = Some((size, e.clone(), p.clone(), o.clone()));
        Ok((e, p, o))
    }

    /// Scales the decoded `sample` to the GIF's size and starts copying it into staging
    /// texture `slot`; `collect(slot)` reads it.
    fn submit(&mut self, sample: &IMFSample, video: &Video, slot: usize) -> Result<(), MediaError> {
        let (input, slice) = match gpu_surface(sample) {
            Some(s) => s,
            None => (self.upload_nv12(sample, video)?, 0),
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the out pointer is valid.
        unsafe { input.GetDesc(&mut desc) };
        let (e, p, output) = self.processor(Size {
            w: desc.Width,
            h: desc.Height,
        })?;
        let view = match self
            .views
            .iter()
            .find(|(t, s, _)| *t == input && *s == slice)
        {
            Some((_, _, v)) => v.clone(),
            None => {
                let vd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV {
                            MipSlice: 0,
                            ArraySlice: slice,
                        },
                    },
                };
                let mut v = None;
                // SAFETY: `vd` and the out pointer are valid; `e` made the processor.
                unsafe {
                    self.vdev
                        .CreateVideoProcessorInputView(&input, &e, &vd, Some(&mut v))
                }
                .map_err(|e| dev_err("CreateVideoProcessorInputView", &e))?;
                let v = v.ok_or(MediaError::Unsupported("no input view"))?;
                if self.views.len() >= VIEW_CACHE {
                    self.views.clear();
                }
                // The cache holds the texture too, so its address cannot be reused meanwhile.
                self.views.push((input.clone(), slice, v.clone()));
                v
            }
        };
        let part = RECT {
            left: 0,
            top: 0,
            right: video.shown.w.min(desc.Width) as i32,
            bottom: video.shown.h.min(desc.Height) as i32,
        };
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(view)),
            ..Default::default()
        };
        // SAFETY: the processor, views, rectangle and stream are live for the calls.
        let r = unsafe {
            if self.last_source_rect != Some(part) {
                self.vctx
                    .VideoProcessorSetStreamSourceRect(&p, 0, true, Some(&part));
                self.last_source_rect = Some(part);
            }
            self.vctx
                .VideoProcessorBlt(&p, &output, 0, std::slice::from_ref(&stream))
        };
        // SAFETY: `pInputSurface` was set above and is dropped once.
        unsafe { std::mem::ManuallyDrop::drop(&mut stream.pInputSurface) };
        r.map_err(|e| dev_err("VideoProcessorBlt", &e))?;
        let staging = self
            .staging
            .get(slot)
            .ok_or(MediaError::Unsupported("no staging slot"))?;
        // SAFETY: both textures are live and alike (BGRA at `out`).
        unsafe { self.ctx.CopyResource(staging, &self.target) };
        Ok(())
    }

    /// The picture `submit` put in staging texture `slot`, as BGRA rows of `out.w * 4` bytes
    /// (waits for the graphics card if the copy is not done yet).
    fn collect(&mut self, slot: usize, buf_pool: &BufferPool) -> Result<Vec<u8>, MediaError> {
        let staging = self
            .staging
            .get(slot)
            .ok_or(MediaError::Unsupported("no staging slot"))?;
        let row = self.out.w as usize * 4;
        let needed = row * self.out.h as usize;
        let mut out = buf_pool
            .lock()
            .ok()
            .and_then(|mut p| p.pop())
            .filter(|b| b.len() == needed)
            .unwrap_or_else(|| vec![0u8; needed]);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture is live, `out` sized; while mapped, each of the `out.h`
        // rows read lies within the mapping (`RowPitch` apart, `row` bytes each, row <= pitch).
        unsafe {
            self.ctx
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .map_err(|e| dev_err("Map", &e))?;
            let pitch = m.RowPitch as usize;
            let ok = !m.pData.is_null() && pitch >= row;
            if ok {
                if pitch == row {
                    std::ptr::copy_nonoverlapping(m.pData.cast::<u8>(), out.as_mut_ptr(), needed);
                } else {
                    for (y, dst) in out.chunks_exact_mut(row).enumerate() {
                        let src = m.pData.cast::<u8>().add(y * pitch);
                        std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), row);
                    }
                }
            }
            self.ctx.Unmap(staging, 0);
            if !ok {
                return Err(MediaError::Unsupported("staging rows too short"));
            }
        }
        Ok(out)
    }

    /// A system-memory NV12 picture (software decoding) copied into an NV12 texture.
    fn upload_nv12(
        &mut self,
        sample: &IMFSample,
        video: &Video,
    ) -> Result<ID3D11Texture2D, MediaError> {
        let full = video.full;
        let tex = match &self.upload {
            Some((s, t)) if *s == full => t.clone(),
            _ => {
                let t = texture(
                    &self.device,
                    full,
                    DXGI_FORMAT_NV12,
                    D3D11_USAGE_DEFAULT,
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                    0,
                )?;
                self.upload = Some((full, t.clone()));
                t
            }
        };
        let needed = |pitch: usize| pitch * full.h as usize * 3 / 2;
        // SAFETY: the buffer stays locked while D3D copies from it; the copy reads the luma
        // rows then the chroma rows (half as many), `pitch` apart, from `p`, which is what an
        // NV12 buffer of `full` holds; `len` is the bytes the lock gave from `p` on, and a
        // buffer shorter than the copy is refused before it.
        unsafe {
            let buf = sample
                .ConvertToContiguousBuffer()
                .map_err(mf("ConvertToContiguousBuffer"))?;
            let two_d = buf.cast::<IMF2DBuffer2>().ok();
            let (mut p, pitch, len);
            match &two_d {
                Some(b) => {
                    let (mut first, mut start, mut total) =
                        (std::ptr::null_mut::<u8>(), std::ptr::null_mut::<u8>(), 0u32);
                    let mut row_pitch = 0i32;
                    b.Lock2DSize(
                        MF2DBuffer_LockFlags_Read,
                        &mut first,
                        &mut row_pitch,
                        &mut start,
                        &mut total,
                    )
                    .map_err(mf("Lock2DSize"))?;
                    p = first;
                    pitch = row_pitch;
                    // Bytes from the first row to the buffer's end (0 if it lies outside).
                    let before = (first as usize).wrapping_sub(start as usize);
                    len = (total as usize).saturating_sub(before);
                }
                None => {
                    let mut total = 0u32;
                    p = std::ptr::null_mut::<u8>();
                    buf.Lock(&mut p, None, Some(&mut total))
                        .map_err(mf("Lock"))?;
                    len = total as usize;
                    pitch = video.stride.unwrap_or(full.w as i32);
                }
            }
            let ok = !p.is_null()
                && pitch > 0
                && (pitch as usize) >= full.w as usize
                && len >= needed(pitch as usize);
            if ok {
                self.ctx
                    .UpdateSubresource(&tex, 0, None, p.cast(), pitch as u32, 0);
            }
            match &two_d {
                Some(b) => b.Unlock2D().map_err(mf("Unlock2D"))?,
                None => buf.Unlock().map_err(mf("Unlock"))?,
            }
            if !ok {
                return Err(MediaError::Unsupported("unexpected NV12 buffer"));
            }
        }
        Ok(tex)
    }
}

/// The texture and array slice behind a decoder's GPU sample; `None` for one in system
/// memory.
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn refusing_a_gif_worker_leaves_no_temporary_or_partial_export() {
        let dir = std::env::temp_dir().join(format!("gif-workers-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dst = dir.join("existing.gif");
        std::fs::write(&dst, b"existing").unwrap();
        // Refuse the first or a later quantiser, then the writer.
        for started in 0..=3 {
            crate::clip_worker::REFUSE_AFTER.set(Some(started));
            let result = place_gif(crate::Destination::checked(&dst).unwrap(), |mut file| {
                with_workers(3, 1, 1, &mut file, |_| panic!("decoder started")).map(|_| ())
            });
            assert!(matches!(result, Err(MediaError::Encoder(_))));
            assert_eq!(std::fs::read(&dst).unwrap(), b"existing");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_file(dst).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn cancellation_before_or_during_gif_setup_prevents_the_next_step() {
        let cancelled = std::cell::Cell::new(true);
        let progress = |_| !cancelled.get();
        let skipped = prepare::<()>(&progress, || panic!("started a cancelled retry"));
        assert!(matches!(skipped, Err(MediaError::Cancelled)));

        cancelled.set(false);
        let late = prepare(&progress, || {
            cancelled.set(true);
            Ok(())
        });
        assert!(matches!(late, Err(MediaError::Cancelled)));

        cancelled.set(false);
        assert_eq!(prepare(&progress, || Ok(42)).unwrap(), 42);
    }

    #[test]
    fn an_estimate_looks_up_late_keys_and_reads_the_last_group() {
        let at = |n| time_of(n, 60);
        let keys = [0, at(60) + 1, at(120), at(180) + 1];
        let picks = [0, 15, 30, 45, 60, 90, 120, 150, 180, 230];
        let (prefix, tail) = indexed_prefix(60, at(210), &picks, 2, |t| {
            assert!(t < at(210));
            keys.iter().copied().rev().find(|&k| k <= t)
        })
        .unwrap();
        assert_eq!(tail, keys[3]);
        assert!(prefix.iter().all(|p| p.key && p.end <= tail));
        assert_eq!(prefix.iter().map(|p| p.time).collect::<Vec<_>>(), keys[..3]);
    }

    #[test]
    fn a_later_key_proves_a_selection_inside_one_group_is_complete() {
        let picks = [63, 70, 77, 84, 91];
        let first = time_of(60, 60) + 1;
        let after = last_time_of(91, 60) + 1;
        let duration = time_of(150, 60);
        let index = |t| Some(if t < after { first } else { after });
        let (prefix, tail) = indexed_prefix(60, duration, &picks, 2, index).unwrap();
        assert_eq!(prefix.len(), 1);
        assert_eq!(prefix[0].time, first);
        assert_eq!(tail, after);
        assert_eq!(nearest_frame(tail, 60), 92);

        // The same duration with only sound beyond the selection proves nothing.
        assert!(indexed_prefix(60, duration, &picks, 2, |_| Some(first)).is_none());
    }

    #[test]
    fn an_unusable_gif_index_leaves_the_original_scan_in_place() {
        fn unusable(key: impl Fn(Ticks) -> Option<Ticks>) -> bool {
            indexed_prefix(60, time_of(240, 60), &[60, 90, 120, 150], 1, key).is_none()
        }
        assert!(unusable(Some));
        assert!(unusable(|_| None));
        assert!(unusable(|_| Some(time_of(60, 60))));
        assert!(unusable(|t| match nearest_frame(t, 60) {
            60 => Some(time_of(60, 60)),
            90 => Some(0),
            _ => Some(time_of(120, 60)),
        }));
    }

    #[test]
    fn windows_review_gif_preserves_a_late_arrival() -> std::io::Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("gif-late-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let to = dir.join("late.gif");
        let saved = place_gif(crate::Destination::checked(&to)?, |mut out| {
            out.write_all(b"new").unwrap();
            std::fs::write(&to, b"later").unwrap();
            Ok(())
        });
        let result = std::fs::read(&to)?;
        std::fs::remove_file(to)?;
        std::fs::remove_dir(dir)?;
        assert!(saved.is_err());
        assert_eq!(result, b"later");
        Ok(())
    }

    #[test]
    fn occupied_gif_temporaries_survive_an_export() -> std::io::Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("gif-collision-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        for name in ["clip.gif".to_owned(), format!("{}.gif", "v".repeat(70))] {
            let to = dir.join(name);
            let sample = temporary_path(&to);
            let text = sample.to_string_lossy();
            let (prefix, tail) = text
                .trim_end_matches(".facet-tmp")
                .rsplit_once('-')
                .unwrap();
            let n = tail.parse::<u32>().unwrap();
            let occupied = format!("{prefix}-{}.facet-tmp", n + 1);
            std::fs::write(&occupied, b"someone else")?;
            std::fs::write(&to, b"original")?;
            let result = place_gif(crate::Destination::checked(&to)?, |mut file| {
                file.write_all(b"partial").unwrap();
                Err(MediaError::Cancelled)
            });
            assert!(matches!(result, Err(MediaError::Cancelled)));
            assert_eq!(std::fs::read(&to)?, b"original");
            assert_eq!(std::fs::read(occupied)?, b"someone else");
        }
        std::fs::remove_dir_all(dir)
    }

    fn kept() -> bool {
        KEPT.lock().unwrap().kept.is_some()
    }

    /// A run that ends after the panel let the device go (its estimate cancelled too late)
    /// keeps nothing; a run started after the release keeps its device again.
    #[test]
    #[ignore = "media: makes a graphics device"]
    fn a_release_wins_over_a_late_keep() {
        release_gif_device();
        let opening = KeptDevice::take_with(|| {
            // The panel closes while the worker is making its first device.
            release_gif_device();
            Kept::new()
        })
        .unwrap();
        opening.keep();
        assert!(!kept(), "the closed panel retained a newly created device");
        let running = KeptDevice::take().unwrap();
        release_gif_device();
        running.keep();
        assert!(!kept());
        let next = KeptDevice::take().unwrap();
        assert!(!next.reused);
        next.keep();
        assert!(kept());
        let again = KeptDevice::take().unwrap();
        assert!(again.reused);
        let generation = again.generation;
        release_gif_device();
        again.keep();
        assert!(!kept());
        KeptDevice::replacement(generation).unwrap().keep();
        assert!(!kept(), "a retry brought back the closed panel's device");
    }

    #[test]
    fn direct_and_queued_gif_frames_keep_the_same_bytes_and_delays() {
        let encode = |order: [usize; 6]| {
            let (tx, rx) = sync_channel(order.len());
            for n in order {
                let frame = (n % 3 != 1).then(|| {
                    let mut f = exact_palette_from_bgra(1, 1, &[7, n as u8, 41, 255]).unwrap();
                    f.make_lzw_pre_encoded();
                    f
                });
                tx.send((n, frame, 4 + n as u16)).unwrap();
            }
            drop(tx);
            let stop = AtomicBool::new(false);
            let (gif, _, count) = write_frames(Vec::new(), 1, 1, rx, &stop).unwrap();
            assert_eq!(count, 6);
            gif.inner
        };
        let ordered = encode([0, 1, 2, 3, 4, 5]);
        assert_eq!(encode([1, 2, 0, 3, 5, 4]), ordered);
        assert_eq!(encode([5, 4, 3, 2, 1, 0]), ordered);
    }

    #[test]
    fn a_full_gif_output_stops_the_workers_and_returns_the_write_error() {
        let (tx, rx) = sync_channel(0);
        drop(tx);
        let stop = AtomicBool::new(false);
        let mut bytes = [0; 16];
        let mut short = bytes.as_mut_slice();
        let output: &mut (dyn Write + Send) = &mut short;
        assert!(matches!(
            write_frames(output, 2, 1, rx, &stop),
            Err(MediaError::Disk(_))
        ));
        assert!(stop.load(Ordering::Relaxed));
        assert_eq!(&bytes[..3], b"GIF");
    }

    #[test]
    fn counting_a_sample_matches_the_encoded_gif_including_repeats_and_trailer() {
        let frames = || {
            let (tx, rx) = sync_channel(2);
            let mut frame = exact_palette_from_bgra(2, 1, &[0, 0, 0, 255, 0, 0, 255, 255]).unwrap();
            frame.make_lzw_pre_encoded();
            tx.send((1, None, 5)).unwrap();
            tx.send((0, Some(frame), 4)).unwrap();
            rx
        };
        let stop = AtomicBool::new(false);
        let (gif, header, count) = write_frames(Vec::new(), 2, 1, frames(), &stop).unwrap();
        let (sample, sample_header, written) = write_frames(sink(), 2, 1, frames(), &stop).unwrap();
        assert_eq!(count, 2);
        assert_eq!(gif.inner.last(), Some(&b';'));
        assert_eq!(
            (sample.n, sample_header, written),
            (gif.inner.len() as u64, header, count)
        );
    }

    #[test]
    fn exact_palette_keeps_first_seen_order_across_solid_and_mixed_blocks() {
        // Cross the stack probe, every block tail and the 256-colour boundary.
        for n in 4095..=4112 {
            let mut bgra = Vec::new();
            let mut expected = Vec::new();
            let mut palette = Vec::new();
            for i in 0..n {
                let c = match i {
                    0..256 => i as u8,
                    4096..4104 => 23,
                    _ => (i * 43) as u8,
                };
                let alpha = if i < 4096 { 0 } else { 255 };
                bgra.extend_from_slice(&[c, 7, !c, alpha]);
                expected.push(c);
                if i < 256 {
                    palette.extend_from_slice(&[!c, 7, c]);
                }
            }
            // An even count as a picture of two rows.
            let (w, h) = if n % 2 == 0 { (n / 2, 2) } else { (n, 1) };
            let frame = exact_palette_from_bgra(w as u16, h, &bgra).unwrap();
            assert_eq!((usize::from(frame.width), frame.height), (w, h));
            assert_eq!(frame.transparent, None);
            assert_eq!(frame.buffer.as_ref(), expected);
            assert_eq!(frame.palette.unwrap(), palette);
            bgra[(n - 1) * 4 + 1] = 8;
            assert!(exact_palette_from_bgra(w as u16, h, &bgra).is_none());
        }
    }

    #[test]
    fn quantise_skips_queued_frames_immediately_when_stop_is_set() {
        let (job_tx, job_rx) = sync_channel(2);
        let (done_tx, done_rx) = sync_channel(2);
        job_tx.send((0, vec![255; 16], 4)).unwrap();
        job_tx.send((1, vec![128; 16], 4)).unwrap();
        drop(job_tx);

        let jobs = Mutex::new(job_rx);
        let buf_pool = Mutex::new(Vec::new());
        let stop = AtomicBool::new(true);
        quantise(&jobs, &done_tx, &buf_pool, 2, 2, 2, &stop);
        drop(done_tx);

        assert!(
            done_rx.try_recv().is_err(),
            "quantise must not process queued frames once stop is set"
        );
    }
}
