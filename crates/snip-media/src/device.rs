//! Types every media task shares: the error, the graphics device and the source frame.

#![allow(unsafe_code)]

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use snip_geometry::Size;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice3};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::core::Interface;

use crate::timeline::Ticks;

/// Why a media job failed or stopped.
#[derive(Debug)]
pub enum MediaError {
    /// This PC or Windows cannot do it.
    Unsupported(&'static str),
    /// The window or screen being recorded is gone.
    TargetGone,
    /// The window to record is smaller than the minimum recordable size (48x48, Microsoft's
    /// H.264 decoder MFT floor, checked by [`snip_geometry::video::zone_is_recordable`]): it
    /// shrank after it was picked.
    TooSmall,
    /// The display was lost (mode change, lock, driver reset).
    DisplayLost,
    /// A Windows call failed.
    Device(snip_win::WinError),
    /// The encoder failed.
    Encoder(String),
    /// The audio side failed.
    Audio(String),
    /// The disk is full (Windows reported no space, or free space fell below the limit).
    DiskFull,
    /// Writing to disk failed.
    Disk(String),
    /// The recording is shorter than `TOO_SHORT`.
    TooShort,
    /// The job was cancelled.
    Cancelled,
    /// Media Foundation is not on this Windows (an "N" edition without the Media Feature
    /// Pack): `MFStartup` answers `E_NOTIMPL`.
    NoMediaFeatures,
}

impl MediaError {
    /// A fixed category for diagnostics. Error details may include file names.
    pub fn category(&self) -> &'static str {
        match self {
            Self::Unsupported(_) => "unsupported",
            Self::TargetGone => "target_gone",
            Self::TooSmall => "too_small",
            Self::DisplayLost => "display_lost",
            Self::Device(_) => "device",
            Self::Encoder(_) => "encoder",
            Self::Audio(_) => "audio",
            Self::DiskFull => "disk_full",
            Self::Disk(_) => "disk",
            Self::TooShort => "too_short",
            Self::Cancelled => "cancelled",
            Self::NoMediaFeatures => "no_media_features",
        }
    }
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MediaError::Unsupported(s) => write!(f, "not supported: {s}"),
            MediaError::TargetGone => f.write_str("the recorded window or screen is gone"),
            MediaError::TooSmall => f.write_str("the window is too small to record"),
            MediaError::DisplayLost => f.write_str("the display was lost"),
            MediaError::Device(e) => write!(f, "{e}"),
            MediaError::Encoder(s) => write!(f, "encoder: {s}"),
            MediaError::Audio(s) => write!(f, "audio: {s}"),
            MediaError::DiskFull => f.write_str("the disk is full"),
            MediaError::Disk(s) => write!(f, "disk: {s}"),
            MediaError::TooShort => f.write_str("the recording is too short"),
            MediaError::Cancelled => f.write_str("cancelled"),
            MediaError::NoMediaFeatures => f.write_str("Windows has no media features"),
        }
    }
}

impl std::error::Error for MediaError {}

pub(crate) fn dev_err(context: &'static str, e: &windows::core::Error) -> MediaError {
    MediaError::Device(snip_win::WinError::new(context, e.code().0))
}

/// One Direct3D 11 device per helper, shared by the source, encoder, player and renderer.
pub struct GraphicsDevice {
    device: ID3D11Device,
    manager: IMFDXGIDeviceManager,
}

impl GraphicsDevice {
    /// A BGRA and video capable device (hardware, else WARP), multithread-protected, with its
    /// Media Foundation device manager.
    pub fn new() -> Result<GraphicsDevice, MediaError> {
        let flags: D3D11_CREATE_DEVICE_FLAG =
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let make = |driver| {
            let mut device = None;
            // SAFETY: the out pointer and feature level slice are valid for the call; no
            // adapter is given because the driver type is not UNKNOWN; no software module is
            // used.
            unsafe {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    driver,
                    HMODULE::default(),
                    flags,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
            }
            .map(|()| device)
        };
        let device = match make(D3D_DRIVER_TYPE_HARDWARE) {
            Ok(Some(d)) => d,
            first => {
                tracing::warn!("hardware D3D11 device failed ({first:?}); trying WARP");
                make(D3D_DRIVER_TYPE_WARP)
                    .map_err(|e| dev_err("D3D11CreateDevice", &e))?
                    .ok_or(MediaError::Unsupported("no Direct3D 11 device"))?
            }
        };
        GraphicsDevice::on(&device)
    }

