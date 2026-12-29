//! The video writer: BGRA frames from the source are turned into NV12 on the graphics card
//! (D3D11 video processor), encoded as H.264 (hardware encoder, else Windows' software one)
//! with an AAC sound track, into a fragmented MP4 that still plays after a crash.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::path::Path;

use snip_geometry::Size;
use snip_geometry::video::{even_size, uses_hardware_encoder};
use windows::Win32::Foundation::{
    E_NOTIMPL, ERROR_ACCESS_DENIED, ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_CRC,
    ERROR_DEV_NOT_EXIST, ERROR_DEVICE_NOT_CONNECTED, ERROR_DISK_FULL, ERROR_FILE_NOT_FOUND,
    ERROR_HANDLE_DISK_FULL, ERROR_IO_DEVICE, ERROR_LOCK_VIOLATION, ERROR_NETNAME_DELETED,
    ERROR_NETWORK_ACCESS_DENIED, ERROR_NETWORK_BUSY, ERROR_NETWORK_UNREACHABLE, ERROR_NOT_READY,
    ERROR_PATH_NOT_FOUND, ERROR_READ_FAULT, ERROR_SHARING_VIOLATION, ERROR_UNEXP_NET_ERR,
    ERROR_WRITE_FAULT, ERROR_WRITE_PROTECT, HGLOBAL, RECT, STG_E_ACCESSDENIED,
    STG_E_DISKISWRITEPROTECTED, STG_E_FILENOTFOUND, STG_E_LOCKVIOLATION, STG_E_MEDIUMFULL,
    STG_E_PATHNOTFOUND, STG_E_READFAULT, STG_E_SHAREVIOLATION, STG_E_WRITEFAULT,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVLowLatencyMode,
    IMF2DBuffer, IMFAttributes, IMFByteStream, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFMediaType, IMFSample, IMFSinkWriter, IMFSinkWriterEx, IMFTransform,
    IMFVideoSampleAllocatorEx, MF_E_NET_WRITE, MF_E_SAMPLEALLOCATOR_EMPTY,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SA_D3D11_BINDFLAGS, MF_SINK_WRITER_D3D_MANAGER, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_SINK_WRITER_STATISTICS, MF_TRANSCODE_CONTAINERTYPE, MF_VERSION, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFCreateAttributes, MFCreateMFByteStreamOnStream, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFCreateVideoSampleAllocatorEx, MFMediaType_Audio, MFMediaType_Video, MFNominalRange_16_235,
    MFSTARTUP_FULL, MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_HARDWARE_URL_Attribute, MFTranscodeContainerType_FMPEG4, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{GUID, HRESULT, Interface, PCWSTR};

use crate::deferred::Deferred;
use crate::media_file;
use crate::timeline::{TICKS_PER_SECOND, Ticks, bitrate_bps, frame_duration, nearest_frame};
use crate::{GraphicsDevice, MediaError, SourceFrame};

/// How frames are placed in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameTiming {
    /// Each frame at its own media time, at most `fps` frames a second (a still screen costs
    /// the encoder almost nothing).
    Real,
    /// Every frame slot filled, the last frame repeated into empty slots.
    Fixed,
}

/// The frame timing every recording uses (whether a player needs
/// `Fixed` is still open).
pub const FRAME_TIMING: FrameTiming = FrameTiming::Real;

/// Sound rate of the track and of [`VideoWriter::write_audio`]'s samples.
pub const AUDIO_RATE: u32 = 48_000;
/// Channels of the track (interleaved in `write_audio`).
pub const AUDIO_CHANNELS: u32 = 2;
/// AAC at 192 kbit/s.
const AAC_BYTES_PER_SECOND: u32 = 192_000 / 8;
/// GPU frames in flight to the hardware encoder (one is held back as the pending frame).
const GPU_SAMPLES: u32 = 10;
/// Frames queued to the software encoder (in low-latency mode) before new ones are dropped.
const CPU_QUEUE: u64 = 8;
/// Read-back buffers the software encoder's frames reuse: those in the encoder, the frame
/// waiting for its duration and the one being filled.
const CPU_BUFFERS: usize = CPU_QUEUE as usize + 2;
/// Sound samples [`VideoWriter::write_audio`] keeps for reuse. The writer lets each go
/// before the next block: 10 s of 40 ms blocks took 1 (hardware) or 2 (software) samples,
/// 2026-12-18.
const AUDIO_SAMPLES: usize = 4;
/// Longest block of silence `finish` writes at once.
const SILENCE_BLOCK: usize = AUDIO_RATE as usize;

/// Interleaved float samples to signed little-endian PCM. The baseline x64 build
/// otherwise calls rintf for every sample (96,000 times a second for stereo).
fn write_pcm(samples: &[f32], out: &mut [u8]) {
    // In [2^23, 2^24) adjacent f32 values are one apart. Adding the midpoint
    // keeps every clamped sample in that interval and rounds ties to even.
    // Its bits (0x4b40_0000) end in 16 zeros, so the low half gives the signed
    // offset directly. As with a float-to-integer cast, NaN gives silence.
    const BIAS: f32 = 12_582_912.0;
    for (o, &v) in out.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
        let scaled = v.clamp(-1.0, 1.0) * 32767.0;
        let s = if v.is_nan() {
            0
        } else {
            (scaled + BIAS).to_bits() as i16
        };
        *o = s.to_le_bytes();
    }
}

/// Which encoder a writer uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderKind {
    /// The graphics card's H.264 encoder.
    Hardware,
    /// Windows' software H.264 encoder (frames read back from the graphics card).
    Software,
}

/// Media Foundation started on this thread's behalf; shut down (reference-counted) on drop.
/// Also sets up COM (multithreaded) once per thread and never undoes it, so the writer, the
/// remux and `inspect` run on worker threads only, never on a UI (single-threaded COM) thread.
pub(crate) struct MfRuntime(());

impl MfRuntime {
    pub(crate) fn start() -> Result<MfRuntime, MediaError> {
        thread_local! { static COM: Cell<bool> = const { Cell::new(false) }; }
        COM.with(|c| {
            if !c.get() {
                // SAFETY: no reserved pointer. A thread already in another apartment
                // (RPC_E_CHANGED_MODE) keeps it; Media Foundation works there too.
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                c.set(true);
            }
        });
        // SAFETY: plain call; matched by `MFShutdown` in `drop`.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| {
            // "Media Foundation is not implemented on the system": the media components
            // are not present (MFStartup's documentation, KB2703761).
            if e.code() == E_NOTIMPL {
                MediaError::NoMediaFeatures
            } else {
                mf("MFStartup")(e)
            }
        })?;
        Ok(MfRuntime(()))
    }
}

impl Drop for MfRuntime {
    fn drop(&mut self) {
        // SAFETY: matches the successful `MFStartup` of `start`.
        let _ = unsafe { MFShutdown() };
    }
}

const DISK_FULL_CODES: &[HRESULT] = &[
    ERROR_DISK_FULL.to_hresult(),
    ERROR_HANDLE_DISK_FULL.to_hresult(),
    STG_E_MEDIUMFULL,
];

const DISK_IO_CODES: &[HRESULT] = &[
    ERROR_FILE_NOT_FOUND.to_hresult(),
    ERROR_PATH_NOT_FOUND.to_hresult(),
    // Also matches E_ACCESSDENIED (0x80070005).
    ERROR_ACCESS_DENIED.to_hresult(),
    ERROR_WRITE_PROTECT.to_hresult(),
    ERROR_NOT_READY.to_hresult(),
    ERROR_CRC.to_hresult(),
    ERROR_WRITE_FAULT.to_hresult(),
    ERROR_READ_FAULT.to_hresult(),
    ERROR_SHARING_VIOLATION.to_hresult(),
    ERROR_LOCK_VIOLATION.to_hresult(),
    ERROR_BAD_NETPATH.to_hresult(),
    ERROR_NETWORK_BUSY.to_hresult(),
    ERROR_DEV_NOT_EXIST.to_hresult(),
    ERROR_UNEXP_NET_ERR.to_hresult(),
    ERROR_NETNAME_DELETED.to_hresult(),
    ERROR_NETWORK_ACCESS_DENIED.to_hresult(),
    ERROR_BAD_NET_NAME.to_hresult(),
    ERROR_IO_DEVICE.to_hresult(),
    ERROR_DEVICE_NOT_CONNECTED.to_hresult(),
    ERROR_NETWORK_UNREACHABLE.to_hresult(),
    STG_E_FILENOTFOUND,
    STG_E_PATHNOTFOUND,
    STG_E_ACCESSDENIED,
    STG_E_DISKISWRITEPROTECTED,
    STG_E_WRITEFAULT,
    STG_E_READFAULT,
    STG_E_SHAREVIOLATION,
    STG_E_LOCKVIOLATION,
    MF_E_NET_WRITE,
];

/// A Media Foundation failure as a `MediaError`: a full disk is `DiskFull`, the rest `Encoder`.
///
/// Only file-writing sink-writer calls use [`mf_write`]; GPU allocator, decoder, and media-type
/// calls stay here so ambiguous HRESULTs (such as `E_ACCESSDENIED` or `ERROR_DEV_NOT_EXIST`) are
/// not misreported as disk errors.
pub(crate) fn mf(context: &'static str) -> impl FnOnce(windows::core::Error) -> MediaError {
    move |e| {
        if DISK_FULL_CODES.contains(&e.code()) {
            MediaError::DiskFull
        } else {
            MediaError::Encoder(format!("{context}: {e}"))
        }
    }
}

