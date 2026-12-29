//! The frame source: Windows Graphics Capture of a zone of one monitor or of one window, with
//! the yellow border off and the pointer as asked, turned into BGRA sRGB frames at the video
//! size on the graphics card.
//!
//! A zone is cropped from its monitor's frames (Core has already clipped it to one monitor).
//! A window is followed by Graphics Capture itself; the video keeps the window's size at the
//! start; content that grows is scaled down to fit inside it, content that shrinks stays pixel
//! for pixel, centred, with black around it. On an HDR monitor the frames arrive as scRGB half
//! floats and are converted with the monitor's SDR white level (`convert.rs`); on a normal
//! monitor they arrive as BGRA and are copied, with no shader.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use snip_geometry::video::{even_size, zone_is_recordable};
use snip_geometry::{Rect, Size};
use snip_ipc::Target;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView,
    ID3D11ShaderResourceView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow};
use windows::core::{IInspectable, Interface};

use crate::convert::{Converter, shader_view, target_view, texture_desc};
use crate::device::{GraphicsDevice, MediaError, SourceFrame, dev_err};
use crate::timeline::{TICKS_PER_SECOND, Ticks};

/// Frames handed out before a texture is drawn into again: a frame's texture stays as it is
/// while the next `RING - 1` frames are made. Copy it to keep it longer. Three slots hold
/// the current frame, `Source::last`, and `recorder::latest` (-33.2 MB VRAM at 4K vs 4).
const RING: usize = 3;
/// Buffers in Graphics Capture's frame pool.
const POOL_BUFFERS: i32 = 2;
/// Shader views of captured textures kept at once (the pool's buffers, with room to spare).
const VIEWS_KEPT: usize = 4;
/// The longest wait between two checks of the target (closed, minimised, monitor gone).
const CHECK_EVERY: Duration = Duration::from_millis(50);
/// Limit GPU copies during Pause. Resume interrupts the throttle and the
/// recorder checks each delivered timestamp before using its picture.
const PAUSED_KEEP_EVERY: Duration = Duration::from_millis(500);
/// Lower bound for `GraphicsCaptureSession::SetMinUpdateInterval` (1 ms in 100 ns ticks):
/// values below ~1 ms can make DWM fall back to default throttling on Windows 11 24H2+.
const MIN_UPDATE_INTERVAL_TICKS: i64 = 10_000;
/// SDR white in scRGB frames of a normal monitor: scRGB 1.0, 80 nits.
const SDR_WHITE_ON_NORMAL: f32 = 80.0;

/// What [`Source::next`] reports.
#[derive(Debug)]
pub enum SourceEvent {
    /// A new frame; while the window is minimised, the last frame again with a new time.
    Frame(SourceFrame),
    /// The recorded window closed. Reported again on every later call.
    TargetClosed,
    /// The recorded window was minimised.
    TargetMinimised,
    /// The recorded window came back from minimised.
    TargetRestored,
    /// The monitor being recorded went away, or the graphics card was reset. Reported again
    /// on every later call.
    DisplayLost,
}

/// Which part of the content goes where in a video frame; the rest of the frame is black.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placement {
    /// The part of the content, from its top-left corner.
    pub(crate) src: Rect,
    /// Where it goes in the frame.
    pub(crate) dst: Rect,
}

impl Placement {
    /// Whether the content is resampled (otherwise it is copied pixel for pixel).
    pub(crate) fn scaled(&self) -> bool {
        self.src.size() != self.dst.size()
    }
}

fn rect_at(x: u32, y: u32, s: Size) -> Rect {
    Rect {
        left: x as i32,
        top: y as i32,
        right: (x + s.w) as i32,
        bottom: (y + s.h) as i32,
    }
}

/// Where content of size `content` goes in a frame of size `video`. Content that fits (an odd
/// extra row or column is left out) stays pixel for pixel, centred; content larger than the
/// frame is scaled down to the largest size that fits, keeping its shape, centred. Never
/// scaled up. `None` for empty content.
pub(crate) fn place(content: Size, video: Size) -> Option<Placement> {
    if content.w == 0 || content.h == 0 || video.w == 0 || video.h == 0 {
        return None;
    }
    if content.w <= video.w + 1 && content.h <= video.h + 1 {
        let s = Size {
            w: content.w.min(video.w),
            h: content.h.min(video.h),
        };
        return Some(Placement {
            src: rect_at(0, 0, s),
            dst: rect_at((video.w - s.w) / 2, (video.h - s.h) / 2, s),
        });
    }
    let scale =
        (f64::from(video.w) / f64::from(content.w)).min(f64::from(video.h) / f64::from(content.h));
    let side = |c: u32, v: u32| ((f64::from(c) * scale).round() as u32).clamp(1, v);
    let s = Size {
        w: side(content.w, video.w),
        h: side(content.h, video.h),
    };
    Some(Placement {
        src: rect_at(0, 0, content),
        dst: rect_at((video.w - s.w) / 2, (video.h - s.h) / 2, s),
    })
}

/// Where a zone of `monitor` (`crop`, monitor-relative pixels) goes in a video frame of
/// size `video` when the monitor currently delivers `shown` pixels.
///
/// When `shown` still matches `monitor` and `crop` fits with size `video`, the zone is
/// copied 1:1 with no scaling. After a display mode switch (for example a stretched 4:3
/// exclusive full-screen game or an Alt-Tab), the proportional region (or the whole frame
/// when recording the full monitor) is fitted into `video` while preserving its aspect
/// ratio (letterboxed or pillarboxed, scaled up or down to fill the constraining side).
pub(crate) fn zone_placement(
    monitor: Size,
    crop: Rect,
    shown: Size,
    video: Size,
) -> Option<Placement> {
    if monitor.w == 0
        || monitor.h == 0
        || shown.w == 0
        || shown.h == 0
        || video.w == 0
        || video.h == 0
    {
        return None;
    }
    let whole = rect_at(0, 0, shown);
    if shown == monitor && crop.intersect(&whole) == Some(crop) && crop.size() == video {
        return Some(Placement {
            src: crop,
            dst: rect_at(0, 0, video),
        });
    }
    // `even_size` trims at most 1 pixel from an odd monitor edge at open time.
    let full_monitor = crop.left == 0
        && crop.top == 0
        && crop.right >= monitor.w.saturating_sub(1) as i32
        && crop.bottom >= monitor.h.saturating_sub(1) as i32;
    let src = if full_monitor {
        whole
    } else {
        let map = |v: i32, from: u32, to: u32| {
            ((f64::from(v) * f64::from(to) / f64::from(from)).round() as i32).clamp(0, to as i32)
        };
        let left = map(crop.left, monitor.w, shown.w).min(shown.w as i32 - 1);
        let top = map(crop.top, monitor.h, shown.h).min(shown.h as i32 - 1);
        let right = map(crop.right, monitor.w, shown.w)
            .max(left + 1)
            .min(shown.w as i32);
        let bottom = map(crop.bottom, monitor.h, shown.h)
            .max(top + 1)
            .min(shown.h as i32);
        Rect {
            left,
            top,
            right,
            bottom,
        }
    };
    let src_size = src.size();
    let scale = (f64::from(video.w) / f64::from(src_size.w))
        .min(f64::from(video.h) / f64::from(src_size.h));
    let side = |c: u32, v: u32| ((f64::from(c) * scale).round() as u32).clamp(1, v);
    let dst_size = Size {
        w: side(src_size.w, video.w),
        h: side(src_size.h, video.h),
    };
    Some(Placement {
        src,
        dst: rect_at(
            (video.w - dst_size.w) / 2,
            (video.h - dst_size.h) / 2,
            dst_size,
        ),
    })
}