    /// The same around a device made elsewhere: after a graphics reset the clip window's
    /// renderer makes its own device, and the player is opened again on
    /// `GraphicsDevice::on(&renderer.device())`. Media Foundation decodes on the graphics card
    /// only when the device was made with `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`.
    pub fn on(device: &ID3D11Device) -> Result<GraphicsDevice, MediaError> {
        let device = device.clone();
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            // SAFETY: `mt` is a live interface of `device`.
            let _ = unsafe { mt.SetMultithreadProtected(true) };
        }
        let mut token = 0u32;
        let mut manager = None;
        // SAFETY: both out pointers are valid for the call.
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager) }
            .map_err(|e| dev_err("MFCreateDXGIDeviceManager", &e))?;
        let manager = manager.ok_or(MediaError::Unsupported("no device manager"))?;
        // SAFETY: `token` came from the call that created `manager`.
        unsafe { manager.ResetDevice(&device, token) }
            .map_err(|e| dev_err("IMFDXGIDeviceManager::ResetDevice", &e))?;
        Ok(GraphicsDevice { device, manager })
    }

    /// The Direct3D device.
    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// The Media Foundation device manager for the same device.
    pub fn manager(&self) -> &IMFDXGIDeviceManager {
        &self.manager
    }
}

/// An isolated [`GraphicsDevice`] paired with a process-wide Media Foundation startup token
/// (`MFStartup`/`MFShutdown`), kept apart from the UI thread's Direct2D renderer. One is
/// kept per process ([`media_device`]) and shared by the recorder, the clip player and the
/// trim strip, so neither a Stop nor a clip load makes a device of its own.
pub struct MediaDevice {
    device: GraphicsDevice,
    // Declared after `device` so `IMFDXGIDeviceManager` releases before `MFShutdown`.
    _mf: crate::encoder::MfRuntime,
}

// SAFETY: `GraphicsDevice` holds a multithread-protected `ID3D11Device` (its immediate
// context locks itself) and a free-threaded `IMFDXGIDeviceManager`; `MfRuntime` is a
// process-wide reference-counted `MFStartup`/`MFShutdown` token with no state of the thread
// that made it. Every user (the recorder's threads, the player's worker, the strip's worker)
// only calls the device and the manager, which are made to be called from any thread.
unsafe impl Send for MediaDevice {}
// SAFETY: as above; nothing in it has interior state outside the free-threaded COM objects.
unsafe impl Sync for MediaDevice {}

impl MediaDevice {
    /// Initializes Media Foundation and creates a fresh isolated hardware (or WARP) D3D11
    /// video device. Call on a worker thread, never on a single-threaded UI COM thread.
    pub fn new() -> Result<MediaDevice, MediaError> {
        let mf = crate::encoder::MfRuntime::start()?;
        let device = GraphicsDevice::new()?;
        Ok(MediaDevice { device, _mf: mf })
    }

    /// The isolated graphics device.
    pub fn device(&self) -> &GraphicsDevice {
        &self.device
    }

    /// Whether the device still works (not removed by a driver reset or a lost adapter).
    pub fn is_alive(&self) -> bool {
        // SAFETY: plain getter on a live device.
        unsafe { self.device.device().GetDeviceRemovedReason() }.is_ok()
    }
}

/// The process's kept [`MediaDevice`]; see [`media_device`].
static MEDIA: Mutex<Option<Arc<MediaDevice>>> = Mutex::new(None);

/// The process's one media device: the kept one while it works, else a new one, kept. A
/// second caller while one is being made waits for it rather than making another. The
/// recorder of one recording, the clip player and the trim strip that follow all run on it,
/// so a Stop leaves its device to the review and nothing is made after it. Call on a worker
/// thread, never on a single-threaded UI COM thread.
pub fn media_device() -> Result<Arc<MediaDevice>, MediaError> {
    let mut slot = MEDIA.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(kept) = slot.as_ref().filter(|k| k.is_alive()) {
        return Ok(Arc::clone(kept));
    }
    // A lost one goes before its replacement is made.
    drop(slot.take());
    let made = Arc::new(MediaDevice::new()?);
    *slot = Some(Arc::clone(&made));
    Ok(made)
}

/// Gives back what the graphics driver keeps for the kept [`MediaDevice`]'s next work (about
/// 135 MB after a 4K clip closed), if there is one; the next clip opens as fast. It takes 2
/// to 3 ms, for which the device's other users wait: not while one records. Call on a worker
/// thread.
pub fn give_back_idle_media_memory() {
    let kept = MEDIA
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(Arc::clone);
    let Some(kept) = kept else {
        return;
    };
    let d3d = kept.device().device();
    // SAFETY: plain calls on the live, multithread-protected device; both only release
    // memory nothing uses. Its state is left alone, as other users may be drawing with it.
    unsafe {
        if let Ok(context) = d3d.GetImmediateContext() {
            context.Flush();
        }
        if let Ok(dxgi) = d3d.cast::<IDXGIDevice3>() {
            dxgi.Trim();
        }
    }
}