/// A Media Foundation file-write failure as a `MediaError`: a full disk is `DiskFull`, file or
/// storage I/O failures are `Disk`, and the rest are `Encoder`.
pub(crate) fn mf_write(context: &'static str) -> impl FnOnce(windows::core::Error) -> MediaError {
    move |e| {
        let code = e.code();
        if DISK_FULL_CODES.contains(&code) {
            MediaError::DiskFull
        } else if DISK_IO_CODES.contains(&code) {
            MediaError::Disk(format!("{context}: {e}"))
        } else {
            MediaError::Encoder(format!("{context}: {e}"))
        }
    }
}

/// A Direct3D failure as a `MediaError`.
fn d3d(context: &'static str) -> impl FnOnce(windows::core::Error) -> MediaError {
    move |e| MediaError::Device(snip_win::WinError::new(context, e.code().0))
}

pub(crate) fn attributes(n: u32) -> Result<IMFAttributes, MediaError> {
    let mut a = None;
    // SAFETY: the out pointer is valid for the call.
    unsafe { MFCreateAttributes(&mut a, n) }.map_err(mf("MFCreateAttributes"))?;
    a.ok_or(MediaError::Encoder(
        "MFCreateAttributes gave nothing".into(),
    ))
}

fn even(s: Size) -> Size {
    even_size(s)
}

fn pack(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

/// The H.264 output or NV12 input type: size, rate, BT.709 limited range.
pub(crate) fn video_type(subtype: &GUID, size: Size, fps: u8) -> Result<IMFMediaType, MediaError> {
    // SAFETY: plain attribute calls on a media type this function owns.
    unsafe {
        let t = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
        let set = |r: windows::core::Result<()>| r.map_err(mf("video media type"));
        set(t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video))?;
        set(t.SetGUID(&MF_MT_SUBTYPE, subtype))?;
        set(t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32))?;
        set(t.SetUINT64(&MF_MT_FRAME_SIZE, pack(size.w, size.h)))?;
        set(t.SetUINT64(&MF_MT_FRAME_RATE, pack(u32::from(fps), 1)))?;
        set(t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)))?;
        set(t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32))?;
        set(t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32))?;
        set(t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32))?;
        set(t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32))?;
        Ok(t)
    }
}

/// The AAC output or 16-bit PCM input type at 48 kHz stereo.
fn audio_type(subtype: &GUID, avg_bytes: u32) -> Result<IMFMediaType, MediaError> {
    // SAFETY: plain attribute calls on a media type this function owns.
    unsafe {
        let t = MFCreateMediaType().map_err(mf("MFCreateMediaType"))?;
        let set = |r: windows::core::Result<()>| r.map_err(mf("audio media type"));
        set(t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio))?;
        set(t.SetGUID(&MF_MT_SUBTYPE, subtype))?;
        set(t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE))?;
        set(t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS))?;
        set(t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))?;
        set(t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes))?;
        if *subtype == MFAudioFormat_PCM {
            set(t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2 * AUDIO_CHANNELS))?;
        }
        Ok(t)
    }
}

/// Where a sink writer writes: a new file, or a byte stream (in memory: nothing on disk),
/// for a writer that is set up but never begins writing ([`warm_writer`]).
#[derive(Clone, Copy)]
enum Output<'a> {
    File(&'a Path),
    Stream(&'a IMFByteStream),
}

/// A sink writer for a fragmented MP4 with an H.264 and an AAC stream. With `manager`, it may
/// load a hardware encoder and takes GPU samples; without, only software encoders, in
/// low-latency mode (no frames held back for look-ahead).
fn sink_writer(
    path: &Path,
    size: Size,
    fps: u8,
    manager: Option<&IMFDXGIDeviceManager>,
) -> Result<(IMFSinkWriter, u32, u32), MediaError> {
    sink_writer_into(Output::File(path), size, fps, manager)
}

/// The size and rate of the writer [`warm_writer`] makes.
const WARM_SIZE: Size = Size { w: 1920, h: 1080 };
const WARM_FPS: u8 = 60;

/// Makes a writer as [`VideoWriter::create`]'s hardware one on `device`, ahead of a
/// recording: the sink writer, the MP4 sink, the AAC encoder and the graphics card's H.264
/// encoder with its driver are loaded and set up, so the recording's own writer finds them
/// loaded. Nothing is written to disk. Whether the writer loaded the hardware encoder.
///
/// With `keep` (the size and rate the recording is expected at), the writer is kept,
/// begun, over a stream that holds its few bytes in memory ([`Deferred`]), for the
/// recording to take if its size and rate match ([`take_warm`]): its writer then exists
/// already (writer creation 685 -> 0.6 ms on a size match, 2026-12-11). Otherwise it is made at 1920 x 1080, up to its streams'
/// types, and let go at once. With `keep`, nothing is made once a recording has made its
/// writer, and nothing when the one kept is for this size and rate already; one kept for
/// another size is let go and made again for this one (the selection changed before
/// Start). A recording that comes while the kept writer is still being made for its size
/// and rate waits for it ([`WARM_WAIT`]) rather than make a second one beside it.
pub(crate) fn warm_writer(
    device: &GraphicsDevice,
    keep: Option<(Size, u8)>,
) -> Result<bool, MediaError> {
    let runtime = MfRuntime::start()?;
    if let Some((size, fps)) = keep {
        return keep_warm_writer(device, even(size), fps, runtime);
    }
    // SAFETY: a stream on a block it allocates and frees itself when released.
    let bytes = unsafe {
        CreateStreamOnHGlobal(HGLOBAL::default(), true)
            .and_then(|s| MFCreateMFByteStreamOnStream(&s))
    }
    .map_err(mf("warm writer's memory stream"))?;
    let (w, video, _) = sink_writer_into(
        Output::Stream(&bytes),
        WARM_SIZE,
        WARM_FPS,
        Some(device.manager()),
    )?;
    let hardware = loaded_hardware_encoder(&w, video);
    drop(w);
    Ok(hardware)
}

/// A begun writer made ahead of a recording ([`warm_writer`] with `keep`), waiting for it.
struct Warm {
    writer: IMFSinkWriter,
    video: u32,
    audio: u32,
    key: WarmKey,
    stream: Deferred,
    // Last: Media Foundation shuts down after the writer is released.
    _mf: MfRuntime,
}

// SAFETY: the sink writer is free-threaded and was made in the multithreaded COM apartment,
// as the thread that takes it is (`MfRuntime`); it is moved, never shared.
unsafe impl Send for Warm {}

/// What a writer made ahead is for: its size and rate, and the device it takes GPU samples
/// from (its raw pointer).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct WarmKey {
    size: Size,
    fps: u8,
    device: usize,
}

impl WarmKey {
    fn new(size: Size, fps: u8, device: &GraphicsDevice) -> WarmKey {
        WarmKey {
            size,
            fps,
            device: device.device().as_raw() as usize,
        }
    }
}

/// How long a recording waits for a writer still being made for its key, counted from the
/// start of the warm-up making it. An uncontended hardware warm-up takes 274-344 ms (real
/// use, 2026-12-12 to 12-15); one that runs out lets the recording make its own, as before.
const WARM_WAIT: std::time::Duration = std::time::Duration::from_millis(600);

/// The process's writer made ahead: none yet, one being made (for `key`, since `started`),
/// one waiting, or none any more (a recording has made its writer, so one made ahead after
/// that is let go).
enum WarmSlot<T> {
    Open,
    Making {
        key: WarmKey,
        started: std::time::Instant,
    },
    Ready(T),
    Closed,
}

/// The slot of a writer made ahead ([`WarmSlot`]), shared by the warm-up and the recording.
struct WarmCell<T> {
    slot: std::sync::Mutex<WarmSlot<T>>,
    /// Signalled when a writer being made is done (made or not).
    made: std::sync::Condvar,
    /// Recordings that have waited for a writer being made (for tests).
    #[cfg(test)]
    waited: std::sync::atomic::AtomicUsize,
}