/// The video size a recording of `target` is made at: a zone's, made even, or for a window
/// its bounds made even (a guess: the window's capture gives its size only once made). What
/// a writer made ahead of the job is made for ([`crate::warm_encoder_for`]).
pub fn expected_video_size(target: &Target) -> Size {
    let rect: Rect = match target {
        Target::Zone { rect, .. } => (*rect).into(),
        Target::Window { bounds, .. } => (*bounds).into(),
    };
    even_size(rect.size())
}

/// Best-effort WGC `MinUpdateInterval` for a target recording rate `fps`.
///
/// 0.45 of one target frame period, clamped to at least 1 ms: every monitor from 60 Hz up
/// then delivers at least `fps` pictures a second, and 240 Hz every second refresh at 60 fps.
/// Not half: that is a whole number of refreshes at 120, 240, 360 and 480 Hz, where DWM's
/// timing noise made it one refresh more now and then, and a recording of 60 fps content
/// skipped some pictures and repeated others.
pub(crate) fn min_update_interval(fps: u8) -> TimeSpan {
    let ticks = TICKS_PER_SECOND * 9 / (i64::from(fps.max(1)) * 20);
    TimeSpan {
        Duration: ticks.max(MIN_UPDATE_INTERVAL_TICKS),
    }
}

/// How a capture asks for its colours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Colours {
    /// BGRA as shown on a normal monitor: copied, no shader.
    Normal,
    /// scRGB half floats from an HDR monitor, converted with its SDR white level in nits.
    Scrgb { white: f32 },
}

/// The colours for a monitor: scRGB only when HDR is on, and only then is its SDR white level
/// read (as the freeze does).
pub(crate) fn colours(hdr: bool, sdr_white: impl FnOnce() -> f32) -> Colours {
    if hdr {
        Colours::Scrgb { white: sdr_white() }
    } else {
        Colours::Normal
    }
}

/// The frame pool's pixel format for `c`.
pub(crate) fn pixel_format(c: Colours) -> DirectXPixelFormat {
    match c {
        Colours::Normal => DirectXPixelFormat::B8G8R8A8UIntNormalized,
        Colours::Scrgb { .. } => DirectXPixelFormat::R16G16B16A16Float,
    }
}

/// The white to convert scRGB frames with: a frame of the old format may still arrive after
/// the window moved to a normal monitor, where scRGB 1.0 is white.
fn scrgb_white(c: Colours) -> f32 {
    match c {
        Colours::Normal => SDR_WHITE_ON_NORMAL,
        Colours::Scrgb { white } => white,
    }
}

/// Whether `follow()` should re-query display HDR state (`colours_of`, which runs
/// `QueryDisplayConfig`): only when the capture's size changed or a captured window moved
/// onto a different monitor, never on a periodic timer on the capture thread.
pub(crate) fn should_recheck_colours(size_changed: bool, monitor_changed: bool) -> bool {
    size_changed || monitor_changed
}

/// Whether a captured frame at `frame_time` can skip GPU copy / HDR shader work because it
/// falls before the recorder's next open frame slot (`min_capture_time`). The first frame
/// (`!has_last`) is never skipped.
pub(crate) fn should_skip_frame(
    has_last: bool,
    min_capture_time: Option<Ticks>,
    frame_time: Ticks,
) -> bool {
    has_last && min_capture_time.is_some_and(|min| frame_time < min)
}

/// What the source sees of its target at one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Observed {
    /// Graphics Capture said the item closed.
    pub(crate) item_closed: bool,
    /// The window still exists, or the monitor handle is still valid.
    pub(crate) target_present: bool,
    /// The window is minimised (always false for a zone).
    pub(crate) minimised: bool,
    /// The graphics card was removed or reset.
    pub(crate) device_lost: bool,
}

/// What a check found worth reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Notice {
    Closed,
    DisplayLost,
    Minimised,
    Restored,
}

/// Turns checks into notices: each change once, an ending for good.
#[derive(Debug)]
pub(crate) struct Watch {
    window: bool,
    minimised: bool,
    ended: Option<Notice>,
}

impl Watch {
    pub(crate) fn new(window: bool) -> Watch {
        Watch {
            window,
            minimised: false,
            ended: None,
        }
    }

    pub(crate) fn update(&mut self, o: Observed) -> Option<Notice> {
        if let Some(end) = self.ended {
            return Some(end);
        }
        let end = if o.device_lost {
            Some(Notice::DisplayLost)
        } else if o.item_closed || !o.target_present {
            Some(if self.window {
                Notice::Closed
            } else {
                Notice::DisplayLost
            })
        } else {
            None
        };
        if end.is_some() {
            self.ended = end;
            return end;
        }
        if self.window && o.minimised != self.minimised {
            self.minimised = o.minimised;
            return Some(if o.minimised {
                Notice::Minimised
            } else {
                Notice::Restored
            });
        }
        None
    }

    pub(crate) fn minimised(&self) -> bool {
        self.minimised
    }

    pub(crate) fn ended(&self) -> Option<Notice> {
        self.ended
    }
}

/// The pool can still be delivering the previous display's format after a move.
/// Keep its last successful format separate from the current display's colours.
struct PoolFormat {
    active: DirectXPixelFormat,
    retry_at: Option<Instant>,
}

impl PoolFormat {
    fn new(colours: Colours) -> Self {
        Self {
            active: pixel_format(colours),
            retry_at: None,
        }
    }