/// Warms the recorder's encoder ahead of a recording: a writer as the recording's, on
/// `device` and into memory, made and let go at once, so the sink writer, the MP4 sink, the
/// AAC encoder and the graphics card's H.264 encoder with its driver are loaded and set up
/// when the recording's own writer is made. Nothing is written to disk. Whether the writer
/// loaded the hardware encoder (false on a PC without one, which records with the software
/// one). Call on a worker thread, never on a single-threaded UI COM thread.
pub fn warm_encoder(device: &GraphicsDevice) -> Result<bool, MediaError> {
    crate::encoder::warm_writer(device, None)
}

/// [`warm_encoder`] for a recording expected at `size` (made even) and `fps`: the writer is
/// kept, begun, for the recording's [`crate::VideoWriter::create`] to take when its size,
/// rate and device match, so its writer exists already.
/// Sizes below [`snip_geometry::video::uses_hardware_encoder`] record in software, so no
/// hardware writer is made and this returns `Ok(false)`.
/// It holds no file: the recording's is made when it takes the writer. One that does not
/// match, or comes after a recording made its writer, is let go.
pub fn warm_encoder_for(
    device: &GraphicsDevice,
    size: snip_geometry::Size,
    fps: u8,
) -> Result<bool, MediaError> {
    crate::encoder::warm_writer(device, Some((size, fps)))
}

/// One frame from a source: BGRA8 sRGB at the video size.
#[derive(Debug, Clone)]
pub struct SourceFrame {
    /// The picture.
    pub texture: ID3D11Texture2D,
    /// When it was captured.
    pub capture_time: Ticks,
    /// The part of the texture that holds the content.
    pub content_size: Size,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphics_device_has_video_support() {
        let g = GraphicsDevice::new();
        assert!(g.is_ok(), "no device: {:?}", g.as_ref().err());
        if let Ok(g) = g {
            // SAFETY: plain getter on a live device.
            let flags = unsafe { g.device().GetCreationFlags() };
            assert!(flags & D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0 != 0);
        }
    }

    #[test]
    fn media_device_is_isolated_and_kept_across_threads() {
        let ui = GraphicsDevice::new().expect("UI device");
        // The clip worker can ask for the device as the helper starts it.
        let start = std::sync::Barrier::new(2);
        let pre = std::thread::scope(|scope| {
            let request = || {
                start.wait();
                media_device().expect("media_device")
            };
            let warm = scope.spawn(request);
            let player = scope.spawn(request);
            let device = warm.join().expect("prewarm thread panicked");
            let playback = player.join().expect("clip thread panicked");
            assert!(Arc::ptr_eq(&device, &playback));
            device
        });
        let again = std::thread::spawn(media_device)
            .join()
            .expect("second thread panicked")
            .expect("media_device again");
        assert!(
            Arc::ptr_eq(&pre, &again),
            "a second caller must get the kept device, not a new one"
        );
        assert_ne!(
            ui.device().as_raw(),
            pre.device().device().as_raw(),
            "pre-warmed recorder device must be distinct from the UI renderer device"
        );
        // SAFETY: plain getter on a live device.
        let flags = unsafe { pre.device().device().GetCreationFlags() };
        assert!(flags & D3D11_CREATE_DEVICE_VIDEO_SUPPORT.0 != 0);
    }

    /// The warm-up loads the graphics card's H.264 encoder whenever Media Foundation lists
    /// one (none on a headless runner: then nothing fails, the software one is warmed).
    #[test]
    fn the_warm_up_loads_the_hardware_encoder_when_there_is_one() {
        let (warm, listed) = std::thread::spawn(|| {
            let pre = MediaDevice::new().expect("MediaDevice::new");
            let warm = warm_encoder(pre.device()).expect("warm_encoder");
            (warm, hardware_h264_encoders())
        })
        .join()
        .expect("warm-up thread panicked");
        assert_eq!(warm, listed > 0, "{listed} hardware encoders listed");
    }

    /// How many hardware H.264 encoders for NV12 input Media Foundation lists (started).
    fn hardware_h264_encoders() -> u32 {
        use windows::Win32::Media::MediaFoundation::{
            IMFActivate, MFMediaType_Video, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE,
            MFT_ENUM_FLAG_SORTANDFILTER, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
            MFVideoFormat_NV12,
        };
        use windows::Win32::System::Com::CoTaskMemFree;
        let info = |subtype| MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let (input, output) = (info(MFVideoFormat_NV12), info(MFVideoFormat_H264));
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        // SAFETY: the type infos are live locals and both out pointers valid for the call;
        // the block MFTEnumEx gives and its `count` objects are released here, once.
        unsafe {
            let listed = MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                Some(&output),
                &mut list,
                &mut count,
            );
            if listed.is_err() || list.is_null() {
                return 0;
            }
            for a in std::slice::from_raw_parts_mut(list, count as usize) {
                drop(a.take());
            }
            CoTaskMemFree(Some(list.cast()));
        }
        count
    }
}