impl<T> WarmCell<T> {
    const fn new() -> WarmCell<T> {
        WarmCell {
            slot: std::sync::Mutex::new(WarmSlot::Open),
            made: std::sync::Condvar::new(),
            #[cfg(test)]
            waited: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WarmSlot<T>> {
        self.slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A warm-up for `key` begins (at `started`), also over a writer kept for another key
    /// (`key_of` tells a writer's): the selection changed before Start. `Some` when it may
    /// make one, holding the writer it replaces (to be let go); `None` when no writer it
    /// makes would be kept (a recording has made its writer, one is being made, or the one
    /// kept is for `key` already).
    fn begin_again(
        &self,
        key: WarmKey,
        started: std::time::Instant,
        key_of: impl Fn(&T) -> WarmKey,
    ) -> Option<Option<T>> {
        let mut slot = self.lock();
        match &*slot {
            WarmSlot::Open => {}
            WarmSlot::Ready(kept) if key_of(kept) != key => {}
            _ => return None,
        }
        match std::mem::replace(&mut *slot, WarmSlot::Making { key, started }) {
            WarmSlot::Ready(kept) => Some(Some(kept)),
            _ => Some(None),
        }
    }

    /// The warm-up's writer (`None`: it made none): kept for the recording if the slot still
    /// waits for one, otherwise handed back to be let go.
    fn finish(&self, made: Option<T>) -> Option<T> {
        let mut slot = self.lock();
        if !matches!(*slot, WarmSlot::Making { .. }) {
            return made;
        }
        // None made: open again, as before the warm-up.
        *slot = made.map_or(WarmSlot::Open, WarmSlot::Ready);
        drop(slot);
        self.made.notify_all();
        None
    }

    /// The writer kept, if any, and the slot closed: no writer made ahead is kept after this.
    /// One still being made for `key` is waited for, until `wait` after its warm-up began.
    fn take(&self, key: WarmKey, wait: std::time::Duration) -> Option<T> {
        let mut slot = self.lock();
        if let WarmSlot::Making {
            key: making,
            started,
        } = *slot
            && making == key
        {
            let until = started + wait;
            while matches!(*slot, WarmSlot::Making { .. }) {
                let left = until.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                #[cfg(test)]
                self.waited
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                slot = self
                    .made
                    .wait_timeout(slot, left)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
        }
        match std::mem::replace(&mut *slot, WarmSlot::Closed) {
            WarmSlot::Ready(t) => Some(t),
            _ => None,
        }
    }

    /// Cancelled selection. A subsequent selection can warm again, unless a
    /// recording has already taken or closed the slot.
    fn release_ready(&self) -> Option<T> {
        let mut slot = self.lock();
        if matches!(*slot, WarmSlot::Ready(_))
            && let WarmSlot::Ready(writer) = std::mem::replace(&mut *slot, WarmSlot::Open)
        {
            return Some(writer);
        }
        None
    }

    /// [`WarmCell::take`] without waiting.
    fn close(&self) -> Option<T> {
        match std::mem::replace(&mut *self.lock(), WarmSlot::Closed) {
            WarmSlot::Ready(t) => Some(t),
            _ => None,
        }
    }
}

static WARM: WarmCell<Warm> = WarmCell::new();

/// [`warm_writer`]'s kept writer: made, begun and left in [`WARM`] if `size` is large
/// enough for hardware encoders ([`uses_hardware_encoder`]), it loaded the hardware encoder
/// and no recording has made its writer yet.
fn keep_warm_writer(
    device: &GraphicsDevice,
    size: Size,
    fps: u8,
    runtime: MfRuntime,
) -> Result<bool, MediaError> {
    if size.w == 0 || size.h == 0 || fps == 0 {
        return Err(MediaError::Unsupported("empty video size or rate"));
    }
    if !uses_hardware_encoder(size) {
        return Ok(false);
    }
    let key = WarmKey::new(size, fps, device);
    let Some(replaced) = WARM.begin_again(key, std::time::Instant::now(), |w| w.key) else {
        // A recording is making its writer already (warming now would only slow it), or the
        // one kept is for this size and rate already.
        tracing::info!("encoder: no warm-up, a writer for it is kept or a recording's is made");
        return Ok(false);
    };
    if let Some(old) = replaced {
        tracing::info!(
            kept_w = old.key.size.w,
            kept_h = old.key.size.h,
            "encoder: the one kept is made again for the selection"
        );
        let_go(old);
    }
    // Whatever happens, the slot hears the outcome, so a recording waiting for it goes on.
    let (warm, outcome) = match make_warm_writer(device, key, runtime) {
        Ok(Some(w)) => (Some(w), Ok(true)),
        Ok(None) => (None, Ok(false)),
        Err(e) => (None, Err(e)),
    };
    let held = warm.as_ref().map(|w| w.stream.held());
    // A writer handed back (a recording made its own meanwhile) goes here, on this thread.
    if WARM.finish(warm).is_none()
        && let Some(held) = held
    {
        tracing::info!(
            w = size.w,
            h = size.h,
            fps,
            held,
            "encoder: kept for the recording"
        );
    }
    outcome
}

/// The writer [`keep_warm_writer`] keeps, begun over a [`Deferred`] stream; `None` if it did
/// not load the hardware encoder.
fn make_warm_writer(
    device: &GraphicsDevice,
    key: WarmKey,
    runtime: MfRuntime,
) -> Result<Option<Warm>, MediaError> {
    let (stream, handle) = Deferred::new();
    // SAFETY: wraps a live stream; the byte stream holds its own reference.
    let bytes =
        unsafe { MFCreateMFByteStreamOnStream(&stream) }.map_err(mf("warm writer's stream"))?;
    let (w, video, audio) = sink_writer_into(
        Output::Stream(&bytes),
        key.size,
        key.fps,
        Some(device.manager()),
    )?;
    if !loaded_hardware_encoder(&w, video) {
        return Ok(None);
    }
    // SAFETY: plain call on a live writer.
    unsafe { w.BeginWriting() }.map_err(mf("BeginWriting"))?;
    Ok(Some(Warm {
        writer: w,
        video,
        audio,
        key,
        stream: handle,
        _mf: runtime,
    }))
}

/// The writer made ahead ([`keep_warm_writer`]) if it is for `size` and `fps` on `device`,
/// its stream now writing the file at `path`; `None` otherwise (any writer made ahead goes).
/// One still being made for the same key is waited for ([`WARM_WAIT`]). Either way no
/// writer made ahead is kept after this.
fn take_warm(
    path: &Path,
    size: Size,
    fps: u8,
    device: &GraphicsDevice,
) -> Option<(IMFSinkWriter, u32, u32)> {
    let key = WarmKey::new(size, fps, device);
    let asked = std::time::Instant::now();
    let taken = WARM.take(key, WARM_WAIT);
    let waited = asked.elapsed();
    if waited >= std::time::Duration::from_millis(1) {
        tracing::info!(
            waited_ms = waited.as_millis() as u64,
            took = taken.is_some(),
            "encoder: waited for the one being made"
        );
    }
    let warm = taken?;
    if warm.key != key {
        tracing::info!(
            kept_w = warm.key.size.w,
            kept_h = warm.key.size.h,
            kept_fps = warm.key.fps,
            w = size.w,
            h = size.h,
            fps,
            "encoder: the one kept does not fit; a new one is made"
        );
        let_go(warm);
        return None;
    }
    if let Err(e) = warm.stream.attach(path) {
        tracing::warn!("encoder: the one kept cannot write the file ({e}); a new one is made");
        let_go(warm);
        return None;
    }
    Some((warm.writer.clone(), warm.video, warm.audio))
}

/// Release a speculative writer on the warm-up thread, after any in-flight
/// creation has returned. A later selection can still warm on this device.
pub fn release_warm_encoder() {
    drop(WARM.release_ready());
}

/// Lets any kept writer go and closes the slot so a late warm-up does not keep one.
fn discard_warm() {
    if let Some(warm) = WARM.close() {
        let_go(warm);
    }
}

/// Lets a writer made ahead go on a thread of its own: releasing a begun hardware encoder
/// should not hold up the recording's own writer, made meanwhile.
fn let_go(warm: Warm) {
    let spawned = std::thread::Builder::new()
        .name("facet-rec-let-go".into())
        .spawn(move || drop(warm));
    // Without a thread, it went with the closure.
    drop(spawned);
}

/// [`sink_writer`] into `out`.
fn sink_writer_into(
    into: Output<'_>,
    size: Size,
    fps: u8,
    manager: Option<&IMFDXGIDeviceManager>,
) -> Result<(IMFSinkWriter, u32, u32), MediaError> {
    let a = attributes(4)?;
    // SAFETY: plain attribute and sink writer calls on objects this function owns; the
    // strings and types outlive the calls.
    unsafe {
        let set = |r: windows::core::Result<()>| r.map_err(mf("sink writer attributes"));
        set(a.SetGUID(
            &MF_TRANSCODE_CONTAINERTYPE,
            &MFTranscodeContainerType_FMPEG4,
        ))?;
        // Video and sound are written from one thread: a blocked video write would starve the
        // sound the muxer waits for. Frames in flight are bounded by the writer instead.
        set(a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1))?;
        match manager {
            Some(m) => {
                set(a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, m))?;
                set(a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1))?;
            }
            None => set(a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0))?,
        }
        let w = match into {
            Output::File(path) => media_file::reserved_writer(path, &a)
                .map_err(mf_write("MFCreateSinkWriterFromURL"))?,
            // No URL: the container type comes from the attributes.
            Output::Stream(bytes) => MFCreateSinkWriterFromURL(PCWSTR::null(), bytes, &a)
                .map_err(mf("MFCreateSinkWriterFromURL"))?,
        };

        let out = video_type(&MFVideoFormat_H264, size, fps)?;
        let set = |r: windows::core::Result<()>| r.map_err(mf("H.264 type"));
        set(out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps(size, fps)))?;
        set(out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32))?;
        let video = w.AddStream(&out).map_err(mf("AddStream video"))?;
        let params = attributes(3)?;
        // A key frame every second, and no B-frames: their reorder delay would shift every
        // frame's time by one frame against the sound in files without an edit list (fMP4).
        set(params.SetUINT32(&CODECAPI_AVEncMPVGOPSize, u32::from(fps)))?;
        set(params.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0))?;
        if manager.is_none() {
            set(params.SetUINT32(&CODECAPI_AVLowLatencyMode, 1))?;
        }
        w.SetInputMediaType(video, &video_type(&MFVideoFormat_NV12, size, fps)?, &params)
            .map_err(mf("SetInputMediaType video"))?;

        let audio = w
            .AddStream(&audio_type(&MFAudioFormat_AAC, AAC_BYTES_PER_SECOND)?)
            .map_err(mf("AddStream audio"))?;
        let pcm = audio_type(&MFAudioFormat_PCM, AUDIO_RATE * 2 * AUDIO_CHANNELS)?;
        w.SetInputMediaType(audio, &pcm, None)
            .map_err(mf("SetInputMediaType audio"))?;
        if let Output::File(_) = into {
            w.BeginWriting().map_err(mf_write("BeginWriting"))?;
        }
        Ok((w, video, audio))
    }
}