    fn update(
        &mut self,
        wanted: DirectXPixelFormat,
        resized: bool,
        recreate: impl FnOnce() -> Result<(), MediaError>,
    ) -> Result<(), MediaError> {
        if !resized {
            if wanted == self.active {
                self.retry_at = None;
                return Ok(());
            }
            if self.retry_at.is_some_and(|at| Instant::now() < at) {
                return Ok(());
            }
        }
        if let Err(e) = recreate() {
            if resized {
                return Err(e);
            }
            // The size is still right and make() reads the texture's actual format.
            // Keep the picture and retry without querying the display on every frame.
            if self.retry_at.is_none() {
                tracing::warn!("capture format change failed, will retry: {e}");
            }
            self.retry_at = Some(Instant::now() + Duration::from_secs(1));
            return Ok(());
        }
        self.active = wanted;
        self.retry_at = None;
        Ok(())
    }
}

/// What is recorded, as the source needs it.
enum Kind {
    /// `on` is the monitor being recorded; `monitor` its initial bounds on the desktop and
    /// `crop` the zone in its initial pixels.
    Zone {
        on: HMONITOR,
        monitor: Rect,
        crop: Rect,
    },
    /// `on` is the monitor the window was last seen on.
    Window { hwnd: HWND, on: HMONITOR },
}

/// A running capture. Not thread-safe: use it on the thread that opened it.
pub struct Source {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    item: GraphicsCaptureItem,
    frame_token: Option<i64>,
    closed_token: Option<i64>,
    winrt_device: IDirect3DDevice,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Made on first need: SDR captures copied pixel for pixel never compile the shader.
    converter: Option<Converter>,
    woken: mpsc::Receiver<()>,
    /// Set (with a wake) by an [`Interrupter`]: the wait in `next` ends with nothing.
    interrupt: Arc<AtomicBool>,
    interrupt_wake: mpsc::SyncSender<()>,
    closed: Arc<AtomicBool>,
    kind: Kind,
    /// The display's colours, including the current SDR white level.
    colours: Colours,
    pool_format: PoolFormat,
    pool_size: SizeInt32,
    video: Size,
    /// The frame textures with their render-target views.
    ring: Vec<(ID3D11Texture2D, ID3D11RenderTargetView)>,
    next_slot: usize,
    /// Shader views of the pool's textures, newest last; emptied when the pool is remade.
    views: Vec<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    last: Option<SourceFrame>,
    watch: Watch,
    /// Last time `check()` queried Win32/D3D target state; throttled to [`CHECK_EVERY`].
    last_check: Option<Instant>,
    /// Last time a captured frame was copied to the ring while recording was paused.
    last_paused_copy: Option<Instant>,
}

fn monitor_at(r: Rect) -> Option<HMONITOR> {
    let corner = POINT {
        x: r.left,
        y: r.top,
    };
    // SAFETY: a plain query.
    let h = unsafe { MonitorFromPoint(corner, MONITOR_DEFAULTTONULL) };
    (!h.is_invalid() && monitor_rect(h) == Some(r)).then_some(h)
}