/// Whether the video encoder the sink writer loaded is a hardware one.
pub(crate) fn loaded_hardware_encoder(w: &IMFSinkWriter, stream: u32) -> bool {
    let Ok(ex) = w.cast::<IMFSinkWriterEx>() else {
        return false;
    };
    for i in 0..8 {
        let mut category = GUID::zeroed();
        let mut t: Option<IMFTransform> = None;
        // SAFETY: both out pointers are valid for the call.
        if unsafe { ex.GetTransformForStream(stream, i, Some(&mut category), &mut t) }.is_err() {
            return false;
        }
        if category != MFT_CATEGORY_VIDEO_ENCODER {
            continue;
        }
        // SAFETY: plain getters on a live transform.
        return t.is_some_and(|t| unsafe {
            t.GetAttributes()
                .is_ok_and(|a| a.GetStringLength(&MFT_ENUM_HARDWARE_URL_Attribute).is_ok())
        });
    }
    false
}

fn texture(
    device: &ID3D11Device,
    size: Size,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D, MediaError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.w,
        Height: size.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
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
        .map_err(d3d("CreateTexture2D NV12"))?;
    t.ok_or(MediaError::Unsupported("no NV12 texture"))
}

/// A pool of NV12 GPU samples the hardware encoder takes directly.
fn gpu_allocator(
    device: &GraphicsDevice,
    size: Size,
    fps: u8,
) -> Result<IMFVideoSampleAllocatorEx, MediaError> {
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
            .SetDirectXManager(device.manager())
            .map_err(mf("SetDirectXManager"))?;
        a.SetUINT32(
            &MF_SA_D3D11_BINDFLAGS,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
        )
        .map_err(mf("MF_SA_D3D11_BINDFLAGS"))?;
        alloc
            .InitializeSampleAllocatorEx(
                GPU_SAMPLES / 2,
                GPU_SAMPLES,
                &a,
                &video_type(&MFVideoFormat_NV12, size, fps)?,
            )
            .map_err(mf("InitializeSampleAllocatorEx"))?;
    }
    Ok(alloc)
}

/// Where converted frames go.
enum Target {
    /// GPU samples for the hardware encoder.
    Gpu(IMFVideoSampleAllocatorEx),
    /// One NV12 texture and two staging copies, read back for the software encoder: a frame
    /// is read back when the next one comes, so the graphics card has finished it by then.
    Cpu {
        nv12: ID3D11Texture2D,
        staging: [ID3D11Texture2D; 2],
    },
}

/// RAII guard for `ID3D11Multithread::Enter` / `Leave` around video processor context calls.
struct MultithreadGuard<'a>(Option<&'a ID3D11Multithread>);

impl<'a> MultithreadGuard<'a> {
    fn enter(mt: Option<&'a ID3D11Multithread>) -> MultithreadGuard<'a> {
        if let Some(g) = mt {
            // SAFETY: `mt` is a live interface on the device's immediate context; paired with
            // `Leave` in `Drop`.
            unsafe { g.Enter() };
        }
        MultithreadGuard(mt)
    }
}

impl Drop for MultithreadGuard<'_> {
    fn drop(&mut self) {
        if let Some(g) = self.0 {
            // SAFETY: matches `Enter` in `MultithreadGuard::enter`.
            unsafe { g.Leave() };
        }
    }
}

/// The D3D11 video processor: BGRA full range to NV12 BT.709 limited range.
struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext1,
    ctx: ID3D11DeviceContext,
    multithread: Option<ID3D11Multithread>,
    out: Size,
    fps: u8,
    processor: Option<(Size, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor)>,
    inputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
}

impl Converter {
    fn new(device: &ID3D11Device, out: Size, fps: u8) -> Result<Converter, MediaError> {
        let vdev: ID3D11VideoDevice = device.cast().map_err(d3d("ID3D11VideoDevice"))?;
        // SAFETY: plain getter on a live device.
        let ctx = unsafe { device.GetImmediateContext() }.map_err(d3d("GetImmediateContext"))?;
        let vctx: ID3D11VideoContext1 = ctx.cast().map_err(d3d("ID3D11VideoContext1"))?;
        let multithread = ctx.cast::<ID3D11Multithread>().ok();
        Ok(Converter {
            vdev,
            vctx,
            ctx,
            multithread,
            out,
            fps,
            processor: None,
            inputs: Vec::new(),
            outputs: Vec::new(),
        })
    }

    /// The processor for inputs of `size`, made again when the input size changes.
    fn processor(
        &mut self,
        size: Size,
    ) -> Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor), MediaError> {
        if let Some((s, e, p)) = &self.processor
            && *s == size
        {
            return Ok((e.clone(), p.clone()));
        }
        self.inputs.clear();
        self.outputs.clear();
        let rate = DXGI_RATIONAL {
            Numerator: u32::from(self.fps),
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
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // The content's part of the input, not scaled: the source gives frames at the video
        // size; a larger input loses its right and bottom edges.
        let w = size.w.min(self.out.w) as i32;
        let h = size.h.min(self.out.h) as i32;
        let part = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let full = RECT {
            left: 0,
            top: 0,
            right: self.out.w as i32,
            bottom: self.out.h as i32,
        };
        let (e, p) = {
            let _guard = MultithreadGuard::enter(self.multithread.as_ref());
            // SAFETY: `desc` and the rectangles outlive the calls; the processor is live.
            unsafe {
                let e = self
                    .vdev
                    .CreateVideoProcessorEnumerator(&desc)
                    .map_err(d3d("CreateVideoProcessorEnumerator"))?;
                let p = self
                    .vdev
                    .CreateVideoProcessor(&e, 0)
                    .map_err(d3d("CreateVideoProcessor"))?;
                let v = &self.vctx;
                v.VideoProcessorSetStreamFrameFormat(&p, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
                v.VideoProcessorSetStreamAutoProcessingMode(&p, 0, false);
                v.VideoProcessorSetStreamColorSpace1(
                    &p,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                v.VideoProcessorSetOutputColorSpace1(
                    &p,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
                v.VideoProcessorSetStreamSourceRect(&p, 0, true, Some(&part));
                v.VideoProcessorSetStreamDestRect(&p, 0, true, Some(&part));
                v.VideoProcessorSetOutputTargetRect(&p, true, Some(&full));
                (e, p)
            }
        };
        self.processor = Some((size, e.clone(), p.clone()));
        Ok((e, p))
    }

    /// Converts `src` (BGRA) into `dst` (NV12 at the video size).
    fn convert(&mut self, src: &ID3D11Texture2D, dst: &ID3D11Texture2D) -> Result<(), MediaError> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the out pointer is valid.
        unsafe { src.GetDesc(&mut desc) };
        let (e, p) = self.processor(Size {
            w: desc.Width,
            h: desc.Height,
        })?;
        // Views are kept per texture (the source and the encoder each cycle a few); the cache
        // holds the texture too, so its address cannot be reused while cached.
        let input = match self.inputs.iter().find(|(t, _)| t == src) {
            Some((_, v)) => v.clone(),
            None => {
                let vd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV {
                            MipSlice: 0,
                            ArraySlice: 0,
                        },
                    },
                };
                let mut v = None;
                // SAFETY: `vd` and the out pointer are valid; `e` made the processor.
                unsafe {
                    self.vdev
                        .CreateVideoProcessorInputView(src, &e, &vd, Some(&mut v))
                }
                .map_err(d3d("CreateVideoProcessorInputView"))?;
                let v = v.ok_or(MediaError::Unsupported("no input view"))?;
                if self.inputs.len() >= 8 {
                    self.inputs.clear();
                }
                self.inputs.push((src.clone(), v.clone()));
                v
            }
        };
        let output = match self.outputs.iter().find(|(t, _)| t == dst) {
            Some((_, v)) => v.clone(),
            None => {
                let vd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                };
                let mut v = None;
                // SAFETY: `vd` and the out pointer are valid; `e` made the processor.
                unsafe {
                    self.vdev
                        .CreateVideoProcessorOutputView(dst, &e, &vd, Some(&mut v))
                }
                .map_err(d3d("CreateVideoProcessorOutputView"))?;
                let v = v.ok_or(MediaError::Unsupported("no output view"))?;
                if self.outputs.len() >= 2 * GPU_SAMPLES as usize {
                    self.outputs.clear();
                }
                self.outputs.push((dst.clone(), v.clone()));
                v
            }
        };
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(input)),
            ..Default::default()
        };
        let r = {
            let _guard = MultithreadGuard::enter(self.multithread.as_ref());
            // SAFETY: the processor, view and stream are live for the call.
            unsafe {
                self.vctx
                    .VideoProcessorBlt(&p, &output, 0, std::slice::from_ref(&stream))
            }
        };
        // SAFETY: `pInputSurface` was set above and is dropped once.
        unsafe { std::mem::ManuallyDrop::drop(&mut stream.pInputSurface) };
        r.map_err(d3d("VideoProcessorBlt"))
    }
}

/// The texture behind a GPU sample's first buffer.
fn sample_texture(s: &IMFSample) -> Result<ID3D11Texture2D, MediaError> {
    // SAFETY: the IID and out pointer match; `from_raw` takes the reference it returned.
    unsafe {
        let b: IMFDXGIBuffer = s
            .GetBufferByIndex(0)
            .and_then(|b| b.cast())
            .map_err(mf("sample buffer"))?;
        let mut p = std::ptr::null_mut();
        b.GetResource(&ID3D11Texture2D::IID, &mut p)
            .map_err(mf("IMFDXGIBuffer::GetResource"))?;
        Ok(ID3D11Texture2D::from_raw(p))
    }
}

/// A memory buffer of `len` bytes from `pool` that nothing else holds any more (the encoder
/// let its sample go), or a new one, kept in `pool` while it has fewer than [`CPU_BUFFERS`].
fn reusable_buffer(
    pool: &mut Vec<IMFMediaBuffer>,
    len: u32,
) -> windows::core::Result<IMFMediaBuffer> {
    if let Some(b) = pool.iter().find(|b| sole_reference(b)) {
        return Ok(b.clone());
    }
    // SAFETY: plain Media Foundation allocation of `len` bytes.
    let b = unsafe { MFCreateMemoryBuffer(len) }?;
    if pool.len() < CPU_BUFFERS {
        pool.push(b.clone());
    }
    Ok(b)
}

/// A sound sample with one memory buffer of at least `len` bytes, and whether it is new:
/// one from `pool` that nothing else holds any more (the writer let it go), its attributes
/// cleared; or a new one. A new one replaces a free but too-small sample in `pool`, or
/// joins it while it has fewer than [`AUDIO_SAMPLES`].
fn reusable_audio_sample(
    pool: &mut Vec<IMFSample>,
    len: u32,
) -> windows::core::Result<(IMFSample, IMFMediaBuffer, bool)> {
    let mut small = None;
    for (i, s) in pool.iter().enumerate() {
        if !references_left(s, 1) {
            continue;
        }
        // SAFETY: plain calls on a live sample that only `pool` holds, and on its buffer.
        unsafe {
            let b = s.GetBufferByIndex(0)?;
            // Held by the sample and `b` only.
            if !references_left(&b, 2) {
                continue;
            }
            if b.GetMaxLength()? >= len {
                s.DeleteAllItems()?;
                return Ok((s.clone(), b, false));
            }
        }
        small.get_or_insert(i);
    }
    // Leave room for a slightly longer block on reuse. During long stills the
    // writer can queue thousands of samples beyond the pool, each used only once.
    let room = pool.len() < AUDIO_SAMPLES;
    let cap = if small.is_some() || room {
        len.checked_next_power_of_two().unwrap_or(len)
    } else {
        len
    };
    // SAFETY: plain Media Foundation allocations; the sample holds its own reference.
    let (s, b) = unsafe {
        let b = MFCreateMemoryBuffer(cap)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&b)?;
        (s, b)
    };
    match small {
        Some(i) => pool[i] = s.clone(),
        None if room => pool.push(s.clone()),
        None => {}
    }
    Ok((s, b, true))
}

/// Whether `buf` has no reference but this one: no sample, and so neither the sink writer
/// nor the encoder, holds it. COM reference counts are atomic, and with only this reference
/// nobody else can take a new one.
fn sole_reference(buf: &IMFMediaBuffer) -> bool {
    references_left(buf, 1)
}

/// Whether `obj` has exactly `n` references (see [`sole_reference`]).
fn references_left(obj: &impl Interface, n: u32) -> bool {
    let raw = obj.as_raw();
    // SAFETY: `obj` is a live COM interface, and every COM interface's table begins with
    // IUnknown's; `AddRef` followed at once by `Release` leaves the count unchanged and
    // returns what remains.
    unsafe {
        let Some(unknown) = windows::core::IUnknown::from_raw_borrowed(&raw) else {
            return false;
        };
        let vtbl = unknown.vtable();
        (vtbl.AddRef)(raw);
        (vtbl.Release)(raw) == n
    }
}

/// Writes one recording: H.264 video and an AAC sound track into a fragmented MP4.
///
/// The sound track is always there: write sound (silence when both sources are off) as the
/// recording goes; `finish` fills any sound missing at the end with silence.
///
/// Use it on a worker thread: it sets up multithreaded COM on the thread that creates it.
pub struct VideoWriter {
    writer: IMFSinkWriter,
    video: u32,
    audio: u32,
    kind: EncoderKind,
    fps: u8,
    target: Target,
    converter: Converter,
    last_slot: Option<i64>,
    /// `Real` timing: the last frame, written when the next one gives its duration.
    pending: Option<(IMFSample, Ticks)>,
    /// `Fixed` timing: the last frame, repeated into empty slots.
    last: Option<IMFSample>,
    /// `Fixed` timing: the slot of the last frame given to the encoder.
    placed_slot: Option<i64>,
    video_end: Ticks,
    audio_end: Ticks,
    dropped_busy: u64,
    /// Video samples successfully submitted to `IMFSinkWriter::WriteSample`.
    video_samples: u64,
    /// Cached contiguous byte length of the GPU NV12 sample pool's buffers (invariant for `size`).
    gpu_nv12_len: Option<u32>,
    /// Software encoder: read-back buffers, reused once no sample holds them
    /// ([`reusable_buffer`]), so a 4K frame does not allocate 12 MB.
    cpu_buffers: Vec<IMFMediaBuffer>,
    /// Software encoder: the frame converted into a staging texture and not yet read back
    /// (its staging index, media time and slot), and the staging texture the next one takes.
    cpu_queued: Option<(usize, Ticks, i64)>,
    cpu_next: usize,
    /// Sound samples, reused once the writer lets them go ([`reusable_audio_sample`]).
    audio_samples: Vec<IMFSample>,
    /// The writer is the one made ahead ([`warm_writer`] with `keep`).
    reused: bool,
    // Last: Media Foundation shuts down after every object above is released.
    _mf: MfRuntime,
}

/// A regular last frame still gets its full slot when Stop falls inside it.
pub(crate) fn final_sample_duration(fps: u8, at: Ticks, through: Ticks) -> Ticks {
    frame_duration(fps).max(through.saturating_sub(at))
}

impl VideoWriter {
    /// Creates the file at `path` (a fragmented MP4) for frames of `size` (made even) at `fps`,
    /// always with a sound track. Tries the hardware encoder when `size` meets
    /// [`uses_hardware_encoder`], otherwise goes straight to Windows' software one (also the
    /// fallback if hardware is unavailable).
    pub fn create(
        path: &Path,
        size: Size,
        fps: u8,
        device: &GraphicsDevice,
    ) -> Result<VideoWriter, MediaError> {
        VideoWriter::open(path, size, fps, device, true)
    }

    /// [`VideoWriter::create`] as on a PC without a hardware encoder (for tests).
    #[doc(hidden)]
    pub fn create_without_hardware(
        path: &Path,
        size: Size,
        fps: u8,
        device: &GraphicsDevice,
    ) -> Result<VideoWriter, MediaError> {
        VideoWriter::open(path, size, fps, device, false)
    }

    fn open(
        path: &Path,
        size: Size,
        fps: u8,
        device: &GraphicsDevice,
        hardware: bool,
    ) -> Result<VideoWriter, MediaError> {
        let size = even(size);
        if size.w == 0 || size.h == 0 || fps == 0 {
            return Err(MediaError::Unsupported("empty video size or rate"));
        }
        let mf = MfRuntime::start()?;
        let converter = Converter::new(device.device(), size, fps)?;
        let make = |writer: (IMFSinkWriter, u32, u32), kind, target| VideoWriter {
            writer: writer.0,
            video: writer.1,
            audio: writer.2,
            kind,
            fps,
            target,
            converter,
            last_slot: None,
            pending: None,
            last: None,
            placed_slot: None,
            video_end: 0,
            audio_end: 0,
            dropped_busy: 0,
            video_samples: 0,
            gpu_nv12_len: None,
            cpu_buffers: Vec::new(),
            cpu_queued: None,
            cpu_next: 0,
            audio_samples: Vec::new(),
            reused: false,
            _mf: mf,
        };
        let try_hardware = hardware && uses_hardware_encoder(size);
        if try_hardware {
            let kept = take_warm(path, size, fps, device);
            let reused = kept.is_some();
            let gpu = kept
                .map_or_else(|| sink_writer(path, size, fps, Some(device.manager())), Ok)
                .and_then(|w| {
                    if !loaded_hardware_encoder(&w.0, w.1) {
                        return Err(MediaError::Unsupported("no hardware H.264 encoder"));
                    }
                    Ok((w, gpu_allocator(device, size, fps)?))
                });
            match gpu {
                Ok((w, alloc)) => {
                    tracing::info!(reused, "encoder: hardware writer ready");
                    let mut writer = make(w, EncoderKind::Hardware, Target::Gpu(alloc));
                    writer.reused = reused;
                    return Ok(writer);
                }
                Err(e) => {
                    tracing::warn!("hardware encoder unavailable ({e}); using the software one");
                    // Emptied, not removed: the name stays this recording's, and the software
                    // writer writes the file again.
                    let _ = std::fs::OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(path);
                }
            }
        } else {
            discard_warm();
            if hardware {
                tracing::info!(
                    w = size.w,
                    h = size.h,
                    "encoder: below hardware minimum; using the software one"
                );
            }
        }
        let d = device.device();
        let nv12 = texture(
            d,
            size,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        )?;
        let staging = || {
            texture(
                d,
                size,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )
        };
        let staging = [staging()?, staging()?];
        let w = sink_writer(path, size, fps, None)?;
        Ok(make(
            w,
            EncoderKind::Software,
            Target::Cpu { nv12, staging },
        ))
    }

    /// The encoder in use.
    pub fn kind(&self) -> EncoderKind {
        self.kind
    }

    /// Whether the writer is the one made ahead of the recording ([`crate::warm_encoder_for`]).
    #[doc(hidden)]
    pub fn reused(&self) -> bool {
        self.reused
    }

    /// Frames dropped so far because the encoder was still busy with earlier ones.
    pub fn dropped_busy(&self) -> u64 {
        self.dropped_busy
    }