fn monitor_rect(h: HMONITOR) -> Option<Rect> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` has its size set; a stale handle only makes the call fail.
    if !unsafe { GetMonitorInfoW(h, &mut info) }.as_bool() {
        return None;
    }
    let m = info.rcMonitor;
    Some(Rect {
        left: m.left,
        top: m.top,
        right: m.right,
        bottom: m.bottom,
    })
}

/// The colours for the monitor `h`: scRGB when HDR is on for it.
fn colours_of(h: HMONITOR) -> Colours {
    let hdr = monitor_rect(h).is_some_and(|bounds| {
        snip_win::monitors().is_ok_and(|l| l.monitors().iter().any(|m| m.hdr && m.bounds == bounds))
    });
    colours(hdr, || snip_capture::sdr_white_level(h.0 as isize))
}

/// True when DWM keeps window `h` cloaked (hidden while still a window); false when the
/// read fails.
fn is_cloaked(h: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes one u32 to the pointer, whose size is given.
    let read = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    read.is_ok() && cloaked != 0
}

/// Now, in the clock of Graphics Capture's `SystemRelativeTime` (QPC, 100 ns).
fn now_ticks() -> Ticks {
    crate::audio::now()
}

fn size_of_rect(r: Rect) -> Size {
    Size {
        w: r.width(),
        h: r.height(),
    }
}

/// Give Stop and the deadline a turn even when Windows keeps filling the pool
/// with unusable frames. A full batch can still have more frames behind it.
struct ReadBatch {
    left: i32,
}

impl ReadBatch {
    fn new() -> Self {
        Self { left: POOL_BUFFERS }
    }

    fn next<T>(&mut self, poll: impl FnOnce() -> Option<T>) -> Option<T> {
        if self.left == 0 {
            return None;
        }
        let frame = poll()?;
        self.left -= 1;
        Some(frame)
    }
}

/// Ends a wait in [`Source::next`] from another thread, without the timer: the wait is on a
/// channel, which wakes at once (a sleep or timeout would wait for the next timer tick, up
/// to 15.6 ms).
pub(crate) struct Interrupter {
    flag: Arc<AtomicBool>,
    wake: mpsc::SyncSender<()>,
}

impl Interrupter {
    /// The current or next wait in `next` returns `None` at once.
    pub(crate) fn interrupt(&self) {
        self.flag.store(true, Ordering::SeqCst);
        // A wake already pending is as good: `next` checks the flag before each wait.
        let _ = self.wake.try_send(());
    }
}

impl Source {
    /// Starts capturing `target`, with the pointer drawn when `pointer` is true.
    pub fn open(
        target: &Target,
        pointer: bool,
        device: &GraphicsDevice,
    ) -> Result<Source, MediaError> {
        Self::open_paced(target, pointer, None, device)
    }

    /// Starts capturing `target`, pacing WGC updates to `fps` when provided and supported
    /// by Windows (`GraphicsCaptureSession::SetMinUpdateInterval`).
    pub(crate) fn open_paced(
        target: &Target,
        pointer: bool,
        fps: Option<u8>,
        device: &GraphicsDevice,
    ) -> Result<Source, MediaError> {
        let err = |context: &'static str| move |e: windows::core::Error| dev_err(context, &e);
        if !GraphicsCaptureSession::IsSupported().map_err(err("GraphicsCaptureSession"))? {
            return Err(MediaError::Unsupported("Windows Graphics Capture"));
        }
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(err("IGraphicsCaptureItemInterop"))?;
        let (kind, item, video, colours) = match target {
            Target::Zone { monitor, rect } => {
                let (monitor, rect): (Rect, Rect) = ((*monitor).into(), (*rect).into());
                if rect.intersect(&monitor) != Some(rect) {
                    return Err(MediaError::Unsupported("the zone is not on its monitor"));
                }
                let handle = monitor_at(monitor).ok_or(MediaError::DisplayLost)?;
                let video = expected_video_size(target);
                let crop = Rect {
                    left: rect.left - monitor.left,
                    top: rect.top - monitor.top,
                    right: rect.left - monitor.left + video.w as i32,
                    bottom: rect.top - monitor.top + video.h as i32,
                };
                // SAFETY: `handle` is a monitor Windows gave moments ago.
                let item: GraphicsCaptureItem =
                    unsafe { interop.CreateForMonitor(handle) }.map_err(err("CreateForMonitor"))?;
                let kind = Kind::Zone {
                    on: handle,
                    monitor,
                    crop,
                };
                (kind, item, video, colours_of(handle))
            }
            Target::Window { hwnd, bounds } => {
                let hwnd = HWND(*hwnd as usize as *mut _);
                // A cloaked window shows nothing, as gone as a closed one: a taskbar jump list
                // picked in Window mode hides itself as the overlay opens.
                // SAFETY: a plain query; any value is accepted.
                if !unsafe { IsWindow(Some(hwnd)) }.as_bool() || is_cloaked(hwnd) {
                    return Err(MediaError::TargetGone);
                }
                // SAFETY: `hwnd` is a window, checked above.
                let item: GraphicsCaptureItem =
                    unsafe { interop.CreateForWindow(hwnd) }.map_err(err("CreateForWindow"))?;
                // The window's size at the start is what Graphics Capture delivers, so its
                // frames are copied, not resampled.
                let size = item.Size().map_err(err("GraphicsCaptureItem::Size"))?;
                let video = window_video(size.Width, size.Height)?;
                let b: Rect = (*bounds).into();
                if even_size(b.size()) != video {
                    tracing::info!(
                        "window capture is {}x{}, Core's bounds {}x{}; the capture's size is used",
                        size.Width,
                        size.Height,
                        b.width(),
                        b.height()
                    );
                }
                // SAFETY: a plain query.
                let on = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                (Kind::Window { hwnd, on }, item, video, colours_of(on))
            }
        };
        if video.w == 0 || video.h == 0 {
            return Err(MediaError::Unsupported("nothing to record"));
        }
        let d3d = device.device().clone();
        let dxgi: IDXGIDevice = d3d.cast().map_err(err("IDXGIDevice"))?;
        // SAFETY: `dxgi` is a live DXGI device.
        let winrt_device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|d| d.cast())
            .map_err(err("CreateDirect3D11DeviceFromDXGIDevice"))?;
        let pool_size = item.Size().map_err(err("GraphicsCaptureItem::Size"))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            pixel_format(colours),
            POOL_BUFFERS,
            pool_size,
        )
        .map_err(err("Direct3D11CaptureFramePool"))?;
        let session = match pool.CreateCaptureSession(&item) {
            Ok(s) => s,
            Err(e) => {
                let _ = pool.Close();
                return Err(dev_err("CreateCaptureSession", &e));
            }
        };
        // Refused on older Windows; the capture still works, with the border or pointer.
        if session.SetIsBorderRequired(false).is_err() {
            tracing::warn!("the capture border cannot be turned off");
        }
        if session.SetIsCursorCaptureEnabled(pointer).is_err() {
            tracing::warn!("the pointer setting was refused (asked {pointer})");
        }
        if let Some(fps) = fps {
            let interval = min_update_interval(fps);
            if session.SetMinUpdateInterval(interval).is_err() {
                tracing::debug!(
                    fps,
                    ticks = interval.Duration,
                    "MinUpdateInterval unavailable"
                );
            }
        }
        // SAFETY: a plain getter on a live device.
        let context = match unsafe { d3d.GetImmediateContext() } {
            Ok(c) => c,
            Err(e) => {
                let _ = session.Close();
                let _ = pool.Close();
                return Err(dev_err("GetImmediateContext", &e));
            }
        };
        let ring = match (0..RING)
            .map(|_| {
                let t = frame_texture(&d3d, video)?;
                let v = target_view(&d3d, &t)?;
                Ok((t, v))
            })
            .collect::<Result<Vec<_>, MediaError>>()
        {
            Ok(r) => r,
            Err(e) => {
                let _ = session.Close();
                let _ = pool.Close();
                return Err(e);
            }
        };
        // Register events only once all fallible D3D setup has succeeded so Source's Drop
        // always unregisters tokens and closes session/pool on any later failure.
        let (wake, woken) = mpsc::sync_channel::<()>(1);
        let frame_wake = wake.clone();
        let interrupt_wake = wake.clone();
        let frame_token = pool
            .FrameArrived(
                &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                    let _ = frame_wake.try_send(());
                    Ok(())
                }),
            )
            .ok();
        let closed = Arc::new(AtomicBool::new(false));
        let closed_flag = Arc::clone(&closed);
        let closed_token = item
            .Closed(
                &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                    closed_flag.store(true, Ordering::SeqCst);
                    let _ = wake.try_send(());
                    Ok(())
                }),
            )
            .ok();
        let watch = Watch::new(matches!(kind, Kind::Window { .. }));
        let source = Source {
            pool,
            session,
            item,
            frame_token,
            closed_token,
            winrt_device,
            device: d3d,
            context,
            converter: None,
            woken,
            interrupt: Arc::new(AtomicBool::new(false)),
            interrupt_wake,
            closed,
            kind,
            colours,
            pool_format: PoolFormat::new(colours),
            pool_size,
            video,
            ring,
            next_slot: 0,
            views: Vec::with_capacity(VIEWS_KEPT),
            last: None,
            watch,
            last_check: None,
            last_paused_copy: None,
        };
        source.session.StartCapture().map_err(err("StartCapture"))?;
        Ok(source)
    }

    /// The video's size: the zone's, or the window's at the start, made even.
    pub fn video_size(&self) -> Size {
        self.video
    }

    /// The next event, waiting up to `timeout_ms`; `None` when nothing happened. While the
    /// window is minimised, captured frames are dropped and a wait that ends gives the last
    /// frame again.
    pub fn next(&mut self, timeout_ms: u32) -> Option<SourceEvent> {
        self.next_after(timeout_ms, None)
    }

    /// Like [`Source::next`], skipping GPU copy and HDR shader work for frames whose
    /// `SystemRelativeTime` is earlier than `min_capture_time` (duplicate frame slots that
    /// the recorder would drop), while still closing each frame and tracking resizes and
    /// monitor moves. The first frame is never skipped.
    pub(crate) fn next_after(
        &mut self,
        timeout_ms: u32,
        min_capture_time: Option<Ticks>,
    ) -> Option<SourceEvent> {
        self.last_paused_copy = None;
        self.next_inner(timeout_ms, false, min_capture_time)
    }

    /// A paused texture cannot be retimestamped as a minimised repeat.
    pub(crate) fn forget_last(&mut self) {
        self.last = None;
    }

    /// Like [`Source::next`] while recording is paused: drains the WGC pool and tracks
    /// window/monitor changes while skipping GPU copy and HDR shader passes on almost all
    /// frames (keeping at most 1 snapshot per [`PAUSED_KEEP_EVERY`]).
    pub(crate) fn next_paused(&mut self, timeout_ms: u32) -> Option<SourceEvent> {
        self.next_inner(timeout_ms, true, None)
    }

    fn next_inner(
        &mut self,
        timeout_ms: u32,
        paused: bool,
        min_capture_time: Option<Ticks>,
    ) -> Option<SourceEvent> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        let mut batch = ReadBatch::new();
        loop {
            if let Some(notice) = self.check() {
                return Some(match notice {
                    Notice::Closed => SourceEvent::TargetClosed,
                    Notice::DisplayLost => SourceEvent::DisplayLost,
                    Notice::Minimised => SourceEvent::TargetMinimised,
                    Notice::Restored => SourceEvent::TargetRestored,
                });
            }
            if let Some(frame) = batch.next(|| self.pool.TryGetNextFrame().ok()) {
                if self.watch.minimised() {
                    // A minimised window's frames hold nothing worth showing.
                    let _ = frame.Close();
                    continue;
                }
                let content = frame.ContentSize();
                if paused
                    && self
                        .last_paused_copy
                        .is_some_and(|t| t.elapsed() < PAUSED_KEEP_EVERY)
                    // Resume may have arrived while waiting or draining. Pass
                    // this frame to the recorder, which checks its timestamp.
                    && !self.interrupt.load(Ordering::SeqCst)
                {
                    let _ = frame.Close();
                    if let Ok(c) = content
                        && let Err(e) = self.follow(c)
                    {
                        tracing::warn!("paused frame pool follow failed: {e}");
                    }
                    continue;
                }
                let time = frame.SystemRelativeTime();
                if !paused
                    && time.as_ref().is_ok_and(|t| {
                        should_skip_frame(self.last.is_some(), min_capture_time, t.Duration)
                    })
                {
                    let _ = frame.Close();
                    if let Ok(c) = content
                        && let Err(e) = self.follow(c)
                    {
                        tracing::warn!("skipped frame pool follow failed: {e}");
                    }
                    continue;
                }
                let made = self.take(&frame, content, time);
                let _ = frame.Close();
                publish_read(&made, &mut self.next_slot, &mut self.last);
                match made {
                    Ok(Some(f)) => {
                        if paused {
                            self.last_paused_copy = Some(Instant::now());
                        }
                        return Some(SourceEvent::Frame(f));
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        tracing::warn!("a captured frame was lost: {e}");
                        continue;
                    }
                }
            }
            if self.interrupt.swap(false, Ordering::SeqCst) {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                if !paused
                    && self.watch.minimised()
                    && let Some(last) = &self.last
                {
                    return Some(SourceEvent::Frame(SourceFrame {
                        capture_time: now_ticks(),
                        ..last.clone()
                    }));
                }
                return None;
            }
            // Sleep only if the pool was empty. After a full batch try again now.
            if batch.left > 0 {
                let _ = self.woken.recv_timeout((deadline - now).min(CHECK_EVERY));
            }
            batch = ReadBatch::new();
        }
    }

    /// A handle another thread uses to end a wait in [`Source::next`] at once.
    pub(crate) fn interrupter(&self) -> Interrupter {
        Interrupter {
            flag: Arc::clone(&self.interrupt),
            wake: self.interrupt_wake.clone(),
        }
    }

    /// Builds the HDR conversion shader now if this capture's monitor is HDR, so the first
    /// frame does not wait for it (the recorder calls this during the countdown).
    pub(crate) fn prepare_converter(&mut self) -> Result<(), MediaError> {
        if matches!(self.colours, Colours::Scrgb { .. }) && self.converter.is_none() {
            self.converter = Some(Converter::new(&self.device)?);
        }
        Ok(())
    }

    /// Ends the capture.
    pub fn close(self) {
        drop(self);
    }

    fn check(&mut self) -> Option<Notice> {
        let closed = self.closed.load(Ordering::Acquire);
        let now = Instant::now();
        if !closed
            && self
                .last_check
                .is_some_and(|t| now.saturating_duration_since(t) < CHECK_EVERY)
        {
            return self.watch.ended();
        }
        self.last_check = Some(now);
        // SAFETY: a plain getter on a live device.
        let device_lost = unsafe { self.device.GetDeviceRemovedReason() }.is_err();
        let (target_present, minimised) = match &self.kind {
            Kind::Zone { on, .. } => (monitor_rect(*on).is_some(), false),
            Kind::Window { hwnd, .. } => {
                // SAFETY: plain query; a closed window's handle only gives false.
                let alive = unsafe { IsWindow(Some(*hwnd)) }.as_bool();
                // SAFETY: plain query on a live window handle.
                let iconic = alive && unsafe { IsIconic(*hwnd) }.as_bool();
                (alive, iconic)
            }
        };
        self.watch.update(Observed {
            item_closed: closed,
            target_present,
            minimised,
            device_lost,
        })
    }

    /// Makes a video frame of a captured one (`None` when it holds nothing to show), then
    /// remakes the pool if the content's size or the window's monitor changed.
    fn take(
        &mut self,
        frame: &Direct3D11CaptureFrame,
        content: windows::core::Result<SizeInt32>,
        time: windows::core::Result<TimeSpan>,
    ) -> Result<Option<SourceFrame>, MediaError> {
        let err = |context: &'static str| move |e: windows::core::Error| dev_err(context, &e);
        let content = content.map_err(err("ContentSize"))?;
        let time = time.map_err(err("SystemRelativeTime"))?.Duration;
        let surface = frame.Surface().map_err(err("Surface"))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(err("IDirect3DDxgiInterfaceAccess"))?;
        // SAFETY: the frame's surface wraps a Direct3D 11 texture, valid until the frame is
        // closed after this call; the work below is queued before that.
        let captured: ID3D11Texture2D =
            unsafe { access.GetInterface() }.map_err(err("GetInterface"))?;
        let made = if content.Width > 0 && content.Height > 0 {
            self.make(&captured, content, time)?
        } else {
            None
        };
        self.follow(content)?;
        Ok(made)
    }

    /// After a frame: the content's size or a captured window's monitor may have changed.
    fn follow(&mut self, content: SizeInt32) -> Result<(), MediaError> {
        let size = if content.Width > 0 && content.Height > 0 {
            content
        } else {
            self.pool_size
        };
        let size_changed = size != self.pool_size;
        let mut want = self.colours;
        match &mut self.kind {
            Kind::Zone { on, .. } => {
                if should_recheck_colours(size_changed, false) {
                    want = colours_of(*on);
                }
            }
            Kind::Window { hwnd, on } => {
                // SAFETY: a plain query.
                let now_on = unsafe { MonitorFromWindow(*hwnd, MONITOR_DEFAULTTONEAREST) };
                let monitor_changed = now_on != *on;
                if should_recheck_colours(size_changed, monitor_changed) {
                    *on = now_on;
                    want = colours_of(now_on);
                }
            }
        }
        self.colours = want;
        self.pool_format
            .update(pixel_format(want), size_changed, || {
                tracing::info!(
                    width = size.Width,
                    height = size.Height,
                    hdr = matches!(want, Colours::Scrgb { .. }),
                    "recreating capture frame pool"
                );
                // Later frames get the new size whole and the new format.
                self.pool
                    .Recreate(&self.winrt_device, pixel_format(want), POOL_BUFFERS, size)
                    .map_err(|e| dev_err("Direct3D11CaptureFramePool::Recreate", &e))?;
                self.pool_size = size;
                self.views.clear();
                Ok(())
            })
    }

    fn make(
        &mut self,
        captured: &ID3D11Texture2D,
        content: SizeInt32,
        time: Ticks,
    ) -> Result<Option<SourceFrame>, MediaError> {
        let desc = texture_desc(captured);
        let shown = Size {
            w: (content.Width as u32).min(desc.Width),
            h: (content.Height as u32).min(desc.Height),
        };
        let full = rect_at(0, 0, self.video);
        let p = match &self.kind {
            Kind::Zone { monitor, crop, .. } => {
                match zone_placement(size_of_rect(*monitor), *crop, shown, self.video) {
                    Some(p) => p,
                    None => return Ok(None),
                }
            }
            Kind::Window { .. } => match place(shown, self.video) {
                Some(p) => p,
                None => return Ok(None),
            },
        };
        // The texture's own format decides: a frame of the old format can arrive just after
        // the pool was remade.
        let white =
            (desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT).then(|| scrgb_white(self.colours));
        let (out, rtv) = self.ring[self.next_slot].clone();
        if p.dst != full {
            // SAFETY: a live view of a frame texture on this device.
            unsafe {
                self.context
                    .ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0])
            };
        }
        if white.is_none() && !p.scaled() {
            let area = D3D11_BOX {
                left: p.src.left as u32,
                top: p.src.top as u32,
                front: 0,
                right: p.src.right as u32,
                bottom: p.src.bottom as u32,
                back: 1,
            };
            // SAFETY: both textures are live BGRA textures on this device; the box lies
            // inside `captured` (checked above) and fits in `out` at the destination.
            unsafe {
                self.context.CopySubresourceRegion(
                    &out,
                    0,
                    p.dst.left as u32,
                    p.dst.top as u32,
                    0,
                    captured,
                    0,
                    Some(&area),
                );
            }
        } else {
            let srv = self.view_of(captured)?;
            if self.converter.is_none() {
                self.converter = Some(Converter::new(&self.device)?);
            }
            if let Some(c) = &self.converter {
                c.draw(&srv, (desc.Width, desc.Height), p.src, &rtv, p.dst, white);
            }
        }
        Ok(Some(SourceFrame {
            texture: out,
            capture_time: time,
            content_size: p.dst.size(),
        }))
    }

    /// A shader view of one of the pool's textures, made once per texture.
    fn view_of(&mut self, t: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView, MediaError> {
        if let Some((_, v)) = self.views.iter().find(|(k, _)| k == t) {
            return Ok(v.clone());
        }
        let v = shader_view(&self.device, t)?;
        if self.views.len() >= VIEWS_KEPT {
            self.views.remove(0);
        }
        // Holding the texture keeps its address from being reused by another one.
        self.views.push((t.clone(), v.clone()));
        Ok(v)
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Some(t) = self.frame_token.take() {
            let _ = self.pool.RemoveFrameArrived(t);
        }
        if let Some(t) = self.closed_token.take() {
            let _ = self.item.RemoveClosed(t);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// One BGRA texture of the video's size that frames are drawn or copied into.
fn frame_texture(device: &ID3D11Device, s: Size) -> Result<ID3D11Texture2D, MediaError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: s.w,
        Height: s.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    // SAFETY: the description is valid and the out pointer lives through the call.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }
        .map_err(|e| dev_err("CreateTexture2D", &e))?;
    t.ok_or(MediaError::Unsupported("no frame texture"))
}

/// The size a window's capture records at: its capture's `w` x `h`, made even. `TooSmall`
/// when no encoder takes that, as for a window that shrank after it was picked (Core and
/// the job's check saw its size at the pick).
fn window_video(w: i32, h: i32) -> Result<Size, MediaError> {
    let video = even_size(Size {
        w: w.max(0) as u32,
        h: h.max(0) as u32,
    });
    if zone_is_recordable(video) {
        Ok(video)
    } else {
        Err(MediaError::TooSmall)
    }
}

/// A copy can succeed but the subsequent pool resize can fail. Only a
/// delivered frame may be repeated on a minimised timeout. Retry failures
/// in the same scratch slot so they cannot overwrite the recorder's last
/// delivered picture, which Stop can still use.
fn publish_read<T: Clone>(
    read: &Result<Option<T>, MediaError>,
    next_slot: &mut usize,
    last: &mut Option<T>,
) {
    match read {
        Ok(Some(frame)) => {
            *next_slot = (*next_slot + 1) % RING;
            *last = Some(frame.clone());
        }
        Ok(None) => {}
        Err(_) => *last = None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_resize_never_repeats_paused_pixels_or_overwrites_the_stop_frame() {
        let mut ring = [0; RING];
        let mut next = 0;
        let mut repeat = None;
        let eligible = next;
        ring[eligible] = b'A';
        publish_read(&Ok(Some(eligible)), &mut next, &mut repeat);
        assert_eq!(repeat, Some(eligible));

        for _ in 0..=RING {
            // The texture was written, then follow failed. No picture reaches
            // the recorder for its pause check, even after a full ring of losses.
            ring[next] = b'B';
            let failed = Err(MediaError::Device(snip_win::WinError::new("Recreate", -1)));
            publish_read(&failed, &mut next, &mut repeat);
            assert_eq!(repeat, None);
            assert_eq!(ring[eligible], b'A');
        }

        ring[next] = b'C';
        publish_read(&Ok(Some(next)), &mut next, &mut repeat);
        publish_read(&Ok(None), &mut next, &mut repeat);
        assert_eq!(repeat.map(|slot| ring[slot]), Some(b'C'));
    }

    /// A window that shrank below what the encoders take after it was picked is refused
    /// as too small, not handed to them to fail (found in review).
    #[test]
    fn a_window_too_small_to_encode_is_refused_as_such() {
        assert!(matches!(window_video(30, 30), Err(MediaError::TooSmall)));
        assert!(matches!(window_video(47, 400), Err(MediaError::TooSmall)));
        assert!(matches!(window_video(400, 47), Err(MediaError::TooSmall)));
        assert_eq!(window_video(48, 48).ok(), Some(Size { w: 48, h: 48 }));
        assert_eq!(window_video(49, 49).ok(), Some(Size { w: 48, h: 48 }));
        assert_eq!(window_video(301, 200).ok(), Some(Size { w: 300, h: 200 }));
    }

    fn sz(w: u32, h: u32) -> Size {
        Size { w, h }
    }

    /// The size a writer is made for ahead of the job is the size the zone records at.
    #[test]
    fn a_zone_s_expected_video_size_is_its_size_made_even() {
        let rect = Rect {
            left: 101,
            top: 200,
            right: 101 + 2565,
            bottom: 200 + 1557,
        };
        let zone = Target::Zone {
            monitor: Rect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2160,
            }
            .into(),
            rect: rect.into(),
        };
        assert_eq!(expected_video_size(&zone), sz(2564, 1556));
        assert_eq!(expected_video_size(&zone), even_size(rect.size()));
        let window = Target::Window {
            hwnd: 1,
            bounds: rect.into(),
        };
        assert_eq!(expected_video_size(&window), sz(2564, 1556));
    }

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn content_is_centred_and_only_scaled_down_to_fit() {
        let frame = sz(800, 600);
        let full = r(0, 0, 800, 600);
        let check = |content, src, dst, scaled| {
            let p = place(content, frame).unwrap_or_else(|| panic!("no placement for {content:?}"));
            assert_eq!((p.src, p.dst), (src, dst), "{content:?}");
            assert_eq!(p.scaled(), scaled, "{content:?}");
        };
        // At native size or smaller, drop an extra odd row or column and copy pixel for pixel.
        check(frame, full, full, false);
        check(sz(801, 601), full, full, false);
        check(
            sz(400, 300),
            r(0, 0, 400, 300),
            r(200, 150, 600, 450),
            false,
        );
        check(sz(300, 601), r(0, 0, 300, 600), r(250, 0, 550, 600), false);
        // Larger inputs leave bars above and below, left and right, or fill the frame.
        check(sz(1600, 600), r(0, 0, 1600, 600), r(0, 150, 800, 450), true);
        check(sz(300, 1200), r(0, 0, 300, 1200), r(325, 0, 475, 600), true);
        check(sz(1600, 1200), r(0, 0, 1600, 1200), full, true);
    }

    #[test]
    fn a_placement_never_leaves_the_frame() {
        for (w, h) in [
            (1, 5000),
            (5000, 1),
            (799, 601),
            (3, 3),
            (803, 599),
            (802, 602),
        ] {
            let p = place(sz(w, h), sz(800, 600)).unwrap();
            let d = p.dst;
            assert!(d.left >= 0 && d.top >= 0 && d.right <= 800 && d.bottom <= 600);
            assert!(!d.is_empty(), "{w}x{h}");
            assert!(p.src.width() <= w && p.src.height() <= h, "{w}x{h}");
            assert!(
                d.width() <= p.src.width() && d.height() <= p.src.height(),
                "{w}x{h}"
            );
        }
        // Empty content is skipped.
        assert_eq!(place(sz(0, 600), sz(800, 600)), None);
    }

    #[test]
    fn a_normal_monitor_gets_bgra_without_reading_its_white() {
        let c = colours(false, || {
            panic!("the white level of a normal monitor is not read")
        });
        assert_eq!(c, Colours::Normal);
        assert_eq!(pixel_format(c), DirectXPixelFormat::B8G8R8A8UIntNormalized);
        assert_eq!(scrgb_white(c), 80.0);
    }

    #[test]
    fn an_hdr_monitor_gets_scrgb_with_its_white() {
        let c = colours(true, || 240.0);
        assert_eq!(c, Colours::Scrgb { white: 240.0 });
        assert_eq!(pixel_format(c), DirectXPixelFormat::R16G16B16A16Float);
        assert_eq!(scrgb_white(c), 240.0);
    }

    fn seen(present: bool, minimised: bool) -> Observed {
        Observed {
            item_closed: false,
            target_present: present,
            minimised,
            device_lost: false,
        }
    }

    #[test]
    fn a_zone_whose_monitor_goes_reports_display_lost_for_good() {
        let mut w = Watch::new(false);
        assert_eq!(w.update(seen(true, false)), None);
        assert_eq!(w.update(seen(false, false)), Some(Notice::DisplayLost));
        // Even if a monitor shows up at that place again.
        assert_eq!(w.update(seen(true, false)), Some(Notice::DisplayLost));
    }

    #[test]
    fn a_closed_item_ends_a_zone_as_display_lost_and_a_window_as_closed() {
        let closed = Observed {
            item_closed: true,
            ..seen(true, false)
        };
        assert_eq!(Watch::new(false).update(closed), Some(Notice::DisplayLost));
        assert_eq!(Watch::new(true).update(closed), Some(Notice::Closed));
    }

    #[test]
    fn a_lost_device_is_display_lost() {
        let lost = Observed {
            device_lost: true,
            ..seen(true, false)
        };
        assert_eq!(Watch::new(true).update(lost), Some(Notice::DisplayLost));
    }

    #[test]
    fn a_minimised_window_reports_each_transition_once_and_can_close() {
        let mut w = Watch::new(true);
        assert_eq!(w.update(seen(true, true)), Some(Notice::Minimised));
        assert_eq!(w.update(seen(true, true)), None);
        assert!(w.minimised());
        assert_eq!(w.update(seen(true, false)), Some(Notice::Restored));
        assert_eq!(w.update(seen(true, false)), None);

        assert_eq!(w.update(seen(true, true)), Some(Notice::Minimised));
        assert_eq!(w.update(seen(false, false)), Some(Notice::Closed));
    }

    #[test]
    fn zone_placement_uses_fast_copy_at_native_resolution_and_fits_after_mode_switch() {
        let monitor = sz(2560, 1440);
        let full_crop = r(0, 0, 2560, 1440);
        let video = sz(2560, 1440);

        // Steady state: 1:1 copy, unscaled.
        let p = zone_placement(monitor, full_crop, monitor, video).unwrap();
        assert_eq!((p.src, p.dst), (full_crop, full_crop));
        assert!(!p.scaled());

        // Stretched 4:3 FSE game (1280x960) on a 16:9 monitor: full frame, pillarboxed to full height.
        let p = zone_placement(monitor, full_crop, sz(1280, 960), video).unwrap();
        assert_eq!(p.src, r(0, 0, 1280, 960));
        assert_eq!(p.dst, r(320, 0, 2240, 1440));
        assert!(p.scaled());

        // Same-aspect lower or higher resolution fills the locked video frame.
        let p = zone_placement(monitor, full_crop, sz(1920, 1080), video).unwrap();
        assert_eq!((p.src, p.dst), (r(0, 0, 1920, 1080), full_crop));
        let p = zone_placement(monitor, full_crop, sz(3840, 2160), video).unwrap();
        assert_eq!((p.src, p.dst), (r(0, 0, 3840, 2160), full_crop));

        // Partial zone: proportional crop across mode switch, letterboxed into locked zone video.
        let partial = r(640, 360, 1920, 1080);
        let partial_video = sz(1280, 720);
        let p = zone_placement(monitor, partial, monitor, partial_video).unwrap();
        assert_eq!((p.src, p.dst), (partial, r(0, 0, 1280, 720)));
        assert!(!p.scaled());

        let p = zone_placement(monitor, partial, sz(1280, 960), partial_video).unwrap();
        assert_eq!(p.src, r(320, 240, 960, 720));
        assert_eq!(p.dst, r(160, 0, 1120, 720));
        assert!(p.scaled());

        // Empty shown frame is skipped cleanly.
        assert_eq!(zone_placement(monitor, full_crop, sz(0, 960), video), None);
    }

    #[test]
    fn min_update_interval_paces_capture_without_undershooting_target_fps() {
        // At these rates half a frame is a whole number of refreshes. The wait ends clear of
        // the refresh before it and of the one that delivers, which comes at half a frame:
        // timing noise never makes it one refresh more or less.
        for fps in [30_i64, 60] {
            let interval = min_update_interval(fps as u8).Duration;
            for hz in [120, 240, 360, 480] {
                // In ticks times `hz`, so nothing is rounded.
                let delivers = hz / (fps * 2) * TICKS_PER_SECOND;
                let after = interval * hz - (delivers - TICKS_PER_SECOND);
                let before = delivers - interval * hz;
                let quarter_ms = 2_500 * hz;
                assert!(after > quarter_ms, "{fps} fps at {hz} Hz: {after}");
                assert!(before > quarter_ms, "{fps} fps at {hz} Hz: {before}");
            }
        }
        assert!(min_update_interval(240).Duration >= MIN_UPDATE_INTERVAL_TICKS);
        // Defensive: fps = 0 never panics or divides by zero.
        assert_eq!(min_update_interval(0).Duration, TICKS_PER_SECOND * 9 / 20);
    }

    #[test]
    fn a_full_pool_yields_to_stop_and_a_timeout_before_checking_for_more() {
        let mut batch = ReadBatch::new();
        for n in 0..POOL_BUFFERS {
            assert_eq!(batch.next(|| Some(n)), Some(n));
        }
        assert_eq!(
            batch.next(|| -> Option<i32> { panic!("read past the pool") }),
            None
        );
        assert_eq!(batch.left, 0);

        // An empty pool can sleep. A new batch can still read the next picture.
        let mut batch = ReadBatch::new();
        assert_eq!(batch.next(|| None::<i32>), None);
        assert!(batch.left > 0);
        assert_eq!(batch.next(|| Some(7)), Some(7));
    }

    #[test]
    fn duplicate_slot_skip_never_drops_first_frame_and_respects_boundary() {
        // First frame (`has_last == false`) is never skipped even if earlier than min time.
        assert!(!should_skip_frame(false, Some(100_000), 0));
        assert!(!should_skip_frame(false, Some(100_000), 99_999));
        // Without a slot floor, nothing is skipped.
        assert!(!should_skip_frame(true, None, 0));
        // Duplicate-slot frames strictly before `min_capture_time` skip GPU copy/shader work.
        assert!(should_skip_frame(true, Some(100_000), 99_999));
        assert!(!should_skip_frame(true, Some(100_000), 100_000));
        assert!(!should_skip_frame(true, Some(100_000), 120_000));
    }

    #[test]
    fn a_failed_colour_switch_retries_without_losing_same_size_frames() {
        let sdr = Colours::Normal;
        let hdr = Colours::Scrgb { white: 180.0 };
        for (old, new) in [(sdr, hdr), (hdr, sdr)] {
            let mut pool = PoolFormat::new(old);
            let wanted = pixel_format(new);
            let fail = || Err(MediaError::Unsupported("pool unavailable"));
            assert!(pool.update(wanted, false, fail).is_ok());
            assert_eq!(pool.active, pixel_format(old));
            assert!(pool.retry_at.is_some());

            // While the retry is pending, don't rebuild on every frame.
            pool.retry_at = Some(Instant::now() + Duration::from_secs(3600));
            assert!(
                pool.update(wanted, false, || panic!("retried at once"))
                    .is_ok()
            );
            // A resize still has to take effect at once or report the failure.
            assert!(pool.update(wanted, true, fail).is_err());
            assert_eq!(pool.active, pixel_format(old));
            pool.retry_at = Some(Instant::now());
            assert!(pool.update(wanted, false, || Ok(())).is_ok());
            assert_eq!(pool.active, wanted);
            assert!(pool.retry_at.is_none());
            assert!(
                pool.update(wanted, false, || panic!("already switched"))
                    .is_ok()
            );

            // A move back to the working display cancels the retry.
            assert!(pool.update(pixel_format(old), false, fail).is_ok());
            assert!(pool.update(wanted, false, || panic!("moved back")).is_ok());
            assert!(pool.retry_at.is_none());
        }
    }

    #[test]
    fn colour_recheck_only_triggers_on_size_or_monitor_change() {
        assert!(!should_recheck_colours(false, false));
        assert!(should_recheck_colours(true, false));
        assert!(should_recheck_colours(false, true));
        assert!(should_recheck_colours(true, true));
    }
}