    /// Video samples successfully submitted to the sink writer so far.
    pub fn video_samples(&self) -> u64 {
        self.video_samples
    }

    /// Adds `frame` at `media_time`. A frame less than a frame slot after the previous one is
    /// left out (at most `fps` frames a second); one the encoder has no room for is dropped at
    /// once (the caller never waits) and counted in [`VideoWriter::dropped_busy`].
    pub fn write_frame(
        &mut self,
        frame: &SourceFrame,
        media_time: Ticks,
    ) -> Result<(), MediaError> {
        let slot = i64::try_from(nearest_frame(media_time, self.fps)).unwrap_or(i64::MAX);
        if self.last_slot.is_some_and(|l| slot <= l) {
            return Ok(());
        }
        if let Target::Cpu { .. } = self.target {
            if self.in_encoder() >= CPU_QUEUE {
                self.dropped_busy += 1;
                return Ok(());
            }
            // The previous frame is read back now, without waiting for the card: its
            // conversion was queued a frame ago. This one is read back with the next.
            let previous = self.read_back_queued()?;
            self.queue_read_back(&frame.texture, media_time, slot)?;
            self.last_slot = Some(slot);
            if let Some((sample, t, s)) = previous {
                self.place(sample, t, s)?;
            }
            return Ok(());
        }
        let Some(sample) = self.convert(&frame.texture)? else {
            self.dropped_busy += 1;
            return Ok(());
        };
        self.place(sample, media_time, slot)?;
        self.last_slot = Some(slot);
        Ok(())
    }

    /// Gives the encoder `sample`, the frame at `media_time` in `slot`.
    fn place(&mut self, sample: IMFSample, media_time: Ticks, slot: i64) -> Result<(), MediaError> {
        match FRAME_TIMING {
            FrameTiming::Real => {
                if let Some((p, pt)) = self.pending.take() {
                    self.write_video(&p, pt, (media_time - pt).max(1))?;
                }
                self.pending = Some((sample, media_time));
            }
            FrameTiming::Fixed => {
                let first = self.placed_slot.map_or(slot, |l| l + 1);
                if let Some(last) = self.last.clone() {
                    for s in first..slot {
                        if let Some(r) = self.repeat(&last)? {
                            self.write_slot(&r, s)?;
                        }
                    }
                }
                self.write_slot(&sample, slot)?;
                self.last = Some(sample);
            }
        }
        self.placed_slot = Some(slot);
        Ok(())
    }

    /// Adds sound: 48 kHz stereo, interleaved, starting at `media_time`.
    pub fn write_audio(&mut self, samples: &[f32], media_time: Ticks) -> Result<(), MediaError> {
        let frames = samples.len() / AUDIO_CHANNELS as usize;
        if frames == 0 {
            return Ok(());
        }
        let bytes = frames * AUDIO_CHANNELS as usize * 2;
        let len =
            u32::try_from(bytes).map_err(|_| MediaError::Audio("sound block too long".into()))?;
        let (sample, buf, _) =
            reusable_audio_sample(&mut self.audio_samples, len).map_err(mf("sound sample"))?;
        // SAFETY: the buffer holds at least `len` bytes and is locked for `bytes` of them
        // while the slice is written, then unlocked.
        unsafe {
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(mf("Lock"))?;
            if p.is_null() {
                let _ = buf.Unlock();
                return Err(MediaError::Audio("sound buffer pointer was null".into()));
            }
            let out = std::slice::from_raw_parts_mut(p, bytes);
            write_pcm(samples, out);
            buf.Unlock().map_err(mf("Unlock"))?;
            buf.SetCurrentLength(len).map_err(mf("SetCurrentLength"))?;
        }
        let duration = frames as i64 * TICKS_PER_SECOND / i64::from(AUDIO_RATE);
        // SAFETY: plain calls on a live sample and writer.
        unsafe {
            sample
                .SetSampleTime(media_time)
                .map_err(mf("SetSampleTime"))?;
            sample
                .SetSampleDuration(duration)
                .map_err(mf("SetSampleDuration"))?;
            self.writer
                .WriteSample(self.audio, &sample)
                .map_err(mf_write("WriteSample audio"))?;
        }
        self.audio_end = self.audio_end.max(media_time + duration);
        Ok(())
    }

    /// Writes the last frame, fills missing sound at the end with silence and closes the file.
    pub fn finish(self) -> Result<(), MediaError> {
        self.finish_counting().0
    }

    /// Like [`VideoWriter::finish`], also returning how many video samples were actually
    /// submitted to the sink writer (including any flushed during finalization).
    #[doc(hidden)]
    pub fn finish_counting(self) -> (Result<(), MediaError>, u64) {
        self.finish_counting_at(0)
    }

    /// Keep the last accepted picture through the recording's elapsed end.
    /// After Pause the source textures may all contain ineligible pixels.
    #[doc(hidden)]
    pub fn finish_counting_at(mut self, through: Ticks) -> (Result<(), MediaError>, u64) {
        let result = self.finish_inner(through);
        (result, self.video_samples)
    }

    fn finish_inner(&mut self, through: Ticks) -> Result<(), MediaError> {
        if let Some((sample, t, s)) = self.read_back_queued()? {
            self.place(sample, t, s)?;
        }
        if let Some((p, pt)) = self.pending.take() {
            self.write_video(&p, pt, final_sample_duration(self.fps, pt, through))?;
        }
        if self.audio_end < self.video_end {
            let gap = self.video_end - self.audio_end;
            let frames =
                ((gap * i64::from(AUDIO_RATE) + TICKS_PER_SECOND - 1) / TICKS_PER_SECOND) as usize;
            let block = vec![0.0; frames.min(SILENCE_BLOCK) * AUDIO_CHANNELS as usize];
            let mut left = frames;
            while left > 0 {
                let n = left.min(SILENCE_BLOCK);
                self.write_audio(&block[..n * AUDIO_CHANNELS as usize], self.audio_end)?;
                left -= n;
            }
        }
        // SAFETY: plain call on a live writer.
        unsafe { self.writer.Finalize() }.map_err(mf_write("Finalize"))
    }

    fn write_video(
        &mut self,
        s: &IMFSample,
        time: Ticks,
        duration: Ticks,
    ) -> Result<(), MediaError> {
        // SAFETY: plain calls on a live sample and writer.
        unsafe {
            s.SetSampleTime(time).map_err(mf("SetSampleTime"))?;
            s.SetSampleDuration(duration)
                .map_err(mf("SetSampleDuration"))?;
            self.writer
                .WriteSample(self.video, s)
                .map_err(mf_write("WriteSample video"))?;
        }
        self.video_samples += 1;
        self.video_end = self.video_end.max(time + duration);
        Ok(())
    }

    /// `Fixed` timing: writes `s` into frame slot `slot`.
    fn write_slot(&mut self, s: &IMFSample, slot: i64) -> Result<(), MediaError> {
        let at = |n: i64| n * TICKS_PER_SECOND / i64::from(self.fps);
        let (t, next) = (at(slot), at(slot + 1));
        self.write_video(s, t, next - t)
    }

    /// A fresh sample and its backing NV12 texture from the GPU pool; `None` at once if every
    /// sample is still in use. Reuses a single `GetBufferByIndex(0)` call and caches the
    /// invariant contiguous length across frames.
    fn gpu_sample_with_texture(
        alloc: &IMFVideoSampleAllocatorEx,
        cached_len: &mut Option<u32>,
    ) -> Result<Option<(IMFSample, ID3D11Texture2D)>, MediaError> {
        // SAFETY: plain call on a live allocator.
        let s = match unsafe { alloc.AllocateSample() } {
            Ok(s) => s,
            Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => return Ok(None),
            Err(e) => return Err(mf("AllocateSample")(e)),
        };
        // Encoders reject a GPU buffer whose current length is 0.
        // SAFETY: plain COM calls on the sample's own buffer; `from_raw` takes the ref
        // returned by `IMFDXGIBuffer::GetResource`.
        let tex = unsafe {
            let b = s.GetBufferByIndex(0).map_err(mf("sample buffer"))?;
            let n = match *cached_len {
                Some(n) => n,
                None => {
                    let n = b
                        .cast::<IMF2DBuffer>()
                        .and_then(|b2| b2.GetContiguousLength())
                        .map_err(mf("GetContiguousLength"))?;
                    *cached_len = Some(n);
                    n
                }
            };
            b.SetCurrentLength(n).map_err(mf("SetCurrentLength"))?;
            let dxgi: IMFDXGIBuffer = b.cast().map_err(mf("sample buffer"))?;
            let mut p = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut p)
                .map_err(mf("IMFDXGIBuffer::GetResource"))?;
            ID3D11Texture2D::from_raw(p)
        };
        Ok(Some((s, tex)))
    }

    /// Frames the encoder has taken but not yet given out.
    fn in_encoder(&self) -> u64 {
        let mut st = MF_SINK_WRITER_STATISTICS {
            cb: size_of::<MF_SINK_WRITER_STATISTICS>() as u32,
            ..Default::default()
        };
        // SAFETY: `st` is valid with its size in `cb`.
        if unsafe { self.writer.GetStatistics(self.video, &mut st) }.is_err() {
            return 0;
        }
        st.qwNumSamplesReceived
            .saturating_sub(st.qwNumSamplesEncoded)
    }

    /// `src` as an NV12 sample for the encoder; `None` when the encoder has no room.
    fn convert(&mut self, src: &ID3D11Texture2D) -> Result<Option<IMFSample>, MediaError> {
        match &self.target {
            Target::Gpu(alloc) => {
                let Some((s, dst)) =
                    VideoWriter::gpu_sample_with_texture(alloc, &mut self.gpu_nv12_len)?
                else {
                    return Ok(None);
                };
                self.converter.convert(src, &dst)?;
                Ok(Some(s))
            }
            // The software path reads frames back a frame late ([`VideoWriter::write_frame`]).
            Target::Cpu { .. } => Ok(None),
        }
    }

    /// Software encoder: converts `src` into the next staging texture, to be read back with
    /// the next frame (or at the finish).
    fn queue_read_back(
        &mut self,
        src: &ID3D11Texture2D,
        media_time: Ticks,
        slot: i64,
    ) -> Result<(), MediaError> {
        let Target::Cpu { nv12, staging } = &self.target else {
            return Ok(());
        };
        let i = self.cpu_next;
        let (nv12, staging) = (nv12.clone(), staging[i].clone());
        self.converter.convert(src, &nv12)?;
        // SAFETY: both textures are NV12 at the video size on this device.
        unsafe {
            self.converter.ctx.CopyResource(&staging, &nv12);
            // Starts the card on it now rather than at the read-back.
            self.converter.ctx.Flush();
        }
        self.cpu_queued = Some((i, media_time, slot));
        self.cpu_next = 1 - i;
        Ok(())
    }

    /// Software encoder: the queued frame read back as a sample, with its media time and slot.
    fn read_back_queued(&mut self) -> Result<Option<(IMFSample, Ticks, i64)>, MediaError> {
        let Some((i, media_time, slot)) = self.cpu_queued.take() else {
            return Ok(None);
        };
        let Target::Cpu { staging, .. } = &self.target else {
            return Ok(None);
        };
        let staging = staging[i].clone();
        let (w, h) = (self.converter.out.w as usize, self.converter.out.h as usize);
        let ctx = &self.converter.ctx;
        let bytes = w * h * 3 / 2;
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture is NV12 at the video size: `h` luma rows then `h / 2`
        // chroma rows, `RowPitch` apart, each at least `w` bytes; the memory buffer holds
        // `bytes`. Both are unlocked/unmapped before use elsewhere.
        unsafe {
            ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
                .map_err(d3d("Map NV12"))?;
            let pitch = m.RowPitch as usize;
            let copied = if m.pData.is_null() || pitch < w {
                Err(windows::core::Error::from(
                    windows::Win32::Foundation::E_UNEXPECTED,
                ))
            } else {
                reusable_buffer(&mut self.cpu_buffers, bytes as u32).and_then(|buf| {
                    let mut p = std::ptr::null_mut();
                    buf.Lock(&mut p, None, None)?;
                    let src = m.pData as *const u8;
                    if pitch == w {
                        std::ptr::copy_nonoverlapping(src, p, bytes);
                    } else {
                        for row in 0..h + h / 2 {
                            std::ptr::copy_nonoverlapping(src.add(row * pitch), p.add(row * w), w);
                        }
                    }
                    buf.Unlock()?;
                    buf.SetCurrentLength(bytes as u32)?;
                    Ok(buf)
                })
            };
            ctx.Unmap(&staging, 0);
            let buf = copied.map_err(mf("NV12 read-back"))?;
            let s = MFCreateSample().map_err(mf("MFCreateSample"))?;
            s.AddBuffer(&buf).map_err(mf("AddBuffer"))?;
            Ok(Some((s, media_time, slot)))
        }
    }

    /// `Fixed` timing: a copy of `last` for another slot; `None` when the encoder has no room.
    fn repeat(&mut self, last: &IMFSample) -> Result<Option<IMFSample>, MediaError> {
        match &self.target {
            Target::Gpu(alloc) => {
                let Some((s, dst)) =
                    VideoWriter::gpu_sample_with_texture(alloc, &mut self.gpu_nv12_len)?
                else {
                    return Ok(None);
                };
                // SAFETY: both textures are NV12 at the video size.
                unsafe {
                    self.converter
                        .ctx
                        .CopyResource(&dst, &sample_texture(last)?);
                }
                Ok(Some(s))
            }
            Target::Cpu { .. } => {
                // A memory buffer is never written again, so the repeat shares it.
                // SAFETY: plain calls on live samples.
                unsafe {
                    let s = MFCreateSample().map_err(mf("MFCreateSample"))?;
                    let b = last.GetBufferByIndex(0).map_err(mf("sample buffer"))?;
                    s.AddBuffer(&b).map_err(mf("AddBuffer"))?;
                    Ok(Some(s))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    const KEY: WarmKey = WarmKey {
        size: Size { w: 3840, h: 2160 },
        fps: 60,
        device: 1,
    };
    /// Long enough never to run out in a test: whether a recording waits does not depend on
    /// how fast the test runs.
    const NO_LIMIT: Duration = Duration::from_secs(3600);

    /// Writers stand for numbers here: the warm-up's is 1, a recording's own is 2.
    fn record(cell: &WarmCell<u32>, key: WarmKey, wait: Duration, made: &AtomicU32) -> u32 {
        cell.take(key, wait).unwrap_or_else(|| {
            made.fetch_add(1, Ordering::SeqCst);
            2
        })
    }

    /// Runs a recording on a thread of its own while a warm-up for `KEY` is being made, then
    /// ends the warm-up with `outcome` once the recording waits for it (or went on without
    /// it). The writer the recording uses, how many writers were made in all, and what the
    /// slot handed back to be let go.
    fn record_during_warm_up(key: WarmKey, outcome: Option<u32>) -> (u32, u32, Option<u32>) {
        let cell = Arc::new(WarmCell::<u32>::new());
        let made = Arc::new(AtomicU32::new(0));
        assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), Some(None));
        let recording = {
            let (cell, made) = (Arc::clone(&cell), Arc::clone(&made));
            std::thread::spawn(move || record(&cell, key, NO_LIMIT, &made))
        };
        while cell.waited.load(Ordering::SeqCst) == 0 && !recording.is_finished() {
            std::thread::yield_now();
        }
        if outcome.is_some() {
            made.fetch_add(1, Ordering::SeqCst);
        }
        let late = cell.finish(outcome);
        let used = recording.join().unwrap();
        (used, made.load(Ordering::SeqCst), late)
    }

    #[test]
    fn a_cold_writer_opens_the_reserved_file_in_a_deep_folder()
    -> Result<(), Box<dyn std::error::Error>> {
        let _mf = MfRuntime::start()?;
        let dir =
            std::env::temp_dir().join(format!("writer-{}-{}", std::process::id(), "x".repeat(234)));
        std::fs::create_dir(&dir)?;
        let path = dir.join("reserved-recording.mp4");
        std::fs::File::create_new(&path)?;
        let opened = sink_writer(&path, Size { w: 640, h: 360 }, 30, None).map(drop);
        std::fs::remove_file(path)?;
        std::fs::remove_dir(dir)?;
        opened?;
        Ok(())
    }

    /// Sound blocks of a few sizes, the writer holding on to the last two: three samples
    /// serve them all.
    #[test]
    fn sound_blocks_reuse_the_samples_the_writer_let_go() {
        let _mf = MfRuntime::start().unwrap();
        let mut pool = Vec::new();
        let mut held = std::collections::VecDeque::new();
        let mut made = 0;
        for n in 0..100 {
            let len = 7680 + (n % 3) * 4;
            let (sample, buf, new) = reusable_audio_sample(&mut pool, len).unwrap();
            // SAFETY: plain call on a live buffer.
            assert!(unsafe { buf.GetMaxLength() }.unwrap() >= len);
            made += u32::from(new);
            drop(buf);
            held.push_back(sample);
            if held.len() > 2 {
                held.pop_front();
            }
        }
        assert_eq!(made, 3, "samples made for 100 blocks");

        // A sink may release its sample but retain the underlying buffer.
        held.clear();
        pool.clear();
        let (_, retained, _) = reusable_audio_sample(&mut pool, 7680).unwrap();
        let (second, other, made) = reusable_audio_sample(&mut pool, 7680).unwrap();
        assert!(made);
        assert_ne!(retained.as_raw(), other.as_raw());
        drop(retained);
        let (reused, _, made) = reusable_audio_sample(&mut pool, 7680).unwrap();
        assert!(!made);
        drop(reused);
        let (_, larger, made) = reusable_audio_sample(&mut pool, 8193).unwrap();
        assert!(made);
        assert_eq!(pool.len(), 2);
        // SAFETY: a live buffer owned here.
        assert!(unsafe { larger.GetMaxLength() }.unwrap() >= 8193);
        drop(second);
    }

    #[test]
    fn a_sound_block_outside_the_pool_needs_no_spare_capacity() {
        let _mf = MfRuntime::start().unwrap();
        let mut pool = Vec::new();
        let mut held = Vec::new();
        for _ in 0..AUDIO_SAMPLES {
            let (s, _, _) = reusable_audio_sample(&mut pool, 7680).unwrap();
            held.push(s);
        }
        let (_, buf, made) = reusable_audio_sample(&mut pool, 7680).unwrap();
        assert!(made);
        assert_eq!(pool.len(), AUDIO_SAMPLES);
        // SAFETY: a live buffer owned here.
        assert_eq!(unsafe { buf.GetMaxLength() }.unwrap(), 7680);
        drop(held);
        let (_, _, made) = reusable_audio_sample(&mut pool, 7684).unwrap();
        assert!(!made, "the reusable samples still have room to grow");
    }

    #[test]
    fn a_recording_takes_the_writer_still_being_made_for_its_key() {
        let (used, made, late) = record_during_warm_up(KEY, Some(1));
        assert_eq!(made, 1, "writers made");
        assert_eq!(used, 1, "the recording uses the warm-up's writer");
        assert_eq!(late, None);
    }

    #[test]
    fn a_recording_makes_its_own_writer_when_the_one_being_made_cannot_serve() {
        // Another size: the recording does not wait, the late writer is let go.
        let other = WarmKey { fps: 30, ..KEY };
        assert_eq!(record_during_warm_up(other, Some(1)), (2, 2, Some(1)));
        // The warm-up made none (failed, or no hardware encoder).
        assert_eq!(record_during_warm_up(KEY, None), (2, 1, None));
        // The wait ran out: counted from the warm-up's start, so a late recording waits no
        // more.
        let cell = WarmCell::<u32>::new();
        let made = AtomicU32::new(0);
        let long_ago = Instant::now().checked_sub(WARM_WAIT * 2).unwrap();
        assert_eq!(cell.begin_again(KEY, long_ago, |_| KEY), Some(None));
        assert_eq!(record(&cell, KEY, WARM_WAIT, &made), 2);
        assert_eq!(cell.waited.load(Ordering::SeqCst), 0);
        assert_eq!(cell.finish(Some(1)), Some(1));
        // Closed for good: no later warm-up begins.
        assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), None);
    }

    #[test]
    fn cancelling_a_selection_releases_one_writer_and_keeps_the_slot_reusable() {
        let cell = WarmCell::<u32>::new();
        assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), Some(None));
        assert_eq!(cell.finish(Some(1)), None);
        assert_eq!(cell.release_ready(), Some(1));
        assert_eq!(cell.release_ready(), None);
        assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), Some(None));
        assert_eq!(cell.finish(Some(2)), None);
        assert_eq!(cell.take(KEY, NO_LIMIT), Some(2));
        assert_eq!(cell.release_ready(), None);
        assert_eq!(cell.begin_again(KEY, Instant::now(), |_| KEY), None);
    }

    #[test]
    fn a_writer_kept_for_another_size_is_handed_back_when_the_selection_changes() {
        let other = WarmKey {
            size: Size { w: 2564, h: 1556 },
            ..KEY
        };
        // Writer 1 is for `KEY`, writer 3 for `other`.
        let key_of = |n: &u32| if *n == 1 { KEY } else { other };
        let cell = WarmCell::<u32>::new();
        assert_eq!(cell.begin_again(KEY, Instant::now(), key_of), Some(None));
        assert_eq!(cell.finish(Some(1)), None);
        // Kept for its key already: nothing to make.
        assert_eq!(cell.begin_again(KEY, Instant::now(), key_of), None);
        // Another size: the one kept is handed back to be let go, and the new one is made.
        assert_eq!(
            cell.begin_again(other, Instant::now(), key_of),
            Some(Some(1))
        );
        // While it is made, no second warm-up begins.
        assert_eq!(cell.begin_again(KEY, Instant::now(), key_of), None);
        assert_eq!(cell.finish(Some(3)), None);
        let made = AtomicU32::new(0);
        assert_eq!(record(&cell, other, NO_LIMIT, &made), 3);
        assert_eq!(made.load(Ordering::SeqCst), 0);
        // Closed once a recording took one.
        assert_eq!(cell.begin_again(KEY, Instant::now(), key_of), None);
    }

    #[test]
    fn pcm_matches_ties_even_at_every_half_step_and_its_neighbours() {
        let mut samples = vec![
            f32::NAN,
            f32::from_bits(0xff80_0042),
            f32::INFINITY,
            f32::NEG_INFINITY,
            -0.0,
            0.0,
            -1.0,
            1.0,
        ];
        for i in -32768..32768 {
            let half = (i as f32 + 0.5) / 32767.0;
            samples.extend([half.next_down(), half, half.next_up()]);
        }
        let mut bytes = vec![0; samples.len() * 2];
        write_pcm(&samples, &mut bytes);
        for (&v, &pair) in samples.iter().zip(bytes.as_chunks::<2>().0) {
            let expected = (v.clamp(-1.0, 1.0) * 32767.0).round_ties_even() as i16;
            assert_eq!(i16::from_le_bytes(pair), expected, "sample {v}");
        }
    }

    #[test]
    fn mf_maps_disk_full_file_io_and_encoder_hresults() {
        use windows::Win32::Foundation::{
            E_ACCESSDENIED, E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, E_UNEXPECTED, ERROR_ACCESS_DENIED,
            ERROR_BAD_NET_NAME, ERROR_BAD_NETPATH, ERROR_CRC, ERROR_DEV_NOT_EXIST,
            ERROR_DEVICE_NOT_CONNECTED, ERROR_DISK_FULL, ERROR_FILE_NOT_FOUND,
            ERROR_HANDLE_DISK_FULL, ERROR_IO_DEVICE, ERROR_LOCK_VIOLATION, ERROR_NETNAME_DELETED,
            ERROR_NETWORK_ACCESS_DENIED, ERROR_NETWORK_BUSY, ERROR_NETWORK_UNREACHABLE,
            ERROR_NOT_READY, ERROR_PATH_NOT_FOUND, ERROR_READ_FAULT, ERROR_SHARING_VIOLATION,
            ERROR_UNEXP_NET_ERR, ERROR_WRITE_FAULT, ERROR_WRITE_PROTECT, STG_E_ACCESSDENIED,
            STG_E_DISKISWRITEPROTECTED, STG_E_FILENOTFOUND, STG_E_LOCKVIOLATION, STG_E_MEDIUMFULL,
            STG_E_PATHNOTFOUND, STG_E_READFAULT, STG_E_SHAREVIOLATION, STG_E_WRITEFAULT,
        };
        use windows::Win32::Media::MediaFoundation::{
            MF_E_INVALIDMEDIATYPE, MF_E_NET_WRITE, MF_E_NOTACCEPTING, MF_E_SHUTDOWN,
            MF_E_TRANSFORM_TYPE_NOT_SET,
        };

        for code in [
            ERROR_DISK_FULL.to_hresult(),
            ERROR_HANDLE_DISK_FULL.to_hresult(),
            STG_E_MEDIUMFULL,
        ] {
            for err in [
                mf("AllocateSample")(windows::core::Error::from(code)),
                mf_write("Finalize")(windows::core::Error::from(code)),
            ] {
                assert!(
                    matches!(err, MediaError::DiskFull),
                    "expected DiskFull for {code:?}, got {err:?}"
                );
            }
        }

        for code in [
            ERROR_WRITE_FAULT.to_hresult(),
            ERROR_ACCESS_DENIED.to_hresult(),
            E_ACCESSDENIED,
            ERROR_SHARING_VIOLATION.to_hresult(),
            ERROR_LOCK_VIOLATION.to_hresult(),
            ERROR_BAD_NETPATH.to_hresult(),
            ERROR_NETWORK_BUSY.to_hresult(),
            ERROR_UNEXP_NET_ERR.to_hresult(),
            ERROR_NETNAME_DELETED.to_hresult(),
            ERROR_NETWORK_ACCESS_DENIED.to_hresult(),
            ERROR_BAD_NET_NAME.to_hresult(),
            ERROR_NETWORK_UNREACHABLE.to_hresult(),
            ERROR_DEV_NOT_EXIST.to_hresult(),
            ERROR_DEVICE_NOT_CONNECTED.to_hresult(),
            ERROR_NOT_READY.to_hresult(),
            ERROR_FILE_NOT_FOUND.to_hresult(),
            ERROR_PATH_NOT_FOUND.to_hresult(),
            ERROR_IO_DEVICE.to_hresult(),
            ERROR_CRC.to_hresult(),
            ERROR_WRITE_PROTECT.to_hresult(),
            ERROR_READ_FAULT.to_hresult(),
            STG_E_WRITEFAULT,
            STG_E_ACCESSDENIED,
            STG_E_SHAREVIOLATION,
            STG_E_LOCKVIOLATION,
            STG_E_DISKISWRITEPROTECTED,
            STG_E_FILENOTFOUND,
            STG_E_PATHNOTFOUND,
            STG_E_READFAULT,
            MF_E_NET_WRITE,
        ] {
            let write_err = mf_write("WriteSample video")(windows::core::Error::from(code));
            assert!(
                matches!(write_err, MediaError::Disk(ref msg) if msg.starts_with("WriteSample video:")),
                "expected mf_write() to return Disk for {code:?}, got {write_err:?}"
            );
            let non_write_err = mf("AllocateSample")(windows::core::Error::from(code));
            assert!(
                matches!(non_write_err, MediaError::Encoder(ref msg) if msg.starts_with("AllocateSample:")),
                "expected non-write mf() to stay Encoder for {code:?}, got {non_write_err:?}"
            );
        }

        for code in [
            E_FAIL,
            E_INVALIDARG,
            E_UNEXPECTED,
            E_OUTOFMEMORY,
            MF_E_INVALIDMEDIATYPE,
            MF_E_TRANSFORM_TYPE_NOT_SET,
            MF_E_SHUTDOWN,
            MF_E_NOTACCEPTING,
        ] {
            let write_err = mf_write("WriteSample video")(windows::core::Error::from(code));
            assert!(
                matches!(write_err, MediaError::Encoder(ref msg) if msg.starts_with("WriteSample video:")),
                "expected mf_write() to return Encoder for {code:?}, got {write_err:?}"
            );
            let non_write_err = mf("AllocateSample")(windows::core::Error::from(code));
            assert!(
                matches!(non_write_err, MediaError::Encoder(ref msg) if msg.starts_with("AllocateSample:")),
                "expected non-write mf() to return Encoder for {code:?}, got {non_write_err:?}"
            );
        }
    }
}
