//! Freezing every monitor into textures on the caller's Direct3D device.
//!
//! Each monitor is captured on its own, trying the allowed methods in order. Desktop
//! Duplication is only tried for monitors driven by the device's adapter, and its session lives
//! for one call only. Every kept texture is BGRA8 with normal colours: an HDR monitor's picture
//! is converted once, here.
//!
//! When Desktop Duplication's picture may hold the pointer, the next methods run on a worker
//! thread ([`crate::clean`]) if allowed. [`freeze_quick_with_defer`] returns with that picture
//! and the pointer-free one replaces it when it arrives ([`Frozen::take_clean`], [`Frozen::settle`]).

mod pointer;

use std::fmt;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use snip_geometry::{Layout, MonitorId, Rect};
use snip_win::WinError;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{
    E_ACCESSDENIED, E_NOINTERFACE, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, POINT,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION,
    DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_DENIED, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_SESSION_DISCONNECTED,
    DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_ERROR_WAS_STILL_DRAWING,
    DXGI_OUTDUPL_FRAME_INFO, IDXGIDevice, IDXGIOutput, IDXGIOutput5, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HDC, HMONITOR,
    MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromPoint, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface};

use crate::clean::{self, CleanParts, CleanSlot, Job, Notify};
use crate::hdr::HalfToSrgb8;
use crate::patch::{CleanFit, PointerAt, box_of, copy_parts, outside_agrees, ring_around};
use crate::staging;
use crate::warm::{SparePictures, WarmDuplication, take_picture};
use crate::{CaptureError, Method};

/// The formats a Desktop Duplication session hands frames in: normal colours, and
/// half-float for a monitor in HDR.
pub(crate) const DUPLICATION_FORMATS: [DXGI_FORMAT; 2] =
    [DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT];
/// How long a fresh capture session may take to deliver its first frame.
const FRAME_WAIT: Duration = Duration::from_secs(1);
/// How long the graphics card may take to finish a copy.
const GPU_WAIT: Duration = Duration::from_secs(1);
/// How long a capture waits for a pointer-free picture still being fetched
/// ([`Frozen::settle`]): the worker's Graphics Capture session gets [`FRAME_WAIT`], then the
/// screen copy is tried.
const CLEAN_WAIT: Duration = Duration::from_millis(1250);
/// The SDR white level Windows uses by default, and here when it cannot be read.
const DEFAULT_SDR_WHITE_NITS: f32 = 80.0;

/// Every monitor of a layout as it was at one moment, kept on the graphics card.
///
/// Each monitor's texture lives on the device given to [`freeze`], is
/// `DXGI_FORMAT_B8G8R8A8_UNORM` with shader-resource binding, has the monitor's size, and holds
/// normal (SDR) colours. Its alpha channel carries no meaning: draw it as opaque.
pub struct Frozen {
    layout: Layout,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    monitors: Vec<FrozenMonitor>,
}

struct FrozenMonitor {
    id: MonitorId,
    bounds: Rect,
    texture: ID3D11Texture2D,
    staged_frame: staging::Frame,
    method: Method,
    hdr: bool,
    duplication_pointer: Option<DuplicationPointer>,
    pointer_in_picture: bool,
    pointer_avoided: bool,
    /// Only for a screenshot that includes a visible pointer on this monitor.
    cursor: Option<Box<pointer::Layer>>,
    clean: Clean,
    /// How the pointer-free picture was used, once it was.
    clean_fit: Option<CleanFit>,
    timing: FreezeTiming,
}

/// Where one monitor's freeze spent its time, for the log ([`FreezeNote::timing`]). Each
/// step is `None` when it did not run; a step that ran twice (a Desktop Duplication session
/// lost and made again) counts both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FreezeTiming {
    /// A Desktop Duplication session made ahead ([`WarmDuplication`]) delivered the frame:
    /// no session was made here.
    pub warm: bool,
    /// A session made ahead was there but failed; a new one was made, as without it.
    pub warm_failed: bool,
    /// Making the Desktop Duplication session (`DuplicateOutput1`).
    pub session: Option<Duration>,
    /// From the session to its first frame with a desktop image (`AcquireNextFrame`).
    pub first_frame: Option<Duration>,
    /// Copying Desktop Duplication's frame into the kept texture (and converting HDR).
    pub copy: Option<Duration>,
    /// The frame was copied into a texture made ahead with the session
    /// ([`WarmDuplication::make_pictures`]).
    pub picture_ahead: bool,
    /// Desktop Duplication's frame was HDR (half-float) and converted to normal colours.
    pub hdr: bool,
    /// Graphics Capture, whole, when it ran here rather than on the worker.
    pub graphics_capture: Option<Duration>,
    /// The screen copy, whole.
    pub screen_copy: Option<Duration>,
    /// The whole monitor.
    pub total: Duration,
}

/// Adds `d` to a step's time.
fn add(step: &mut Option<Duration>, d: Duration) {
    *step = Some(step.unwrap_or_default() + d);
}

/// A duration in milliseconds, for the log.
pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// A monitor's pointer-free picture, when the one kept first may hold the pointer.
enum Clean {
    /// The picture kept is final.
    NotNeeded,
    /// The worker fetches it; `since` is when the first picture was kept.
    Pending {
        slot: Arc<CleanSlot>,
        since: Instant,
        /// The original shape to draw once a trustworthy background arrives.
        snapshot: Option<Rc<snip_win::CursorImage>>,
    },
    /// It replaced the first picture this long after that one was kept.
    Replaced(Duration),
    /// None delivered or needed before the final copy. The first picture stays.
    NotDelivered,
}

/// How to collect pointer-free pictures while the overlay is visible.
#[derive(Debug, Clone, Copy)]
pub enum CleanRequest {
    /// Collect all replies, expiring only monitors needed by a blocked reader.
    Poll(Option<Rect>),
    /// Wait for pending pictures up to their original deadlines.
    Wait,
    /// Wait only on monitors touching these pixels. Collect other replies
    /// that are already in, leaving the rest pending for later tools.
    WaitIn(Rect),
}

/// What became of a monitor's pointer-free picture, for the log ([`FreezeNote::clean`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanPicture {
    /// The first picture was final: it could not hold the pointer, or no later method was
    /// allowed.
    NotNeeded,
    /// Still being fetched: the picture shown may hold the pointer for now.
    Pending,
    /// It replaced the first picture this long after that one was kept.
    Replaced(Duration),
    /// None delivered or needed before the final copy. The picture may hold the pointer.
    NotDelivered,
}

impl CleanPicture {
    /// Milliseconds from the first picture to the pointer-free one that replaced it.
    pub fn ms(self) -> Option<f64> {
        match self {
            CleanPicture::Replaced(after) => Some(after.as_secs_f64() * 1000.0),
            _ => None,
        }
    }
}

impl FrozenMonitor {
    /// Only a settled monitor can share the background of an analysis read.
    fn read_frame(&self, part: Rect, clean: bool) -> staging::Read<'_> {
        if matches!(self.clean, Clean::Pending { .. }) {
            return staging::Read::Independent;
        }
        if !clean && let Some(p) = self.cursor.as_ref().and_then(|c| c.drawn_in(part)) {
            return match self.staged_frame.get() {
                Some(&id) => staging::Read::WithPointer(id, pointer::area(p, self.bounds)),
                None => staging::Read::Independent,
            };
        }
        staging::Read::Background(&self.staged_frame)
    }

    fn clean_note(&self) -> CleanPicture {
        match self.clean {
            Clean::NotNeeded => CleanPicture::NotNeeded,
            Clean::Pending { .. } => CleanPicture::Pending,
            Clean::Replaced(after) => CleanPicture::Replaced(after),
            Clean::NotDelivered => CleanPicture::NotDelivered,
        }
    }

    /// True if this poll or wait resolved the pending picture.
    fn resolve_clean(
        &mut self,
        gpu: &Gpu<'_>,
        request: CleanRequest,
        bind: &mut impl FnMut(MonitorId, &ID3D11Texture2D) -> bool,
    ) -> bool {
        let Clean::Pending {
            slot,
            since,
            snapshot,
        } = &self.clean
        else {
            return false;
        };
        let since = *since;
        let outcome = match request {
            CleanRequest::WaitIn(area) if self.bounds.intersect(&area).is_none() => {
                let Some(reply) = slot.take() else {
                    return false;
                };
                Some(reply)
            }
            CleanRequest::Wait | CleanRequest::WaitIn(_) => slot.wait_take(since + CLEAN_WAIT),
            CleanRequest::Poll(needed) => match slot.take() {
                Some(r) => Some(r),
                None if needed.is_some_and(|area| self.bounds.intersect(&area).is_some())
                    && since.elapsed() >= CLEAN_WAIT =>
                {
                    None
                }
                None => return false,
            },
        };
        let outcome = outcome.map(|r| {
            r.and_then(|(method, shot, parts)| Ok((method, finish_shot(gpu, shot)?, parts)))
        });
        match outcome {
            Some(Ok((method, shot, parts))) => {
                let mut fit = self.fit_clean(parts);
                if let CleanFit::Kept(_) = fit {
                    // The first picture stays, pointer and all, rather than a wrong patch.
                    self.clean_fit = Some(fit);
                    self.clean = Clean::NotDelivered;
                    return true;
                }
                // A failed draw must not erase the only copy of an embedded
                // pointer. Even an in-place patch covers the full snapshot.
                let prepared = if let (Some(layer), Some(image)) = (&mut self.cursor, snapshot) {
                    let Some(views) = layer.prepare(gpu, self.bounds, &shot.texture, image) else {
                        self.clean_fit = Some(CleanFit::Kept("pointer drawing failed"));
                        self.clean = Clean::NotDelivered;
                        return true;
                    };
                    Some((layer, views))
                } else {
                    None
                };
                // Use the same settled picture for display, analysis and delivery.
                if let CleanFit::Pointer(parts) = fit
                    && let Err(why) = copy_parts(gpu.context, &self.texture, &shot.texture, &parts)
                {
                    fit = CleanFit::Whole(why);
                }
                if matches!(fit, CleanFit::Whole(_)) {
                    if bind(self.id, &shot.texture) {
                        self.texture = shot.texture;
                    } else {
                        // The renderer still has a view of the first texture.
                        // Fill that one instead, with the same checks as a patch.
                        let whole = Rect {
                            right: self.bounds.width() as i32,
                            bottom: self.bounds.height() as i32,
                            ..Rect::default()
                        };
                        if let Err(why) = copy_parts(
                            gpu.context,
                            &self.texture,
                            &shot.texture,
                            &[whole, Rect::default()],
                        ) {
                            self.clean_fit = Some(CleanFit::Kept(why));
                            self.clean = Clean::NotDelivered;
                            return true;
                        }
                    }
                }
                if let Some((layer, views)) = prepared {
                    layer.install(gpu.context, self.bounds, &self.texture, views);
                }
                self.clean_fit = Some(fit);
                self.method = method;
                self.hdr |= shot.hdr;
                self.pointer_in_picture = false;
                self.pointer_avoided = true;
                // No crop of the replacement may reuse an earlier background.
                self.staged_frame.take();
                self.clean = Clean::Replaced(since.elapsed());
            }
            // A capture with the pointer beats none: the first picture stays.
            Some(Err(_)) | None => self.clean = Clean::NotDelivered,
        }
        true
    }
}

impl FrozenMonitor {
    /// Check the worker's choice against the actual cursor before modifying the first picture.
    fn fit_clean(&self, parts: CleanParts) -> CleanFit {
        let parts = match parts {
            Ok(_) if self.hdr => return CleanFit::Whole("HDR monitor"),
            Ok(parts) => parts,
            Err(fit) => return fit,
        };
        // A driver animation frame can be larger than the shape used to
        // estimate the patch. Redrawing over ink outside it can undo an XOR
        // pointer. Each possible position gets a complete patch, never tiles.
        if let Clean::Pending {
            snapshot: Some(image),
            ..
        } = &self.clean
            && let Some(ink) = image.bounds().intersect(&self.bounds)
            && !parts.iter().any(|r| {
                r.translate(self.bounds.left, self.bounds.top)
                    .intersect(&ink)
                    == Some(ink)
            })
        {
            return CleanFit::Kept("pointer extends outside the clean patch");
        }
        CleanFit::Pointer(parts)
    }
}

/// How long [`check_parts`] waits for the graphics card to copy the boxes it compares.
const COMPARE_WAIT: Duration = Duration::from_millis(100);

/// `parts` of the pointer-free picture `clean` to copy into the frozen one, `frozen` (both
/// the monitor's size), when `clean` still shows what `frozen` does around them outside the
/// pointer's `footprints` ([`outside_agrees`]); else how `clean` is used instead. A part
/// pasted from a picture that differs there would show a hole where a window was (one
/// Windows Graphics Capture leaves out) or a square of a screen that changed in between: the
/// first picture stays then, pointer and all ([`CleanFit::Kept`]).
///
/// For the clean worker, off the thread that draws the overlay: only the few small boxes
/// around the parts are read back, copies and maps are single calls on the shared context,
/// and the maps are polled without waiting (`D3D11_MAP_FLAG_DO_NOT_WAIT`), so the overlay's
/// thread never waits on this.
pub(crate) fn check_parts(
    gpu: &Gpu<'_>,
    frozen: &ID3D11Texture2D,
    clean: &ID3D11Texture2D,
    parts: [Rect; 2],
    footprints: [Rect; 2],
) -> CleanParts {
    let (mut a, mut b) = (
        D3D11_TEXTURE2D_DESC::default(),
        D3D11_TEXTURE2D_DESC::default(),
    );
    // SAFETY: plain getters with valid out pointers.
    unsafe {
        frozen.GetDesc(&mut a);
        clean.GetDesc(&mut b);
    }
    if (a.Width, a.Height, a.Format) != (b.Width, b.Height, b.Format)
        || a.Format != DXGI_FORMAT_B8G8R8A8_UNORM
    {
        return Err(CleanFit::Whole("the pictures differ in size or format"));
    }
    match compare_outside(gpu, frozen, clean, (a.Width, a.Height), &parts, &footprints) {
        Ok(true) => Ok(parts),
        Ok(false) => Err(CleanFit::Kept("the screen around the pointer changed")),
        Err(_) => Err(CleanFit::Kept("the pictures could not be compared")),
    }
}

/// [`check_parts`]'s comparison of two BGRA8 textures of `size`.
fn compare_outside(
    gpu: &Gpu<'_>,
    frozen: &ID3D11Texture2D,
    clean: &ID3D11Texture2D,
    (w, h): (u32, u32),
    parts: &[Rect; 2],
    footprints: &[Rect; 2],
) -> Result<bool, CaptureError> {
    let mut staged = Vec::with_capacity(parts.len());
    for part in parts.iter().filter(|r| !r.is_empty()) {
        let outer = ring_around(*part, w, h);
        let Some(area) = box_of(outer, w, h) else {
            continue;
        };
        let (Some(a), Some(b)) = (
            gpu.stage(frozen, &area, DXGI_FORMAT_B8G8R8A8_UNORM)?,
            gpu.stage(clean, &area, DXGI_FORMAT_B8G8R8A8_UNORM)?,
        ) else {
            continue;
        };
        staged.push((outer, a, b));
    }
    // SAFETY: plain call: sends the copies to the graphics card, which a map that does not
    // wait would not do.
    unsafe { gpu.context.Flush() };
    let until = Instant::now() + COMPARE_WAIT;
    for (outer, a, b) in &staged {
        let (a, b) = (map_by(a, until)?, map_by(b, until)?);
        if !outside_agrees(
            (a.data(), a.pitch()),
            (b.data(), b.pitch()),
            *outer,
            footprints,
        ) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Maps `staged` once the graphics card has copied it, asking without waiting until `until`.
fn map_by(staged: &Staged, until: Instant) -> Result<Mapped, CaptureError> {
    let started = Instant::now();
    loop {
        if let Some(m) = staged.map(false)? {
            return Ok(m);
        }
        let now = Instant::now();
        if now >= until {
            return Err(CaptureError::Unsupported);
        }
        if now.saturating_duration_since(started) < Duration::from_millis(2) {
            std::thread::yield_now();
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Frozen {
    /// The layout the screen was frozen with.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The method used. When monitors needed different methods, the one furthest down the
    /// fallback order ([`Method::ALL`]).
    pub fn method(&self) -> Method {
        self.monitors
            .iter()
            .map(|m| m.method)
            .max()
            .unwrap_or(Method::Duplication)
    }

    /// How each monitor was frozen, in layout order.
    pub fn notes(&self) -> Vec<FreezeNote> {
        self.monitors
            .iter()
            .map(|m| FreezeNote {
                monitor: m.id,
                method: m.method,
                duplication_pointer: m.duplication_pointer,
                pointer_in_picture: m.pointer_in_picture,
                pointer_avoided: m.pointer_avoided,
                clean: m.clean_note(),
                clean_fit: m.clean_fit,
                timing: m.timing,
            })
            .collect()
    }

    /// Some monitor's pointer-free picture is still being fetched. Until
    /// it is in, that monitor's picture may hold the pointer. Take it with
    /// [`Frozen::take_clean`] while it is only shown, and [`Frozen::settle`] before keeping
    /// a result from affected pixels. The worker captures the live screen, so a window put over it
    /// must be left out of captures (`WDA_EXCLUDEFROMCAPTURE`) or it would be in the picture.
    pub fn clean_pending(&self) -> bool {
        self.monitors
            .iter()
            .any(|m| matches!(m.clean, Clean::Pending { .. }))
    }

    /// Could any monitor touching these pixels still be replaced? Until the worker
    /// replies even a small pointer can require a new picture of the whole monitor.
    /// Previews can refresh. A result we keep must wait.
    pub fn clean_pending_in(&self, bounds: Rect) -> bool {
        self.monitors.iter().any(|m| {
            matches!(m.clean, Clean::Pending { .. }) && m.bounds.intersect(&bounds).is_some()
        })
    }

    /// Has `notify` called, on the worker thread, as each pending pointer-free picture comes
    /// in or is given up; at once for one already in. Then call [`Frozen::take_clean`] on
    /// this frozen screen's own thread.
    pub fn notify_clean(&self, notify: impl Fn() + Send + Sync + 'static) {
        let notify: Notify = Arc::new(notify);
        for m in &self.monitors {
            if let Clean::Pending { slot, .. } = &m.clean {
                slot.on_put(Arc::clone(&notify));
            }
        }
    }

    /// Collect ready pictures without waiting or giving up on a late worker.
    /// The returned monitors have settled. Rebuild any views of replaced pictures.
    pub fn take_clean(&mut self) -> Vec<MonitorId> {
        self.take_clean_for(None)
    }

    /// Like [`Frozen::take_clean`], but let a blocked reader use the original
    /// picture after the deadline on monitors touching `needed`.
    pub fn take_clean_for(&mut self, needed: Option<Rect>) -> Vec<MonitorId> {
        self.collect_clean(CleanRequest::Poll(needed), None, |_, _| true)
    }

    /// Collect pictures for an overlay with live views into the monitor textures.
    /// Before replacing a whole texture, ask the renderer to bind the new one.
    /// Return false from `bind` to keep the existing view and update its pixels
    /// in place. A patch always uses the existing view. Repaint every replaced
    /// monitor in the returned list after this call, never inside `bind`.
    pub fn refresh_display(
        &mut self,
        request: CleanRequest,
        bind: impl FnMut(MonitorId, &ID3D11Texture2D) -> bool,
    ) -> Vec<MonitorId> {
        self.collect_clean(request, None, bind)
    }

    /// Waits for every pending pointer-free picture, each until [`CLEAN_WAIT`] after its
    /// first picture was kept; a monitor whose picture does not come by then keeps the
    /// first one (a capture with the pointer beats none). Returns the monitors settled, as
    /// [`Frozen::take_clean`] does.
    pub fn settle(&mut self) -> Vec<MonitorId> {
        self.collect_clean(CleanRequest::Wait, None, |_, _| true)
    }

    /// Wait for every monitor used by the final screenshot, including those
    /// showing the pointer. Discard pending answers outside the capture.
    /// Use [`Frozen::settle`] instead if analysis or a tool change can follow.
    pub fn settle_for_output(&mut self, bounds: Rect) -> Vec<MonitorId> {
        self.collect_clean(CleanRequest::Wait, Some(bounds), |_, _| true)
    }

    fn collect_clean(
        &mut self,
        request: CleanRequest,
        output: Option<Rect>,
        mut bind: impl FnMut(MonitorId, &ID3D11Texture2D) -> bool,
    ) -> Vec<MonitorId> {
        let gpu = Gpu {
            device: &self.device,
            context: &self.context,
            owns_context: true,
        };
        self.monitors
            .iter_mut()
            .filter_map(|m| {
                if !matches!(m.clean, Clean::Pending { .. }) {
                    return None;
                }
                if output.is_some_and(|bounds| m.bounds.intersect(&bounds).is_none()) {
                    // Dropping the slot can also cancel a queued worker job.
                    m.clean = Clean::NotDelivered;
                    return None;
                }
                m.resolve_clean(&gpu, request, &mut bind).then_some(m.id)
            })
            .collect()
    }

    /// Monitor `m`'s frozen picture, for drawing, or `None` if `m` is not in the layout.
    /// Use it only as a source. Reads may share an earlier copy of the same pixels.
    pub fn texture(&self, m: MonitorId) -> Option<&ID3D11Texture2D> {
        self.monitors.iter().find(|f| f.id == m).map(|f| &f.texture)
    }

    /// Retire this picture for reuse on the next freeze. Submit every draw and
    /// read using the textures (including any cloned views) before that freeze.
    /// The queued reads already have independent staging storage. Dropping a
    /// Frozen normally never makes its textures available for reuse.
    pub fn into_pictures(self) -> Option<SparePictures> {
        let pictures = self
            .layout
            .monitors()
            .iter()
            .zip(self.monitors)
            .filter(|(m, f)| {
                m.id == f.id
                    && m.bounds == f.bounds
                    && f.method == Method::Duplication
                    && !f.hdr
                    && !m.hdr
                    && !f.pointer_in_picture
                    && matches!(f.clean, Clean::NotNeeded)
                    // Across a seam, a late answer may be ignored once
                    // another monitor reports the pointer separately. The
                    // worker can still be examining the original texture.
                    && !f.duplication_pointer.is_some_and(|p| p.in_picture())
            })
            .map(|(m, f)| (m.clone(), f.texture))
            .collect();
        SparePictures::new(self.device, pictures)
    }

    /// Stage the parts of `bounds` on each monitor. Text, colours and edge detection
    /// use the original pixels even while the overlay shows the screenshot pointer.
    pub(crate) fn stage_parts(
        &self,
        bounds: Rect,
        clean: bool,
    ) -> Result<Vec<(Rect, Staged)>, CaptureError> {
        let gpu = self.gpu();
        let mut parts = Vec::new();
        for (index, m) in self.monitors.iter().enumerate() {
            let Some(part) = m.bounds.intersect(&bounds) else {
                continue;
            };
            let area = pointer::area(part, m.bounds);
            // Only a final screenshot can use two large parts without a later
            // read of this freeze. Reordering an analysis can evict a useful
            // background on the next drag. Speculative drags fit in 1 MiB total.
            let last = match &self.monitors[index + 1..] {
                [next] if !clean => next
                    .bounds
                    .intersect(&bounds)
                    .filter(|r| staging::large_bgra(*r))
                    .and_then(|r| next.read_frame(r, clean).exact()),
                _ => None,
            };
            if let Some(staged) = gpu.stage_part(
                &m.texture,
                &area,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                m.read_frame(part, clean),
                clean && part == m.bounds,
                last,
            )? {
                // A match is already clean and can start at a nonzero offset.
                if clean
                    && staged.pending
                    && let Some(c) = &m.cursor
                {
                    c.clean_read(gpu.context, &staged.texture, part);
                }
                parts.push((part, staged));
            }
        }
        if parts.iter().any(|(_, staged)| staged.pending) {
            self.flush();
        }
        Ok(parts)
    }

    /// Sends the queued work to the graphics card without waiting for it, so staged copies
    /// get done while nobody waits on them.
    pub(crate) fn flush(&self) {
        // SAFETY: a plain call on the immediate context, on its own thread.
        unsafe { self.context.Flush() };
    }

    fn gpu(&self) -> Gpu<'_> {
        Gpu {
            device: &self.device,
            context: &self.context,
            owns_context: true,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Frozen {
    /// A frozen screen made of `pictures`, one per monitor of `layout` in its order, each the
    /// size of its monitor: for tests that must not capture the real screen. The textures are
    /// on `device` like those of [`freeze`]; [`Frozen::method`] reports `ScreenCopy`.
    pub fn from_pictures(
        device: &ID3D11Device,
        layout: &Layout,
        pictures: &[snip_geometry::Bitmap],
    ) -> Result<Frozen, CaptureError> {
        if pictures.len() != layout.monitors().len() {
            return Err(CaptureError::Unsupported);
        }
        // SAFETY: a plain getter on a valid device.
        let context = unsafe { device.GetImmediateContext() }
            .map_err(|e| capture_error("GetImmediateContext", &e))?;
        let gpu = Gpu {
            device,
            context: &context,
            owns_context: true,
        };
        let mut monitors = Vec::with_capacity(pictures.len());
        for (m, picture) in layout.monitors().iter().zip(pictures) {
            let size = m.bounds.size();
            if picture.size != size {
                return Err(CaptureError::Unsupported);
            }
            let texture = gpu.texture(
                size.w,
                size.h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Use::Shown,
                Some(&picture.bgra),
            )?;
            monitors.push(FrozenMonitor {
                id: m.id,
                bounds: m.bounds,
                texture,
                staged_frame: staging::Frame::new(),
                method: Method::ScreenCopy,
                hdr: false,
                duplication_pointer: None,
                pointer_in_picture: false,
                pointer_avoided: false,
                cursor: None,
                clean: Clean::NotNeeded,
                clean_fit: None,
                timing: FreezeTiming::default(),
            });
        }
        Ok(Frozen {
            layout: layout.clone(),
            device: device.clone(),
            context,
            monitors,
        })
    }

    /// Emulate a game frame with a possible embedded pointer and no clean job.
    pub fn keep_immediate_pointer(&mut self, index: usize) {
        let m = &mut self.monitors[index];
        m.method = Method::Duplication;
        m.pointer_in_picture = true;
        m.clean = Clean::NotNeeded;
    }

    /// Move the worker's deadline into the past without posting a notification.
    pub fn expire_clean_for_test(&mut self, index: usize) {
        if let Clean::Pending { since, .. } = &mut self.monitors[index].clean {
            *since -= CLEAN_WAIT;
        }
    }

    /// Makes the picture of the monitor at `index` (layout order) one that may hold the
    /// pointer, replaced by `clean` (the monitor's size) `after` this call, as a freeze
    /// whose pointer-free picture comes from the worker; with `clean` `None`, none comes
    /// then.
    pub fn clean_later(
        &mut self,
        index: usize,
        clean: Option<snip_geometry::Bitmap>,
        after: Duration,
    ) -> Result<(), CaptureError> {
        self.clean_later_with(index, clean, Some(after), Err("no pointer told"))
    }

    /// [`Frozen::clean_later`] with a picture that comes as [`Frozen::settle`] begins to wait
    /// for it, and never to one who does not wait: no time to get right in a test.
    pub fn clean_when_waited_for(
        &mut self,
        index: usize,
        clean: snip_geometry::Bitmap,
    ) -> Result<(), CaptureError> {
        self.clean_later_with(index, Some(clean), None, Err("no pointer told"))
    }

    /// [`Frozen::clean_later`] for a pointer that covered `part` (the monitor's own
    /// pixels): only that part of `clean` is copied in, as for a pointer Windows drew.
    /// With `None`, the picture arrives as [`Frozen::settle`] begins waiting.
    pub fn clean_later_over(
        &mut self,
        index: usize,
        clean: snip_geometry::Bitmap,
        after: impl Into<Option<Duration>>,
        part: Rect,
    ) -> Result<(), CaptureError> {
        self.clean_later_with(
            index,
            Some(clean),
            after.into(),
            Ok([part, Rect::default()]),
        )
    }

    /// `after` this call, or with `None` once it is waited for.
    fn clean_later_with(
        &mut self,
        index: usize,
        clean: Option<snip_geometry::Bitmap>,
        after: Option<Duration>,
        parts: Result<[Rect; 2], &'static str>,
    ) -> Result<(), CaptureError> {
        let m = self
            .monitors
            .get_mut(index)
            .ok_or(CaptureError::Unsupported)?;
        let frozen = m.texture.clone();
        let slot = CleanSlot::new();
        // Like the worker, use a whole HDR picture without comparing an SDR patch.
        let parts = if m.hdr { Err("HDR monitor") } else { parts };
        let size = m.bounds.size();
        let device = self.device.clone();
        let fill = move |slot: &CleanSlot| {
            let shot = clean.ok_or(CaptureError::Unsupported).and_then(|picture| {
                // SAFETY: a plain getter; only the device is used here, which is free-threaded.
                let context = unsafe { device.GetImmediateContext() }
                    .map_err(|e| capture_error("GetImmediateContext", &e))?;
                let gpu = Gpu {
                    device: &device,
                    context: &context,
                    owns_context: false,
                };
                let texture = gpu.texture(
                    size.w,
                    size.h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    Use::Shown,
                    Some(&picture.bgra),
                )?;
                // As the worker does, with the pointer anywhere in its part.
                let parts = parts
                    .map_err(CleanFit::Whole)
                    .and_then(|p| check_parts(&gpu, &frozen, &texture, p, p));
                Ok((
                    Method::GraphicsCapture,
                    Shot {
                        texture,
                        hdr: false,
                        pointer: None,
                        cursor_drawn: false,
                        unconverted: None,
                    },
                    parts,
                ))
            });
            slot.put(shot);
        };
        match after {
            Some(after) => {
                let filler = Arc::clone(&slot);
                std::thread::spawn(move || {
                    std::thread::sleep(after);
                    fill(&filler);
                });
            }
            None => slot.on_wait(fill),
        }
        m.method = Method::Duplication;
        m.pointer_in_picture = true;
        m.clean = Clean::Pending {
            slot,
            since: Instant::now(),
            snapshot: None,
        };
        Ok(())
    }
}

impl fmt::Debug for Frozen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        for m in &self.monitors {
            list.entry(&(m.id, m.bounds, m.method, m.hdr, m.duplication_pointer));
        }
        list.finish()
    }
}

/// Freezes every monitor of `layout` into textures on `device`, trying Desktop Duplication,
/// then Windows Graphics Capture, then the screen copy, for each monitor. The pointer is not
/// in the picture, except a pointer Windows draws in software, which Desktop Duplication
/// leaves in its image ([`FreezeNote`] tells, for the log).
///
/// `device` must be a hardware device with BGRA support. The process must be per-monitor DPI
/// aware (`snip_win::set_dpi_awareness`), which Desktop Duplication needs and which makes the
/// layout's bounds physical pixels. Call this on the thread that uses the device's immediate
/// context. Fails with `NoDisplay` when the layout no longer matches the monitors.
pub fn freeze(device: &ID3D11Device, layout: &Layout) -> Result<Frozen, CaptureError> {
    freeze_with(device, layout, &Method::ALL)
}

/// [`freeze`] with only `methods` allowed, tried in the order given. Used to test the
/// fallbacks.
pub fn freeze_with(
    device: &ID3D11Device,
    layout: &Layout,
    methods: &[Method],
) -> Result<Frozen, CaptureError> {
    let mut frozen = freeze_methods(device, layout, methods, CleanPolicy::Defer, None, false)?;
    frozen.settle();
    Ok(frozen)
}

/// [`freeze`] without waiting for pointer-free pictures. With `defer_clean` set, if Desktop
/// Duplication's picture may hold the pointer, keep that picture and try Graphics Capture
/// and screen copy on a worker when possible ([`Frozen::clean_pending`]). The possible
/// pointer sits under the real one, so the picture can be shown at once. Call
/// [`Frozen::settle`] before keeping a result from pixels that can still change.
///
/// Pass `false` over a full-screen game so Desktop Duplication's immediate frame stays
/// final, without recapturing after focus changes, toggling `WDA_EXCLUDEFROMCAPTURE`
/// or blocking [`Frozen::settle`] for [`CLEAN_WAIT`].
///
/// `device`'s immediate context must be protected for use from more than one thread
/// (`ID3D11Multithread::SetMultithreadProtected`), as the renderer's is: the worker copies
/// with it.
///
/// `warm`, Desktop Duplication sessions made ahead on `device` ([`WarmDuplication::make`]),
/// spares making them: a monitor with one only acquires its frame. A session made ahead
/// that fails is dropped and a new one made, as without it; those not used end here.
pub fn freeze_quick_with_defer(
    device: &ID3D11Device,
    layout: &Layout,
    warm: Option<WarmDuplication>,
    defer_clean: bool,
) -> Result<Frozen, CaptureError> {
    freeze_quick(
        device,
        layout,
        warm,
        FreezeOptions {
            defer_clean,
            pointer: false,
        },
    )
}

/// Choices made at the instant a screenshot is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreezeOptions {
    /// Allow a worker to obtain a pointer-free image. Off over a full-screen game.
    pub defer_clean: bool,
    /// Include the pointer in the screenshot and keep clean pixels for analysis.
    pub pointer: bool,
}

/// [`freeze_quick_with_defer`] with the option to freeze the mouse pointer as well.
pub fn freeze_quick(
    device: &ID3D11Device,
    layout: &Layout,
    warm: Option<WarmDuplication>,
    options: FreezeOptions,
) -> Result<Frozen, CaptureError> {
    let policy = if options.defer_clean {
        CleanPolicy::Defer
    } else {
        CleanPolicy::KeepImmediate
    };
    freeze_methods(device, layout, &Method::ALL, policy, warm, options.pointer)
}

/// How [`freeze_methods`] handles a captured picture that may hold the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CleanPolicy {
    /// Fetch a pointer-free picture with the next method (on the worker when allowed, else
    /// inline).
    Defer,
    /// Keep the first captured picture as final: no worker job (`clean_pending() == false`)
    /// and no later method tried just to scrub the pointer.
    KeepImmediate,
}

/// What [`freeze_methods`] does with a captured frame that may hold the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerAction {
    /// Keep this picture as final (`Clean::NotNeeded`).
    KeepFinal,
    /// Keep this picture for now and queue a deferred live-screen worker job for `rest`.
    DeferToWorker,
    /// Keep as fallback and continue synchronously to the next method in `rest`.
    TryNextSync,
}

/// Whether a picture from `method` that may hold the pointer is kept for now while the
/// worker tries `rest`, the methods after it: only Desktop Duplication's, the fastest, and
/// only when Graphics Capture, which leaves the pointer out, is among them.
fn defers(method: Method, rest: &[Method], allowed: bool) -> bool {
    allowed && method == Method::Duplication && rest.contains(&Method::GraphicsCapture)
}

fn pointer_action(
    method: Method,
    rest: &[Method],
    policy: CleanPolicy,
    multithread_ok: bool,
) -> PointerAction {
    match policy {
        CleanPolicy::KeepImmediate => PointerAction::KeepFinal,
        CleanPolicy::Defer if defers(method, rest, multithread_ok) => PointerAction::DeferToWorker,
        CleanPolicy::Defer => PointerAction::TryNextSync,
    }
}

fn freeze_methods(
    device: &ID3D11Device,
    layout: &Layout,
    methods: &[Method],
    policy: CleanPolicy,
    warm: Option<WarmDuplication>,
    include_pointer: bool,
) -> Result<Frozen, CaptureError> {
    // SAFETY: a plain getter on a valid device.
    let context = unsafe { device.GetImmediateContext() }
        .map_err(|e| capture_error("GetImmediateContext", &e))?;
    let gpu = Gpu {
        device,
        context: &context,
        owns_context: true,
    };
    // Sessions made on another device (the renderer was made again since) are no use.
    let (mut warm, mut pictures) = warm
        .filter(|w| w.device == *device)
        .map(|w| (w.sessions, w.pictures))
        .unwrap_or_default();
    let mut outputs = None;
    let mut find_output = |handle| {
        let find =
            outputs.get_or_insert_with(|| outputs_by_monitor(adapter_outputs(device, false)));
        find(handle)
    };
    let live = snip_win::cursor_state().filter(|c| c.drawn());
    let mut cursor = if include_pointer {
        live.and_then(pointer::Snapshot::copy)
    } else {
        None
    };
    // The worker shares the immediate context, which only a protected device allows.
    // A separate or hidden pointer needs no worker. Ask at most once per freeze.
    let multithread_ok =
        std::cell::LazyCell::new(|| policy == CleanPolicy::Defer && multithread_protected(device));
    let hidden_bounds = std::cell::LazyCell::new(|| live.and_then(|c| c.image_bounds()));
    let queue_clean = |screen: &Screen,
                       bounds: Rect,
                       hdr: bool,
                       texture: &ID3D11Texture2D,
                       duplication,
                       rest: &[Method]| {
        let pointer = drawn_pointer(live, duplication, bounds);
        let job = Job {
            frozen: texture.clone(),
            device: device.clone(),
            context: context.clone(),
            monitor: screen.handle.0 as isize,
            monitor_name: screen.device,
            bounds,
            hdr,
            drawn_here: true,
            pointer,
            methods: rest.to_vec(),
        };
        clean::queue(job).map(|slot| Clean::Pending {
            slot,
            since: Instant::now(),
            snapshot: None,
        })
    };
    // Graphics Capture run here, when the worker does not take it.
    let mut cache = WgcCache::default();
    let mut monitors = Vec::with_capacity(layout.monitors().len());
    let wants_duplication = methods.contains(&Method::Duplication);
    for m in layout.monitors() {
        let started = Instant::now();
        let mut timing = FreezeTiming::default();
        if m.bounds.is_empty() {
            return Err(CaptureError::NoDisplay);
        }
        let screen = screen_of(m.bounds)?;
        let mut made_ahead = wants_duplication
            .then(|| warm.take(screen.handle.0 as isize, m.bounds))
            .flatten();
        // A warm session was created on `device`'s own adapter, so we skip enumerating DXGI
        // outputs unless no warm session is available (or the warm session fails below).
        let mut output = if wants_duplication && made_ahead.is_none() {
            find_output(screen.handle)
        } else {
            None
        };
        let on_device_adapter = made_ahead.is_some() || output.is_some();
        let at_freeze =
            live.is_some_and(|c| m.bounds.contains(snip_geometry::Point { x: c.x, y: c.y }));
        let mut first_error = None;
        let mut kept = None;
        let mut duplication_pointer = None;
        // The first picture that holds the pointer: kept only when no later method delivers
        // one without it, as a capture with the pointer beats no capture.
        let mut with_pointer = None;
        let mut clean = Clean::NotNeeded;
        let order = methods_for(methods, on_device_adapter);
        for (index, &method) in order.as_slice().iter().enumerate() {
            let step = Instant::now();
            let shot = match method {
                Method::Duplication => {
                    if let Some(session) = made_ahead.take() {
                        let picture = take_picture(&mut pictures, m);
                        match first_frame(
                            &gpu,
                            &session,
                            &screen,
                            m.bounds,
                            &mut timing,
                            picture,
                            cursor.as_mut(),
                        ) {
                            Ok(shot) => {
                                timing.warm = true;
                                Ok(shot)
                            }
                            // Access lost (a mode change, the lock screen) or anything else:
                            // a process may have one session per monitor, so this one ends
                            // before the next is made.
                            Err(_) => {
                                timing.warm_failed = true;
                                drop(session);
                                let fallback = output.take().or_else(|| find_output(screen.handle));
                                match fallback {
                                    Some(o) => duplicate(
                                        &gpu,
                                        &o,
                                        &screen,
                                        m.bounds,
                                        &mut timing,
                                        None,
                                        cursor.as_mut(),
                                    ),
                                    None => Err(CaptureError::Unsupported),
                                }
                            }
                        }
                    } else {
                        match output.as_ref() {
                            Some(o) => duplicate(
                                &gpu,
                                o,
                                &screen,
                                m.bounds,
                                &mut timing,
                                take_picture(&mut pictures, m),
                                cursor.as_mut(),
                            ),
                            None => Err(CaptureError::Unsupported),
                        }
                    }
                }
                Method::GraphicsCapture => {
                    let shot = graphics_capture(&gpu, &screen, m.bounds, m.hdr, &mut cache);
                    add(&mut timing.graphics_capture, step.elapsed());
                    shot
                }
                Method::ScreenCopy => {
                    let shot = screen_copy(&gpu, m.bounds);
                    add(&mut timing.screen_copy, step.elapsed());
                    shot
                }
            };
            match shot {
                Ok(mut shot) => {
                    let drawn_here = at_freeze
                        || match cursor.as_mut() {
                            Some(c) => c.on_monitor(m.bounds, snip_win::cursor_state()),
                            // Graphics Capture can explicitly say that it drew the
                            // pointer. Duplication needs the other outputs' reports.
                            None => {
                                shot.cursor_drawn
                                    && policy == CleanPolicy::Defer
                                    && hidden_bounds
                                        .is_some_and(|r| r.intersect(&m.bounds).is_some())
                            }
                        };
                    if let Some(p) = &mut shot.pointer {
                        p.drawn_here = drawn_here;
                        duplication_pointer = Some(*p);
                    }
                    if holds_pointer(shot.pointer.as_ref(), shot.cursor_drawn, drawn_here) {
                        // The next method, which leaves the pointer out, takes this
                        // monitor; on the worker, when it can, while this picture is
                        // shown. Text, colours and zones need it even when the
                        // screenshot keeps its pointer. Over full-screen games (`KeepImmediate`),
                        // keep Desktop Duplication's immediate frame final so a later live
                        // capture never overwrites it or stalls instant capture.
                        let rest = &order.as_slice()[index + 1..];
                        match pointer_action(method, rest, policy, *multithread_ok) {
                            PointerAction::KeepFinal => {
                                with_pointer = Some((method, shot));
                                break;
                            }
                            PointerAction::DeferToWorker => {
                                if let Some(pending) = queue_clean(
                                    &screen,
                                    m.bounds,
                                    m.hdr,
                                    &shot.texture,
                                    duplication_pointer,
                                    rest,
                                ) {
                                    clean = pending;
                                    with_pointer = Some((method, shot));
                                    break;
                                }
                                with_pointer.get_or_insert((method, shot));
                                continue;
                            }
                            PointerAction::TryNextSync => {
                                with_pointer.get_or_insert((method, shot));
                                continue;
                            }
                        }
                    }
                    kept = Some((method, shot));
                    break;
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        let pointer_avoided = kept.is_some() && with_pointer.is_some();
        let pointer_in_picture = kept.is_none() && with_pointer.is_some();
        let Some((method, shot)) = kept.or(with_pointer) else {
            return Err(first_error.unwrap_or(CaptureError::Unsupported));
        };
        timing.total = started.elapsed();
        monitors.push(FrozenMonitor {
            id: m.id,
            bounds: m.bounds,
            texture: shot.texture,
            staged_frame: staging::Frame::new(),
            method,
            hdr: shot.hdr || m.hdr,
            duplication_pointer,
            pointer_in_picture,
            pointer_avoided,
            cursor: None,
            clean,
            clean_fit: None,
            timing,
        });
    }
    // Sessions made ahead for monitors that did not use one end here.
    drop(warm);
    if let Some(cursor) = cursor {
        cursor.include(&gpu, &mut monitors);
    } else if policy == CleanPolicy::Defer
        && monitors.len() > 1
        && let Some(live) = live
    {
        let at = snip_geometry::Point {
            x: live.x,
            y: live.y,
        };
        for m in pointer::hidden_neighbours(&mut monitors, at, || *hidden_bounds) {
            let started = Instant::now();
            if let Some(p) = &mut m.duplication_pointer {
                p.drawn_here = true;
            }
            m.pointer_in_picture = true;
            let order = methods_for(methods, true);
            let Some(index) = order
                .as_slice()
                .iter()
                .position(|&x| x == Method::Duplication)
            else {
                continue;
            };
            let rest = &order.as_slice()[index + 1..];
            // A disappearing neighbour cannot supply a replacement. Keep
            // the first picture, as when all the remaining methods fail.
            let Ok(screen) = screen_of(m.bounds) else {
                continue;
            };
            if defers(m.method, rest, *multithread_ok)
                && let Some(pending) = queue_clean(
                    &screen,
                    m.bounds,
                    m.hdr,
                    &m.texture,
                    m.duplication_pointer,
                    rest,
                )
            {
                m.clean = pending;
            } else if let Ok((method, shot)) =
                clean_shot(&gpu, &screen, m.bounds, m.hdr, true, rest, &mut cache)
            {
                m.texture = shot.texture;
                m.method = method;
                m.hdr |= shot.hdr;
                m.pointer_in_picture = false;
                m.pointer_avoided = true;
            }
            m.timing.total += started.elapsed();
        }
    }
    Ok(Frozen {
        layout: layout.clone(),
        device: device.clone(),
        context,
        monitors,
    })
}

/// The pointer Windows drew into a monitor's picture (`bounds`), to take only it out: where
/// `GetCursorInfo` put it as the freeze began (`live`), with where Desktop Duplication's
/// frames put it when they said. Read once more now: a pointer that moved in between may sit
/// in the picture anywhere along its way, so the whole picture is taken then.
fn drawn_pointer(
    live: Option<snip_win::CursorState>,
    duplication: Option<DuplicationPointer>,
    bounds: Rect,
) -> Result<PointerAt, &'static str> {
    let live = live.ok_or("pointer not told")?;
    let now = snip_win::cursor_state().ok_or("pointer not told")?;
    if (now.x, now.y, now.handle) != (live.x, live.y, live.handle) {
        return Err("pointer moving at the freeze");
    }
    Ok(PointerAt {
        handle: live.handle,
        at: snip_geometry::Point {
            x: live.x,
            y: live.y,
        },
        duplication: duplication_place(duplication, bounds),
    })
}

/// Where Desktop Duplication put the pointer's top-left on the desktop, for a monitor at
/// `bounds`, when it said: its position is defined only while it shows the pointer apart
/// (`PointerPosition.Visible`), so a stale one, (0, 0) say, is never taken for a place.
fn duplication_place(
    duplication: Option<DuplicationPointer>,
    bounds: Rect,
) -> Option<snip_geometry::Point> {
    duplication
        .filter(|p| p.updated && p.separate)
        .map(|p| snip_geometry::Point {
            x: bounds.left + p.x,
            y: bounds.top + p.y,
        })
}

/// Stack-allocated list of up to 3 distinct capture methods to try for one monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MethodList {
    items: [Method; 3],
    len: usize,
}

impl MethodList {
    fn as_slice(&self) -> &[Method] {
        &self.items[..self.len]
    }
}

/// The methods to try for one monitor: `allowed` in order without repeats, leaving out
/// Desktop Duplication when another adapter drives the monitor.
fn methods_for(allowed: &[Method], on_device_adapter: bool) -> MethodList {
    let mut items = [Method::Duplication; 3];
    let mut len = 0usize;
    for &m in allowed {
        let skip = m == Method::Duplication && !on_device_adapter;
        if !skip && !items[..len].contains(&m) {
            items[len] = m;
            len += 1;
        }
    }
    MethodList { items, len }
}

/// One monitor's frozen picture.
pub(crate) struct Shot {
    texture: ID3D11Texture2D,
    hdr: bool,
    /// What Desktop Duplication said about the pointer; `None` from the other methods.
    pointer: Option<DuplicationPointer>,
    /// Graphics Capture drew the pointer in: Windows refused to leave it out
    /// (`IsCursorCaptureEnabled`, before Windows 10 2004).
    cursor_drawn: bool,
    /// The texture still holds the half-float HDR frame, copied on a thread that does not own
    /// the context ([`Gpu::owns_context`]); the owner converts it with this SDR white level
    /// ([`finish_shot`]) before it is shown.
    unconverted: Option<f32>,
}

impl Shot {
    /// The picture, for the clean worker's comparison ([`check_parts`]).
    pub(crate) fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }
}

/// Whether a monitor's picture may hold the pointer: Desktop Duplication's as its frames tell
/// ([`DuplicationPointer::in_picture`]); another method's when it drew the pointer in
/// (`cursor_drawn`) and the pointer was on this monitor (`drawn_here`). The screen copy
/// never draws it.
fn holds_pointer(
    duplication: Option<&DuplicationPointer>,
    cursor_drawn: bool,
    drawn_here: bool,
) -> bool {
    match duplication {
        Some(p) => p.in_picture(),
        None => cursor_drawn && drawn_here,
    }
}

/// What Desktop Duplication said about the pointer in the frames of the session that froze a
/// monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DuplicationPointer {
    /// A frame of the session carried pointer information (`LastMouseUpdateTime` not zero).
    /// The values below are from the last such frame, which may be a pointer-only frame
    /// before the one kept: a frame with `LastMouseUpdateTime` zero means "no change since
    /// the last frame", not "no pointer".
    pub updated: bool,
    /// The graphics card shows the pointer apart from the desktop image
    /// (`PointerPosition.Visible`).
    pub separate: bool,
    /// `PointerPosition.Position.x`: the pointer's left, relative to the monitor.
    pub x: i32,
    /// `PointerPosition.Position.y`: the pointer's top, relative to the monitor.
    pub y: i32,
    /// Windows drew a pointer on this monitor when it was frozen (`GetCursorInfo`).
    pub drawn_here: bool,
}

impl DuplicationPointer {
    /// Whether the desktop image may hold the pointer. Desktop Duplication: "If the mouse
    /// pointer is drawn onto the desktop image, the pointer position data [...] indicates that
    /// a separate pointer isn't visible", as when Windows draws the pointer in software.
    /// A pointer drawn on this monitor counts as in the picture unless the session said it is
    /// shown apart; with no pointer information at all, it cannot be ruled out.
    pub fn in_picture(&self) -> bool {
        self.drawn_here && !(self.updated && self.separate)
    }

    /// Takes the pointer information of one acquired frame, if it has any.
    fn take_frame(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) {
        if info.LastMouseUpdateTime == 0 {
            return;
        }
        self.updated = true;
        self.separate = info.PointerPosition.Visible.as_bool();
        self.x = info.PointerPosition.Position.x;
        self.y = info.PointerPosition.Position.y;
    }
}

/// How one monitor was frozen, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreezeNote {
    /// The monitor.
    pub monitor: MonitorId,
    /// The method whose picture was kept.
    pub method: Method,
    /// What Desktop Duplication said about the pointer, when it delivered a frame (also when
    /// its picture was then left for another method's).
    pub duplication_pointer: Option<DuplicationPointer>,
    pointer_in_picture: bool,
    pointer_avoided: bool,
    clean: CleanPicture,
    clean_fit: Option<CleanFit>,
    timing: FreezeTiming,
}

impl FreezeNote {
    /// How the pointer-free picture was used once it came: only over the pointer, or in
    /// place of the whole picture and why. `None` while there is none.
    pub fn clean_fit(&self) -> Option<CleanFit> {
        self.clean_fit
    }

    /// Where this monitor's freeze spent its time.
    pub fn timing(&self) -> FreezeTiming {
        self.timing
    }

    /// Whether the first picture, which may hold the pointer, waits for a pointer-free one
    /// from the worker, and what came of it ([`freeze_quick_with_defer`]).
    pub fn clean(&self) -> CleanPicture {
        self.clean
    }

    /// The kept picture may hold the pointer: every method that delivered a picture drew it
    /// in ([`holds_pointer`]), and a capture with the pointer beats none.
    pub fn pointer_in_picture(&self) -> bool {
        self.pointer_in_picture
    }

    /// A picture held the pointer and a later method's, without it, was kept instead.
    pub fn pointer_avoided(&self) -> bool {
        self.pointer_avoided
    }
}

/// A monitor as Windows knows it now.
pub(crate) struct Screen {
    pub(crate) handle: HMONITOR,
    /// GDI device name such as `\\.\DISPLAY1`, NUL-terminated.
    pub(crate) device: [u16; 32],
}

/// The monitor whose bounds are exactly `bounds`, or `NoDisplay` if the layout changed.
pub(crate) fn screen_of(bounds: Rect) -> Result<Screen, CaptureError> {
    let corner = POINT {
        x: bounds.left,
        y: bounds.top,
    };
    // SAFETY: a plain query.
    let handle = unsafe { MonitorFromPoint(corner, MONITOR_DEFAULTTONULL) };
    if handle.is_invalid() {
        return Err(CaptureError::NoDisplay);
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is a MONITORINFOEXW with cbSize set, which GetMonitorInfoW accepts
    // through a MONITORINFO pointer.
    if !unsafe { GetMonitorInfoW(handle, (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
        return Err(CaptureError::NoDisplay);
    }
    let r = info.monitorInfo.rcMonitor;
    if (r.left, r.top, r.right, r.bottom) != (bounds.left, bounds.top, bounds.right, bounds.bottom)
    {
        return Err(CaptureError::NoDisplay);
    }
    Ok(Screen {
        handle,
        device: info.szDevice,
    })
}

/// Desktop Duplication supplies unrotated pixels. Only these orientations can use them as-is.
fn upright(rotation: DXGI_MODE_ROTATION) -> bool {
    matches!(
        rotation,
        DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED
    )
}

/// The outputs of `device`'s adapter. Only skip rotated outputs while warming.
/// At capture time a mode may have changed, so try every output and check the session.
pub(crate) fn adapter_outputs(
    device: &ID3D11Device,
    warming: bool,
) -> impl Iterator<Item = (HMONITOR, IDXGIOutput)> {
    let adapter = device.cast::<IDXGIDevice>().ok().and_then(|dxgi| {
        // SAFETY: a plain getter on a valid device.
        unsafe { dxgi.GetAdapter() }.ok()
    });
    (0..)
        // SAFETY: enumeration ends at the first index Windows refuses.
        .map_while(move |i| unsafe { adapter.as_ref()?.EnumOutputs(i) }.ok())
        .filter_map(move |output| {
            // SAFETY: a plain getter on a valid output.
            let desc = unsafe { output.GetDesc() }.ok()?;
            (!warming || upright(desc.Rotation)).then_some((desc.Monitor, output))
        })
}

/// Start duplication as soon as its output is known. DXGI and the layout can list
/// monitors in different orders, so keep the outputs passed on the way. Each checked
/// monitor in the non-overlapping layout needs its output at most once.
pub(crate) fn outputs_by_monitor<T>(
    outputs: impl Iterator<Item = (HMONITOR, T)>,
) -> impl FnMut(HMONITOR) -> Option<T> {
    // `map_while` may resume after an enumeration error. A later lookup must not.
    let mut outputs = outputs.fuse();
    let mut skipped: Vec<(HMONITOR, T)> = Vec::new();
    move |handle| {
        if let Some(i) = skipped.iter().position(|(h, _)| *h == handle) {
            return Some(skipped.remove(i).1);
        }
        for (other, output) in outputs.by_ref() {
            if other == handle {
                return Some(output);
            }
            skipped.push((other, output));
        }
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Desktop Duplication

/// Freezes one monitor with a Desktop Duplication session made for this call. Access lost
/// (a mode change, for example) gets one more try with a new session.
fn duplicate(
    gpu: &Gpu<'_>,
    output: &IDXGIOutput,
    screen: &Screen,
    bounds: Rect,
    timing: &mut FreezeTiming,
    picture: Option<ID3D11Texture2D>,
    mut cursor: Option<&mut pointer::Snapshot>,
) -> Result<Shot, CaptureError> {
    let output: IDXGIOutput5 = output
        .cast()
        .map_err(|e| capture_error("IDXGIOutput5", &e))?;
    match duplicate_once(
        gpu,
        &output,
        screen,
        bounds,
        timing,
        picture,
        cursor.as_deref_mut(),
    ) {
        Err(CaptureError::AccessLost) => {
            duplicate_once(gpu, &output, screen, bounds, timing, None, cursor)
        }
        other => other,
    }
}

fn duplicate_once(
    gpu: &Gpu<'_>,
    output: &IDXGIOutput5,
    screen: &Screen,
    bounds: Rect,
    timing: &mut FreezeTiming,
    picture: Option<ID3D11Texture2D>,
    cursor: Option<&mut pointer::Snapshot>,
) -> Result<Shot, CaptureError> {
    let started = Instant::now();
    // SAFETY: the device is valid and on the output's adapter; the format list outlives the
    // call. The session is released when `session` drops at the end of this function.
    let session = unsafe { output.DuplicateOutput1(gpu.device, 0, &DUPLICATION_FORMATS) }
        .map_err(|e| capture_error("DuplicateOutput1", &e));
    add(&mut timing.session, started.elapsed());
    first_frame(gpu, &session?, screen, bounds, timing, picture, cursor)
}

/// The first frame of `session` with a desktop image, copied into a texture of our own
/// (`picture` when it was made ahead and fits).
fn first_frame(
    gpu: &Gpu<'_>,
    session: &IDXGIOutputDuplication,
    screen: &Screen,
    bounds: Rect,
    timing: &mut FreezeTiming,
    mut picture: Option<ID3D11Texture2D>,
    mut cursor: Option<&mut pointer::Snapshot>,
) -> Result<Shot, CaptureError> {
    let started = Instant::now();
    // SAFETY: a plain getter on a valid session.
    let rotation = unsafe { session.GetDesc() }.Rotation;
    if !upright(rotation) {
        // The frame would arrive unrotated; the next method delivers it upright.
        return Err(CaptureError::Unsupported);
    }
    let deadline = started + FRAME_WAIT;
    let waited = |timing: &mut FreezeTiming| add(&mut timing.first_frame, started.elapsed());
    // The pointer as the session's frames report it, pointer-only frames included.
    let mut pointer = DuplicationPointer {
        updated: false,
        separate: false,
        x: 0,
        y: 0,
        drawn_here: false,
    };
    loop {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let wait_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(100) as u32;
        // SAFETY: both out pointers are valid for the call.
        match unsafe { session.AcquireNextFrame(wait_ms, &mut info, &mut resource) } {
            Ok(()) => {
                let held = HeldFrame(session);
                pointer.take_frame(&info);
                if let Some(cursor) = cursor.as_deref_mut() {
                    cursor.take_frame(session, &info, pointer, bounds);
                }
                if !has_desktop_image(&info) {
                    // Only the pointer changed. On a session this new the frame holds no
                    // desktop image yet (all zero: a black capture), so wait for one; past
                    // the deadline, the next method takes over.
                    drop(held);
                    if Instant::now() >= deadline {
                        waited(timing);
                        return Err(CaptureError::Unsupported);
                    }
                    continue;
                }
                waited(timing);
                let _held = held;
                let texture: ID3D11Texture2D = resource
                    .ok_or(CaptureError::Unsupported)?
                    .cast()
                    .map_err(|e| capture_error("desktop frame texture", &e))?;
                // `keep` has queued and sent its copy of the frame before `_held` releases it.
                let copying = Instant::now();
                let ahead = picture.is_some();
                let shot = keep(gpu, &texture, screen, bounds, false, &mut picture);
                add(&mut timing.copy, copying.elapsed());
                timing.picture_ahead = ahead && picture.is_none();
                let mut shot = shot?;
                timing.hdr = shot.hdr;
                shot.pointer = Some(pointer);
                return Ok(shot);
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT && Instant::now() < deadline => {}
            Err(e) => {
                waited(timing);
                return Err(capture_error("AcquireNextFrame", &e));
            }
        }
    }
}

/// Whether an acquired frame carries a desktop image. When only the pointer was updated,
/// `LastPresentTime` is zero (DXGI_OUTDUPL_FRAME_INFO).
fn has_desktop_image(info: &DXGI_OUTDUPL_FRAME_INFO) -> bool {
    info.LastPresentTime != 0
}

/// A frame acquired from a duplication session; released on drop.
struct HeldFrame<'a>(&'a IDXGIOutputDuplication);

impl Drop for HeldFrame<'_> {
    fn drop(&mut self) {
        // SAFETY: a frame was acquired on this session and not released yet.
        let _ = unsafe { self.0.ReleaseFrame() };
    }
}

// ---------------------------------------------------------------------------------------------
// Windows Graphics Capture

/// What Graphics Capture keeps between captures on one thread: each monitor's capture item
/// (an item "can be associated with multiple capture sessions", Microsoft's screen capture
/// guide) and the device's WinRT wrapper. An item is dropped when a capture with it fails,
/// and all of them when the display layout changes ([`crate::forget_monitors`]).
#[derive(Default)]
pub(crate) struct WgcCache {
    items: Vec<(isize, Rect, GraphicsCaptureItem)>,
    device: Option<(ID3D11Device, IDirect3DDevice)>,
}

impl WgcCache {
    pub(crate) fn keep_device(&mut self, current: &ID3D11Device) {
        self.device.take_if(|(kept, _)| kept != current);
    }

    #[cfg(test)]
    pub(crate) fn probe_device(
        &mut self,
        bind: Option<&ID3D11Device>,
    ) -> Result<Option<ID3D11Device>, CaptureError> {
        if let Some(device) = bind {
            self.device(device)?;
        }
        Ok(self.device.as_ref().map(|(d, _)| d.clone()))
    }

    fn item(&mut self, screen: &Screen, bounds: Rect) -> Result<GraphicsCaptureItem, CaptureError> {
        let key = screen.handle.0 as isize;
        if let Some((_, _, item)) = self
            .items
            .iter()
            .find(|(k, b, _)| *k == key && *b == bounds)
        {
            return Ok(item.clone());
        }
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| capture_error("IGraphicsCaptureItemInterop", &e))?;
        // SAFETY: `screen.handle` is a monitor handle Windows gave moments ago.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(screen.handle) }
            .map_err(|e| capture_error("CreateForMonitor", &e))?;
        self.items.push((key, bounds, item.clone()));
        Ok(item)
    }

    fn forget_item(&mut self, screen: &Screen) {
        let key = screen.handle.0 as isize;
        self.items.retain(|(k, _, _)| *k != key);
    }

    fn device(&mut self, d3d: &ID3D11Device) -> Result<IDirect3DDevice, CaptureError> {
        if let Some((kept, wrapper)) = &self.device
            && kept == d3d
        {
            return Ok(wrapper.clone());
        }
        let dxgi: IDXGIDevice = d3d.cast().map_err(|e| capture_error("IDXGIDevice", &e))?;
        // SAFETY: `dxgi` is a valid DXGI device.
        let wrapper: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|d| d.cast())
            .map_err(|e| capture_error("CreateDirect3D11DeviceFromDXGIDevice", &e))?;
        // Holding the device keeps its address from being reused by another one.
        self.device = Some((d3d.clone(), wrapper.clone()));
        Ok(wrapper)
    }
}

/// Freezes one monitor with a Graphics Capture session made for this call, without the
/// pointer and, where Windows allows it, without the yellow border.
fn graphics_capture(
    gpu: &Gpu<'_>,
    screen: &Screen,
    bounds: Rect,
    hdr: bool,
    cache: &mut WgcCache,
) -> Result<Shot, CaptureError> {
    let shot = graphics_capture_with(gpu, screen, bounds, hdr, cache);
    if shot.is_err() {
        // The item may be what failed (its monitor gone): the next capture makes a new one.
        cache.forget_item(screen);
    }
    shot
}

fn graphics_capture_with(
    gpu: &Gpu<'_>,
    screen: &Screen,
    bounds: Rect,
    hdr: bool,
    cache: &mut WgcCache,
) -> Result<Shot, CaptureError> {
    let err = |context: &'static str| move |e: windows::core::Error| capture_error(context, &e);
    static WGC_SUPPORTED: OnceLock<bool> = OnceLock::new();
    let supported = match WGC_SUPPORTED.get() {
        Some(&v) => v,
        None => {
            let v = GraphicsCaptureSession::IsSupported().map_err(err("GraphicsCaptureSession"))?;
            let _ = WGC_SUPPORTED.set(v);
            v
        }
    };
    if !supported {
        return Err(CaptureError::Unsupported);
    }
    let item = cache.item(screen, bounds)?;
    let size = item.Size().map_err(err("GraphicsCaptureItem::Size"))?;
    if i64::from(size.Width) != i64::from(bounds.width())
        || i64::from(size.Height) != i64::from(bounds.height())
    {
        return Err(CaptureError::Unsupported);
    }
    let device = cache.device(gpu.device)?;
    let format = if hdr {
        DirectXPixelFormat::R16G16B16A16Float
    } else {
        DirectXPixelFormat::B8G8R8A8UIntNormalized
    };
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format, 1, size)
        .map_err(err("Direct3D11CaptureFramePool"))?;
    // A free-threaded pool raises FrameArrived on its own worker thread; the wait below
    // wakes on it instead of polling. Without it, the wait polls.
    let (arrived, frames) = mpsc::channel::<()>();
    let handler =
        TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
            let _ = arrived.send(());
            Ok(())
        });
    let token = pool.FrameArrived(&handler).ok();
    let session = pool
        .CreateCaptureSession(&item)
        .map_err(err("CreateCaptureSession"));
    let shot = match &session {
        Ok(s) => first_capture_frame(gpu, &pool, s, screen, bounds, token.map(|_| &frames)),
        Err(e) => Err(*e),
    };
    if let Ok(s) = &session {
        let _ = s.Close();
    }
    if let Some(t) = token {
        let _ = pool.RemoveFrameArrived(t);
    }
    let _ = pool.Close();
    shot
}

fn first_capture_frame(
    gpu: &Gpu<'_>,
    pool: &Direct3D11CaptureFramePool,
    session: &GraphicsCaptureSession,
    screen: &Screen,
    bounds: Rect,
    arrived: Option<&mpsc::Receiver<()>>,
) -> Result<Shot, CaptureError> {
    // Both are refused on some Windows versions; the capture works without them, but then
    // holds the pointer, which the caller weighs (`holds_pointer`).
    let _ = session.SetIsBorderRequired(false);
    let cursor_drawn = session.SetIsCursorCaptureEnabled(false).is_err();
    session
        .StartCapture()
        .map_err(|e| capture_error("StartCapture", &e))?;
    let frame = wait_for_capture_frame(|| pool.TryGetNextFrame(), arrived)?;
    let texture = frame
        .Surface()
        .and_then(|s| s.cast::<IDirect3DDxgiInterfaceAccess>())
        // SAFETY: the frame's surface wraps a Direct3D 11 texture; it stays valid
        // until the frame is closed below.
        .and_then(|a| unsafe { a.GetInterface::<ID3D11Texture2D>() })
        .map_err(|e| capture_error("capture frame texture", &e));
    // Waited for, as before: the frame pool's surface is used again once the frame is
    // closed, and Graphics Capture mostly runs on the worker, off the way to showing
    // the overlay.
    let shot = texture.and_then(|t| keep(gpu, &t, screen, bounds, true, &mut None));
    let _ = frame.Close();
    shot.map(|shot| Shot {
        cursor_drawn,
        ..shot
    })
}

/// The pool can have no frame yet even after a notification.
fn wait_for_capture_frame<T>(
    mut next: impl FnMut() -> windows::core::Result<T>,
    arrived: Option<&mpsc::Receiver<()>>,
) -> Result<T, CaptureError> {
    let deadline = Instant::now() + FRAME_WAIT;
    let lost = [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET];
    loop {
        match next() {
            Ok(frame) => return Ok(frame),
            // This pool cannot deliver another frame on a lost device. Let the
            // caller close the session and try the next capture method now.
            Err(e) if lost.contains(&e.code()) => {
                return Err(capture_error("TryGetNextFrame", &e));
            }
            // An empty pool is also an Err (a null WinRT object). Keep waiting.
            Err(_) => {}
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(CaptureError::Unsupported);
        }
        let woken = arrived.map(|frames| frames.recv_timeout(deadline - now));
        if !matches!(woken, Some(Ok(()) | Err(mpsc::RecvTimeoutError::Timeout))) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// On the worker: the first of `methods` to deliver a picture of the monitor without the
/// pointer (`drawn_here`: Windows drew a pointer on it when it was frozen).
pub(crate) fn clean_shot(
    gpu: &Gpu<'_>,
    screen: &Screen,
    bounds: Rect,
    hdr: bool,
    drawn_here: bool,
    methods: &[Method],
    cache: &mut WgcCache,
) -> Result<(Method, Shot), CaptureError> {
    let mut first_error = None;
    for &method in methods {
        let shot = match method {
            Method::GraphicsCapture => graphics_capture(gpu, screen, bounds, hdr, cache),
            Method::ScreenCopy => screen_copy(gpu, bounds),
            Method::Duplication => Err(CaptureError::Unsupported),
        };
        match shot {
            Ok(shot) if !holds_pointer(None, shot.cursor_drawn, drawn_here) => {
                return Ok((method, shot));
            }
            Ok(_) => {}
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.unwrap_or(CaptureError::Unsupported))
}

/// Whether `device`'s immediate context may be used from more than one thread.
fn multithread_protected(device: &ID3D11Device) -> bool {
    device
        .cast::<ID3D11Multithread>()
        // SAFETY: a plain getter on a live device.
        .is_ok_and(|mt| unsafe { mt.GetMultithreadProtected() }.as_bool())
}

// ---------------------------------------------------------------------------------------------
// Screen copy

/// Freezes one monitor with GDI. Windows hands over normal colours, also in HDR.
fn screen_copy(gpu: &Gpu<'_>, bounds: Rect) -> Result<Shot, CaptureError> {
    // SAFETY: no window means the whole screen.
    let screen = unsafe { GetDC(None) };
    if screen.is_invalid() {
        return Err(CaptureError::Win(WinError::new(
            "GetDC",
            windows::core::Error::from_thread().code().0,
        )));
    }
    let shot = blit(gpu, screen, bounds);
    // SAFETY: `screen` came from GetDC(None) and is not used afterwards.
    unsafe { ReleaseDC(None, screen) };
    shot
}

fn blit(gpu: &Gpu<'_>, screen: HDC, bounds: Rect) -> Result<Shot, CaptureError> {
    let (w, h) = (bounds.width(), bounds.height());
    let (Ok(wi), Ok(hi)) = (i32::try_from(w), i32::try_from(h)) else {
        return Err(CaptureError::Unsupported);
    };
    let failed = |context: &'static str| {
        CaptureError::Win(WinError::new(
            context,
            windows::core::Error::from_thread().code().0,
        ))
    };
    // SAFETY: `screen` is a valid device context.
    let memory = unsafe { CreateCompatibleDC(Some(screen)) };
    if memory.is_invalid() {
        return Err(failed("CreateCompatibleDC"));
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: wi,
            // Negative: rows run top to bottom.
            biHeight: -hi,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // SAFETY: `info` describes a 32-bit top-down DIB; `bits` receives its pixel pointer.
    let shot = match unsafe {
        CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0)
    } {
        Err(e) => Err(capture_error("CreateDIBSection", &e)),
        Ok(bitmap) => {
            // SAFETY: both handles are valid; the old object is put back below.
            let old = unsafe { SelectObject(memory, bitmap.into()) };
            // SAFETY: both device contexts are valid; the copy stays inside the DIB.
            // CAPTUREBLT includes layered windows; SRCCOPY alone leaves the pointer out.
            let copied = unsafe {
                BitBlt(
                    memory,
                    0,
                    0,
                    wi,
                    hi,
                    Some(screen),
                    bounds.left,
                    bounds.top,
                    SRCCOPY | CAPTUREBLT,
                )
            };
            // SAFETY: plain call; makes sure GDI has written the pixels.
            let _ = unsafe { GdiFlush() };
            let shot = copied
                .map_err(|e| capture_error("BitBlt", &e))
                .and_then(|()| {
                    let len = (w as usize)
                        .checked_mul(h as usize)
                        .and_then(|n| n.checked_mul(4))
                        .ok_or(CaptureError::Unsupported)?;
                    if bits.is_null() {
                        return Err(CaptureError::Unsupported);
                    }
                    // SAFETY: CreateDIBSection allocated w * h 32-bit pixels at `bits`; the
                    // bitmap is alive until DeleteObject below.
                    let pixels = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), len) };
                    let texture =
                        gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Shown, Some(pixels))?;
                    Ok(Shot {
                        texture,
                        hdr: false,
                        pointer: None,
                        cursor_drawn: false,
                        unconverted: None,
                    })
                });
            // SAFETY: restores the original object, then frees the DIB, which is no longer
            // selected and not used afterwards.
            unsafe {
                SelectObject(memory, old);
                let _ = DeleteObject(bitmap.into());
            }
            shot
        }
    };
    // SAFETY: `memory` came from CreateCompatibleDC and is not used afterwards.
    let _ = unsafe { DeleteDC(memory) };
    shot
}

// ---------------------------------------------------------------------------------------------
// Keeping a frame

/// Copies a captured frame (a texture on our device) into a texture of our own, converting
/// HDR to normal colours.
///
/// With `wait`, the graphics card has finished reading the source when this returns.
/// Without it, a normal-colour copy is only queued and sent to the graphics card (`Flush`),
/// not waited for: the CPU goes on to show the overlay while the card copies. Our own later
/// work on the texture comes after the copy on the same immediate context. For the source,
/// a Desktop Duplication frame, this relies on DXGI ordering what Windows writes into the
/// frame after `ReleaseFrame` behind the work sent before it, as for any surface shared
/// across processes. The same holds for an HDR frame converted on the graphics card; only the
/// CPU fallback for HDR waits, as the CPU reads the pixels.
///
/// A normal-colour frame goes into `ahead` (taken) when that texture was made ahead for it
/// ([`WarmDuplication::make_pictures`]) and fits, else into a new one.
fn keep(
    gpu: &Gpu<'_>,
    src: &ID3D11Texture2D,
    screen: &Screen,
    bounds: Rect,
    wait: bool,
    ahead: &mut Option<ID3D11Texture2D>,
) -> Result<Shot, CaptureError> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is a valid out pointer.
    unsafe { src.GetDesc(&mut desc) };
    let (w, h) = (bounds.width(), bounds.height());
    if (desc.Width, desc.Height) != (w, h) {
        return Err(CaptureError::Unsupported);
    }
    if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM {
        let texture = match ahead.take_if(|t| fits(t, w, h)) {
            Some(t) => t,
            None => gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Shown, None)?,
        };
        // SAFETY: both textures are on our device, of the same size and format.
        unsafe {
            gpu.context
                .CopySubresourceRegion(&texture, 0, 0, 0, 0, src, 0, None)
        };
        if wait {
            gpu.wait()?;
        } else {
            // SAFETY: a plain call on the immediate context, on its own thread (or under
            // the protected context's lock).
            unsafe { gpu.context.Flush() };
        }
        Ok(Shot {
            texture,
            hdr: false,
            pointer: None,
            cursor_drawn: false,
            unconverted: None,
        })
    } else if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        keep_half_float(gpu, src, w, h, sdr_white_nits(screen), wait, ahead)
    } else {
        Err(CaptureError::Unsupported)
    }
}

/// Keeps a half-float HDR frame (`w` x `h`) in normal colours with `nits` as SDR white. On
/// the context's own thread it is converted at once (reusing `ahead` when it fits as a
/// render target); elsewhere (the clean worker) it is only copied, as shader work there
/// could interleave with the owner's Direct2D drawing, and the owner converts the copy when
/// it takes the picture ([`finish_shot`]). `wait` as in [`keep`].
pub(crate) fn keep_half_float(
    gpu: &Gpu<'_>,
    src: &ID3D11Texture2D,
    w: u32,
    h: u32,
    nits: f32,
    wait: bool,
    ahead: &mut Option<ID3D11Texture2D>,
) -> Result<Shot, CaptureError> {
    let (texture, unconverted) = if gpu.owns_context {
        (hdr_to_sdr(gpu, src, w, h, nits, wait, ahead)?, None)
    } else {
        let copy = gpu.texture(w, h, DXGI_FORMAT_R16G16B16A16_FLOAT, Use::Shown, None)?;
        // SAFETY: both textures are on our device, of the same size and format.
        unsafe {
            gpu.context
                .CopySubresourceRegion(&copy, 0, 0, 0, 0, src, 0, None)
        };
        if wait {
            gpu.wait()?;
        } else {
            // SAFETY: a plain call on the protected immediate context.
            unsafe { gpu.context.Flush() };
        }
        (copy, Some(nits))
    };
    Ok(Shot {
        texture,
        hdr: true,
        pointer: None,
        cursor_drawn: false,
        unconverted,
    })
}

/// Converts a shot kept on a thread that does not own the context ([`keep_half_float`]); any
/// other shot is given back as it is. Call it on the context's own thread.
pub(crate) fn finish_shot(gpu: &Gpu<'_>, shot: Shot) -> Result<Shot, CaptureError> {
    let Some(nits) = shot.unconverted else {
        return Ok(shot);
    };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is a valid out pointer.
    unsafe { shot.texture.GetDesc(&mut desc) };
    let texture = hdr_to_sdr(
        gpu,
        &shot.texture,
        desc.Width,
        desc.Height,
        nits,
        false,
        &mut None,
    )?;
    Ok(Shot {
        texture,
        unconverted: None,
        ..shot
    })
}

/// A normal-colour copy of the half-float picture `src` (`w` x `h`), `nits` being SDR white:
/// drawn on the graphics card ([`crate::hdr_gpu`]), or converted on the CPU when that is not
/// available. Shader work: call it on the context's own thread. With `wait`, the card has
/// finished when this returns.
fn hdr_to_sdr(
    gpu: &Gpu<'_>,
    src: &ID3D11Texture2D,
    w: u32,
    h: u32,
    nits: f32,
    wait: bool,
    ahead: &mut Option<ID3D11Texture2D>,
) -> Result<ID3D11Texture2D, CaptureError> {
    if let Some(texture) = crate::hdr_gpu::convert_hdr_to_sdr(gpu, src, w, h, nits, wait, ahead) {
        return Ok(texture);
    }
    let area = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: w,
        bottom: h,
        back: 1,
    };
    let Some(staged) = gpu.stage(src, &area, DXGI_FORMAT_R16G16B16A16_FLOAT)? else {
        return Err(CaptureError::Unsupported);
    };
    // Waited for here, not in Map: on the worker, a Map that waits would hold the
    // protected context's lock, and the UI thread's drawing with it, until the copy is done.
    gpu.wait()?;
    let table = HalfToSrgb8::for_white_level(nits);
    let dst_row = (w as usize)
        .checked_mul(4)
        .ok_or(CaptureError::Unsupported)?;
    let total_bytes = dst_row
        .checked_mul(h as usize)
        .ok_or(CaptureError::Unsupported)?;
    let src_row = (w as usize)
        .checked_mul(8)
        .ok_or(CaptureError::Unsupported)?;
    let bgra = staged
        .map_rows(true, |data, pitch| {
            let mut bgra = vec![0u8; total_bytes];
            for (y, d) in bgra.chunks_exact_mut(dst_row).enumerate() {
                if let Some(s) = data.get(y * pitch..y * pitch + src_row) {
                    table.convert_row(s, d);
                }
            }
            bgra
        })?
        .ok_or(CaptureError::Unsupported)?;
    gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Shown, Some(&bgra))
}

/// The SDR white level in nits of the monitor with handle `monitor` (an `HMONITOR` as a
/// number): the same value the freeze converts HDR pictures with. 80 when it cannot be read.
pub fn sdr_white_level(monitor: isize) -> f32 {
    let handle = HMONITOR(monitor as *mut _);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is a MONITORINFOEXW with cbSize set, which GetMonitorInfoW accepts
    // through a MONITORINFO pointer; a stale handle only makes the call fail.
    if !unsafe { GetMonitorInfoW(handle, (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
        return DEFAULT_SDR_WHITE_NITS;
    }
    sdr_white_nits(&Screen {
        handle,
        device: info.szDevice,
    })
}

/// Cached SDR white levels per monitor GDI device name, invalidated on display changes
/// ([`forget_sdr_white_levels`]).
static SDR_WHITE_CACHE: Mutex<WhiteLevels> = Mutex::new(WhiteLevels {
    generation: 0,
    entries: Vec::new(),
});

#[derive(Default)]
struct WhiteLevels {
    generation: u64,
    entries: Vec<([u16; 32], f32)>,
}

impl WhiteLevels {
    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries.clear();
    }
}

/// Clears cached SDR white levels when the display layout or settings change.
pub(crate) fn forget_sdr_white_levels() {
    SDR_WHITE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

/// Whether `t` is a normal-colour picture of `w` x `h` the overlay can show.
fn fits(t: &ID3D11Texture2D, w: u32, h: u32) -> bool {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is a valid out pointer.
    unsafe { t.GetDesc(&mut desc) };
    (desc.Width, desc.Height, desc.Format) == (w, h, DXGI_FORMAT_B8G8R8A8_UNORM)
        && desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0
}

/// Makes the HDR converter's shaders and state on `device` ahead of the first HDR capture
/// (start, display change), off the capture key's path: about 5 ms here and 0.6 MB that the
/// first HDR capture would take anyway, for about 3 ms of CPU and 1.4 ms of graphics-card
/// time off that capture. Call it on the thread that draws with `device` (the renderer's).
/// True when the converter is ready.
pub fn warm_hdr(device: &ID3D11Device) -> bool {
    crate::hdr_gpu::warm(device)
}

/// Releases cached GPU HDR conversion buffers and kept staging textures when idle, so none
/// stays resident at rest.
pub fn trim_idle() {
    crate::hdr_gpu::trim_idle();
    crate::staging::trim_idle();
}

/// Lets go of the staging textures kept for the next read back, as [`trim_idle`] does, and
/// has the device free them: for work that keeps Core's idle trim away for long (an editor,
/// a recording) and reads none. Call on the renderer's thread.
pub fn release_kept_staging() {
    crate::staging::release_now();
}

/// Release references to the previous graphics device on renderer recovery.
/// The clean worker might never be needed again. Its cached device must go
/// even if no more captures use Graphics Capture. Keep the monitor items.
pub fn release_replaced_device(current: &ID3D11Device) {
    release_kept_staging();
    crate::hdr_gpu::trim_idle();
    crate::clean::keep_device(current);
}

/// Lets go of the staging textures kept for the next read back from `device`, and so of the
/// device itself: for the overlay that read from it, as it goes. Those of other devices stay.
pub fn release_staging_of(device: &ID3D11Device) {
    crate::staging::release_of(device);
}

/// The monitor's SDR white level in nits ("SDR content brightness"), or 80 when it cannot be
/// read. Cached per monitor device name until [`forget_sdr_white_levels`].
fn sdr_white_nits(screen: &Screen) -> f32 {
    cached_white_nits(&SDR_WHITE_CACHE, &screen.device, || {
        query_sdr_white_nits(screen)
    })
}

fn cached_white_nits(
    levels: &Mutex<WhiteLevels>,
    device: &[u16; 32],
    query: impl FnOnce() -> f32,
) -> f32 {
    let generation = {
        let cache = levels.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&(_, nits)) = cache.entries.iter().find(|(dev, _)| same_name(dev, device)) {
            return nits;
        }
        cache.generation
    };
    // A worker can be querying the old layout while Core forgets it. Keep the system
    // calls outside the lock, and never cache that answer for the new display.
    let nits = query();
    let mut cache = levels.lock().unwrap_or_else(PoisonError::into_inner);
    if generation != cache.generation {
        return nits;
    }
    if let Some(entry) = cache
        .entries
        .iter_mut()
        .find(|(dev, _)| same_name(dev, device))
    {
        entry.1 = nits;
    } else {
        cache.entries.push((*device, nits));
    }
    nits
}

fn query_sdr_white_nits(screen: &Screen) -> f32 {
    let Some(paths) = active_paths() else {
        return DEFAULT_SDR_WHITE_NITS;
    };
    for p in &paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: p.sourceInfo.adapterId,
                id: p.sourceInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: the header describes `source`, whose size it states.
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0
            || !same_name(&source.viewGdiDeviceName, &screen.device)
        {
            continue;
        }
        let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                adapterId: p.targetInfo.adapterId,
                id: p.targetInfo.id,
            },
            SDRWhiteLevel: 0,
        };
        // SAFETY: the header describes `white`, whose size it states.
        if unsafe { DisplayConfigGetDeviceInfo(&mut white.header) } == 0 && white.SDRWhiteLevel > 0
        {
            // Windows counts in thousandths of 80 nits.
            return white.SDRWhiteLevel as f32 * 80.0 / 1000.0;
        }
        return DEFAULT_SDR_WHITE_NITS;
    }
    DEFAULT_SDR_WHITE_NITS
}

fn active_paths() -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
    for _ in 0..3 {
        let (mut n_paths, mut n_modes) = (0u32, 0u32);
        // SAFETY: both pointers are valid.
        let sized = unsafe {
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes)
        };
        if sized != ERROR_SUCCESS {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
        // SAFETY: an all-zero DISPLAYCONFIG_MODE_INFO is a valid value of this plain C struct.
        let mut modes =
            vec![unsafe { std::mem::zeroed::<DISPLAYCONFIG_MODE_INFO>() }; n_modes as usize];
        // SAFETY: the arrays hold the element counts passed with them.
        let got = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut n_paths,
                paths.as_mut_ptr(),
                &mut n_modes,
                modes.as_mut_ptr(),
                None,
            )
        };
        if got == ERROR_SUCCESS {
            paths.truncate(n_paths as usize);
            return Some(paths);
        }
        if got != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        // The layout changed between the two calls; ask again.
    }
    None
}

/// Two NUL-terminated device names, compared without ASCII case and without allocating.
fn same_name(a: &[u16], b: &[u16]) -> bool {
    fn trim(s: &[u16]) -> &[u16] {
        let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        &s[..end]
    }
    let fold = |c: u16| {
        if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) {
            c + 32
        } else {
            c
        }
    };
    let (a, b) = (trim(a), trim(b));
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| fold(x) == fold(y))
}

// ---------------------------------------------------------------------------------------------
// Graphics card helpers

/// What a texture is for.
#[derive(Clone, Copy)]
pub(crate) enum Use {
    /// Kept and drawn: default usage, shader-resource binding.
    Shown,
    /// Kept and drawn, and drawn into on the graphics card: shader-resource and render-target
    /// binding.
    Target,
    /// Read back by the CPU.
    Staging,
}

pub(crate) struct Gpu<'a> {
    pub(crate) device: &'a ID3D11Device,
    pub(crate) context: &'a ID3D11DeviceContext,
    /// This is the thread the context's owner draws on (Direct2D, through the renderer), so
    /// shader work may run on the context here. False on the clean worker: there only copies
    /// run on the shared context, as the Direct3D multithread lock serialises single calls
    /// but does not protect Direct2D's own sequences.
    pub(crate) owns_context: bool,
}

impl Gpu<'_> {
    /// A new texture of `w` x `h`, optionally filled from packed rows.
    pub(crate) fn texture(
        &self,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        usage: Use,
        init: Option<&[u8]>,
    ) -> Result<ID3D11Texture2D, CaptureError> {
        let pitch = w.saturating_mul(bytes_per_pixel(format));
        if let Some(bytes) = init
            && bytes.len() < pitch as usize * h as usize
        {
            return Err(CaptureError::Unsupported);
        }
        let (usage, bind, cpu) = match usage {
            Use::Shown => (D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0),
            Use::Target => (
                D3D11_USAGE_DEFAULT,
                (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
                0,
            ),
            Use::Staging => (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32),
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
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
        let data = init.map(|bytes| D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr().cast(),
            SysMemPitch: pitch,
            SysMemSlicePitch: 0,
        });
        let mut texture = None;
        // SAFETY: `desc` is complete; `data`, when given, points to at least `pitch * h` bytes
        // (checked above) that outlive the call.
        unsafe {
            self.device.CreateTexture2D(
                &desc,
                data.as_ref().map(|d| d as *const D3D11_SUBRESOURCE_DATA),
                Some(&mut texture),
            )
        }
        .map_err(|e| capture_error("CreateTexture2D", &e))?;
        texture.ok_or(CaptureError::Unsupported)
    }

    /// Waits until the graphics card has finished the work submitted so far.
    pub(crate) fn wait(&self) -> Result<(), CaptureError> {
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query = None;
        // SAFETY: `desc` is complete; `query` receives the new query.
        unsafe { self.device.CreateQuery(&desc, Some(&mut query)) }
            .map_err(|e| capture_error("CreateQuery", &e))?;
        let query = query.ok_or(CaptureError::Unsupported)?;
        // SAFETY: the query is on the same device as the context.
        unsafe {
            self.context.End(&query);
            self.context.Flush();
        }
        let started = Instant::now();
        let deadline = started + GPU_WAIT;
        loop {
            let mut done = windows::core::BOOL(0);
            // SAFETY: an event query writes one BOOL, the size given.
            unsafe {
                self.context.GetData(
                    &query,
                    Some((&raw mut done).cast()),
                    size_of::<windows::core::BOOL>() as u32,
                    0,
                )
            }
            .map_err(|e| capture_error("GetData", &e))?;
            if done.as_bool() {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(CaptureError::Win(WinError::new(
                    "freeze: graphics card wait",
                    DXGI_ERROR_WAIT_TIMEOUT.0,
                )));
            }
            if now.saturating_duration_since(started) < Duration::from_millis(2) {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Has the graphics card copy `area` of `src` into a new staging texture, for
    /// [`Staged::map_rows`]. Only queues the copy (not even flushed); `None` for an empty area.
    pub(crate) fn stage(
        &self,
        src: &ID3D11Texture2D,
        area: &D3D11_BOX,
        format: DXGI_FORMAT,
    ) -> Result<Option<Staged>, CaptureError> {
        self.stage_part(src, area, format, staging::Read::Independent, false, None)
    }

    fn stage_part(
        &self,
        src: &ID3D11Texture2D,
        area: &D3D11_BOX,
        format: DXGI_FORMAT,
        frame: staging::Read<'_>,
        whole: bool,
        last: Option<&staging::Frame>,
    ) -> Result<Option<Staged>, CaptureError> {
        let w = area.right.saturating_sub(area.left);
        let h = area.bottom.saturating_sub(area.top);
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let row = w as usize * bytes_per_pixel(format) as usize;
        let mut offset = (0, 0);
        let mut copy = Some((*area, 0, 0));
        // A selection of any size can use a completed edge read. Otherwise only
        // a large part borrows a texture and uses its top-left corner.
        let need = staging::Shape::new(self.device, format, w, h);
        let bytes = row.saturating_mul(h as usize);
        let borrowed = staging::take(need, frame, whole, bytes, last);
        let (staging, lease) = if let Some((shape, kept, transfer)) = borrowed {
            use staging::Transfer;
            if !matches!(transfer, Transfer::Copy) {
                if area.right > shape.w || area.bottom > shape.h {
                    return Err(CaptureError::Unsupported);
                }
                offset = (area.left * bytes_per_pixel(format), area.top);
                // The selected background still lives at monitor coordinates.
                // Keep it there even for a crop, replacing just the pointer overlap.
                copy = match transfer {
                    Transfer::Pointer(p) => Some((p, p.left, p.top)),
                    _ => None,
                };
            }
            let texture = match kept {
                Some(texture) => texture,
                None => self.texture(w, h, format, Use::Staging, None)?,
            };
            (
                texture.clone(),
                Some(Rc::new(staging::Lease::keep(
                    shape,
                    texture,
                    copy.is_none(),
                ))),
            )
        } else {
            (self.texture(w, h, format, Use::Staging, None)?, None)
        };
        if let Some((ref source, x, y)) = copy {
            // SAFETY: different, unmapped textures on our device with the same format.
            // The requested area fits at (0, 0). A pointer patch is clipped to the
            // request and its original coordinates were checked against the texture above.
            unsafe {
                self.context
                    .CopySubresourceRegion(&staging, 0, x, y, 0, src, 0, Some(source))
            };
        }
        Ok(Some(Staged {
            context: self.context.clone(),
            texture: staging,
            offset,
            pending: copy.is_some(),
            #[cfg(test)]
            cached: copy.is_none().then_some(offset),
            #[cfg(test)]
            copied: copy.map(|(source, ..)| source),
            rows: h as usize,
            row,
            lease,
        }))
    }
}

/// A staging texture the graphics card copies a picture into (`Gpu::stage`). Holds its
/// own references: the source may be released meanwhile.
pub(crate) struct Staged {
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    /// Left offset in bytes and top row in the staging texture.
    offset: (u32, u32),
    /// A copy was submitted, including a patch onto an earlier completed read.
    pending: bool,
    #[cfg(test)]
    cached: Option<(u32, u32)>,
    #[cfg(test)]
    copied: Option<D3D11_BOX>,
    rows: usize,
    /// Bytes of one row of pixels.
    row: usize,
    /// Only pooled textures need to coordinate their return with the last map.
    lease: Option<Rc<staging::Lease>>,
}

impl Staged {
    /// Maps the texture and hands `f` its rows (`rows` rows of `row` bytes, `pitch` apart),
    /// then unmaps it. With `wait` false, `Ok(None)` while the graphics card has not finished
    /// the copy (`D3D11_MAP_FLAG_DO_NOT_WAIT`, `DXGI_ERROR_WAS_STILL_DRAWING`): ask again
    /// later. With `wait`, blocks until the copy is done.
    pub(crate) fn map_rows<R>(
        &self,
        wait: bool,
        f: impl FnOnce(&[u8], usize) -> R,
    ) -> Result<Option<R>, CaptureError> {
        Ok(self.map(wait)?.map(|m| f(m.data(), m.pitch())))
    }

    /// Maps the texture until the [`Mapped`] given back is dropped. `Ok(None)` while the
    /// graphics card has not finished the copy and `wait` is false, as [`Staged::map_rows`].
    pub(crate) fn map(&self, wait: bool) -> Result<Option<Mapped>, CaptureError> {
        let flags = if wait {
            0
        } else {
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if let Some(lease) = &self.lease {
            lease.set_mapped(false);
        }
        // SAFETY: a staging texture with CPU read access, not mapped: each map's `Mapped`
        // unmaps it as it drops, and callers keep at most one at a time. Without DO_NOT_WAIT,
        // Map waits for the copy.
        let result = unsafe {
            self.context
                .Map(&self.texture, 0, D3D11_MAP_READ, flags, Some(&mut mapped))
        };
        match result {
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
            Err(e) => return Err(capture_error("Map", &e)),
            Ok(()) => {}
        }
        let pitch = mapped.RowPitch as usize;
        let (left, top) = self.offset;
        let left = left as usize;
        let usable = !mapped.pData.is_null() && pitch >= left + self.row && self.rows > 0;
        // The entire crop was checked against the texture's dimensions in stage_part.
        // Even a smaller selection still uses the whole image's (possibly padded) pitch.
        let offset = top as usize * pitch + left;
        let m = Mapped {
            context: self.context.clone(),
            texture: self.texture.clone(),
            _lease: self.lease.clone(),
            rows: MappedRows {
                data: mapped.pData.cast::<u8>().cast_const().wrapping_add(offset),
                len: if usable {
                    pitch * (self.rows - 1) + self.row
                } else {
                    0
                },
                pitch,
            },
        };
        if !usable {
            // Unmapped again as it drops.
            drop(m);
            return Err(CaptureError::Unsupported);
        }
        if let Some(lease) = &self.lease {
            lease.set_mapped(true);
        }
        Ok(Some(m))
    }
}

/// A [`Staged`] texture while it is mapped: unmapped when dropped, on the thread that
/// mapped it (the one that uses the immediate context).
pub(crate) struct Mapped {
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    /// Dropped after the unmap ([`Drop`] runs before the fields drop), so a kept texture goes
    /// back only once nothing reads it.
    _lease: Option<Rc<staging::Lease>>,
    rows: MappedRows,
}

impl Mapped {
    /// The rows, `pitch` bytes apart, as the graphics card left them.
    pub(crate) fn data(&self) -> &[u8] {
        // SAFETY: the texture stays mapped while `self` lives.
        unsafe { self.rows.data() }
    }

    /// Bytes from one row's start to the next's.
    pub(crate) fn pitch(&self) -> usize {
        self.rows.pitch
    }

    /// The rows, to be read on another thread while `self` lives.
    pub(crate) fn rows(&self) -> MappedRows {
        self.rows
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: the texture was mapped by `Staged::map`; nothing reads its bytes any more:
        // `data()` borrows `self`, and whoever lent `rows()` to another thread waited for it
        // to finish before dropping this.
        unsafe { self.context.Unmap(&self.texture, 0) };
    }
}

/// The address and layout of a [`Mapped`] texture's rows, sendable to the copy thread.
#[derive(Clone, Copy)]
pub(crate) struct MappedRows {
    data: *const u8,
    len: usize,
    pitch: usize,
}

// SAFETY: a plain address of memory the mapping keeps valid; reading it from another thread
// is allowed (only Map and Unmap belong to the context's thread). Whoever sends it keeps the
// `Mapped` alive until the reading thread is done.
unsafe impl Send for MappedRows {}

impl MappedRows {
    /// The rows.
    ///
    /// # Safety
    /// The [`Mapped`] these came from is alive (not unmapped) for as long as the slice is used.
    pub(crate) unsafe fn data(&self) -> &[u8] {
        if self.data.is_null() {
            return &[];
        }
        // SAFETY: while mapped (the caller's promise), `data` holds `len` readable bytes.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }

    /// Bytes from one row's start to the next's.
    pub(crate) fn pitch(&self) -> usize {
        self.pitch
    }
}

fn bytes_per_pixel(format: DXGI_FORMAT) -> u32 {
    if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        8
    } else {
        4
    }
}

/// Sorts a Windows error into the capture errors.
fn capture_error(context: &'static str, e: &windows::core::Error) -> CaptureError {
    let code = e.code();
    if [
        DXGI_ERROR_ACCESS_LOST,
        DXGI_ERROR_ACCESS_DENIED,
        DXGI_ERROR_SESSION_DISCONNECTED,
        E_ACCESSDENIED,
    ]
    .contains(&code)
    {
        CaptureError::AccessLost
    } else if [
        DXGI_ERROR_UNSUPPORTED,
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
        E_NOINTERFACE,
    ]
    .contains(&code)
    {
        CaptureError::Unsupported
    } else {
        CaptureError::Win(WinError::new(context, code.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::rect;

    use Method::{Duplication as D, GraphicsCapture as G, ScreenCopy as S};

    #[test]
    fn a_matching_output_can_start_duplication_before_the_next_probe() {
        let first = HMONITOR(std::ptr::without_provenance_mut(1));
        let second = HMONITOR(std::ptr::without_provenance_mut(2));
        let probes = std::cell::Cell::new(0);
        let mut find = outputs_by_monitor(std::iter::from_fn(|| {
            probes.set(probes.get() + 1);
            match probes.get() {
                1 => Some((first, 'a')),
                2 => Some((second, 'b')),
                _ => None,
            }
        }));
        assert_eq!(find(first), Some('a'));
        assert_eq!(probes.get(), 1);
        assert_eq!(find(second), Some('b'));
        assert_eq!(probes.get(), 2);
    }

    #[test]
    fn skipped_outputs_keep_their_order_and_the_first_error_ends_enumeration() {
        let first = HMONITOR(std::ptr::without_provenance_mut(1));
        let second = HMONITOR(std::ptr::without_provenance_mut(2));
        let missing = HMONITOR(std::ptr::without_provenance_mut(3));
        let late = HMONITOR(std::ptr::without_provenance_mut(4));
        let mut find = outputs_by_monitor((0..).map_while(|i| match i {
            0 => Some((first, 'a')),
            1 => Some((first, 'b')),
            2 => Some((second, 'c')),
            4 => Some((late, 'd')),
            _ => None,
        }));
        assert_eq!(find(second), Some('c'));
        assert_eq!(find(missing), None);
        assert_eq!(find(first), Some('a'));
        assert_eq!(find(late), None);
    }

    fn generated_frame(device: &ID3D11Device, shade: u8) -> (Frozen, snip_geometry::Bitmap) {
        frame_at(device, shade, rect(-64, 0, 0, 32))
    }

    fn frame_at(device: &ID3D11Device, shade: u8, bounds: Rect) -> (Frozen, snip_geometry::Bitmap) {
        let layout = Layout::new(vec![snip_geometry::Monitor {
            id: MonitorId(7),
            bounds,
            scale_percent: 150,
            hdr: false,
        }])
        .unwrap();
        let picture = patterned_picture(bounds, shade);
        let mut frozen =
            Frozen::from_pictures(device, &layout, std::slice::from_ref(&picture)).unwrap();
        frozen.monitors[0].method = D;
        (frozen, picture)
    }

    fn patterned_picture(bounds: Rect, shade: u8) -> snip_geometry::Bitmap {
        let mut picture = snip_geometry::Bitmap::new(bounds.size());
        for (i, p) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [shade, (i % 251) as u8, 255 - shade, 255];
        }
        picture
    }

    fn two_displays(
        device: &ID3D11Device,
        left: Rect,
        right: Rect,
    ) -> (Frozen, [snip_geometry::Bitmap; 2]) {
        let monitors = [(1, left), (2, right)].map(|(id, bounds)| snip_geometry::Monitor {
            id: MonitorId(id),
            bounds,
            scale_percent: 100,
            hdr: false,
        });
        let layout = Layout::new(monitors.into()).unwrap();
        let pictures = [patterned_picture(left, 21), patterned_picture(right, 190)];
        (
            Frozen::from_pictures(device, &layout, &pictures).unwrap(),
            pictures,
        )
    }

    pub(super) fn check_rows(staged: &Staged, picture: &snip_geometry::Bitmap) {
        let mapped = staged.map(true).unwrap().unwrap();
        let row = picture.size.w as usize * 4;
        assert_eq!(staged.row, row);
        assert_eq!(staged.rows, picture.size.h as usize);
        for (y, expected) in picture.bgra.chunks_exact(row).enumerate() {
            let start = y * mapped.pitch();
            assert!(
                &mapped.data()[start..start + row] == expected,
                "different row {y}"
            );
        }
    }

    #[test]
    fn the_first_display_leaves_the_second_its_completed_pixels() {
        let _serial = crate::staging::tests::SERIAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (device, _) = crate::staging::tests::software_device();
        let left = rect(-640, 0, 0, 480);
        let right = rect(0, 0, 640, 480);
        let (frame, pictures) = two_displays(&device, left, right);
        // Put back the completed right-hand analysis first, then a fitting spare.
        let analysis = frame.stage_parts(right, true).unwrap();
        let spare = frame.stage_parts(left, false).unwrap();
        check_rows(&analysis[0].1, &pictures[1]);
        drop(analysis);
        check_rows(&spare[0].1, &pictures[0]);
        drop(spare);
        assert_eq!(staging::kept_on(&device), 2);

        let both = frame.stage_parts(left.union(&right), false).unwrap();
        check_rows(&both[0].1, &pictures[0]);
        check_rows(&both[1].1, &pictures[1]);
        assert_eq!(both[0].1.cached, None);
        assert_eq!(both[1].1.cached, Some((0, 0)));
        drop(both);
        staging::release_of(&device);
    }

    #[test]
    fn a_small_last_part_does_not_displace_another_completed_picture() {
        let _serial = crate::staging::tests::SERIAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (device, _) = crate::staging::tests::software_device();
        let left = rect(-640, 0, 0, 480);
        let right = rect(0, 0, 640, 480);
        let (frame, pictures) = two_displays(&device, left, right);
        let (other, earlier) = frame_at(&device, 72, left);
        let right_read = frame.stage_parts(right, true).unwrap();
        let other_read = other.stage_parts(left, true).unwrap();
        check_rows(&right_read[0].1, &pictures[1]);
        drop(right_read);
        check_rows(&other_read[0].1, &earlier);
        drop(other_read);
        assert_eq!(staging::kept_on(&device), 2);

        // A narrow strip uses its own small texture on a miss. Saving it at the
        // expense of another whole monitor can cost much more on a later read.
        let parts = frame.stage_parts(rect(-640, 0, 20, 480), false).unwrap();
        check_rows(&parts[0].1, &pictures[0]);
        check_rows(&parts[1].1, &pictures[1].crop(rect(0, 0, 20, 480)).unwrap());
        drop(parts);
        let again = other.stage_parts(left, false).unwrap();
        assert_eq!(again[0].1.cached, Some((0, 0)));
        check_rows(&again[0].1, &earlier);
        drop(again);
        staging::release_of(&device);
    }

    #[test]
    fn a_map_needs_a_shared_lease_only_for_a_pooled_texture() {
        let _serial = staging::tests::SERIAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (device, _) = staging::tests::software_device();
        let bounds = rect(0, 0, 512, 512);
        let (frame, image) = frame_at(&device, 19, bounds);
        let cursor = rect(73, 82, 105, 114);
        for (area, pooled) in [
            (cursor, false),
            (rect(1, 0, 512, 512), false),
            (bounds, true),
            (cursor, true),
        ] {
            let staged = frame.stage_parts(area, true).unwrap().pop().unwrap().1;
            let mapped = staged.map(true).unwrap().unwrap();
            let shared = staged.lease.is_some();
            drop(staged);
            assert_eq!(staging::kept_on(&device), 0);
            // Even a one-off map owns its texture until the unmap.
            let expected = image.crop(area).unwrap();
            let row = area.width() as usize * 4;
            for (y, bytes) in expected.bgra.chunks_exact(row).enumerate() {
                let at = y * mapped.pitch();
                assert_eq!(&mapped.data()[at..at + row], bytes);
            }
            assert_eq!(shared, pooled);
            drop(mapped);
            assert_eq!(staging::kept_on(&device), usize::from(pooled));
        }
        staging::release_of(&device);
    }

    #[test]
    fn small_selections_use_their_own_finished_edge_read_even_after_a_cancelled_drag() {
        let _serial = crate::staging::tests::SERIAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (device, _) = crate::staging::tests::software_device();
        let bounds = rect(-731, -241, 0, 350);
        let (frame, image) = frame_at(&device, 23, bounds);
        let (other, _) = frame_at(&device, 211, bounds);
        let crop = rect(-400, 50, 0, 350);
        let pixel = rect(-1, 349, 0, 350);
        let stage = |f: &Frozen, area| f.stage_parts(area, false).unwrap().pop().unwrap().1;
        assert_eq!(stage(&frame, crop).cached, None);
        assert_eq!(staging::kept_on(&device), 0);

        crate::start_luma_read(&frame, bounds, vec![])
            .unwrap()
            .wait()
            .unwrap();
        let unrelated = stage(&other, crop);
        assert_eq!(unrelated.cached, None);
        assert_eq!(staging::kept_on(&device), 1);
        let drag = stage(&frame, crop);
        assert_eq!(drag.cached, Some((331 * 4, 291)));
        assert_eq!(stage(&frame, pixel).cached, None, "still on loan");
        drop(drag);

        for area in [pixel, crop] {
            let local = area.translate(731, 241);
            let part = stage(&frame, area);
            assert_eq!(part.cached, Some((local.left as u32 * 4, local.top as u32)));
            drop(part);
            let selection = snip_geometry::Region::Rect(area);
            assert_eq!(
                crate::read_region(&frame, &selection).unwrap(),
                image.crop(local).unwrap()
            );
        }
        staging::release_of(&device);
        assert_eq!(stage(&frame, crop).cached, None, "trimmed");
        assert_eq!(staging::kept_on(&device), 0);
    }

    #[test]
    fn a_crop_can_use_only_a_completed_unmapped_copy_of_its_own_frame() {
        let _serial = crate::staging::tests::SERIAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (device, _) = crate::staging::tests::software_device();
        let bounds = rect(-731, -241, 0, 350);
        let crop = rect(-621, -157, 0, 350);
        let (f, image) = frame_at(&device, 23, bounds);
        let (other, changed) = frame_at(&device, 211, bounds);
        let region = snip_geometry::Region::Rect(crop);
        let expected = image.crop(crop.translate(731, 241)).unwrap();
        let stage = |area, clean| f.stage_parts(area, clean).unwrap().pop().unwrap().1;

        drop(stage(bounds, true)); // Cancelled before mapping.
        assert_eq!(stage(crop, false).cached, None);
        let all = stage(bounds, true);
        let held = all.map(true).unwrap().unwrap();
        drop(all);
        assert_eq!(
            stage(crop, false).cached,
            None,
            "the copy thread still owns the map"
        );
        drop(held);
        let same = stage(crop, false);
        assert_eq!(
            same.cached,
            Some((110 * 4, 84)),
            "prefer the full image to a smaller spare"
        );
        drop(same.map(true).unwrap().unwrap());
        drop(same);
        assert_eq!(crate::read_region(&f, &region).unwrap(), expected);
        assert_eq!(
            crate::read_region(&other, &snip_geometry::Region::Rect(bounds)).unwrap(),
            changed
        );
        assert_eq!(
            stage(crop, false).cached,
            None,
            "a different frame overwrote it"
        );
        assert_eq!(crate::read_region(&f, &region).unwrap(), expected);
        crate::start_luma_read(&f, bounds, vec![])
            .unwrap()
            .wait()
            .unwrap();
        staging::release_of(&device);
        assert_eq!(stage(crop, false).cached, None, "trimmed");
        staging::release_of(&device);
    }

    #[test]
    fn a_reused_destination_never_identifies_the_old_staged_pixels() {
        let _serial = crate::staging::tests::SERIAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (device, _) = crate::staging::tests::software_device();
        let bounds = rect(0, 0, 613, 571);
        let (first, original) = frame_at(&device, 23, bounds);
        let (mut second, expected) = frame_at(&device, 211, bounds);
        let all = snip_geometry::Region::Rect(bounds);
        assert_eq!(
            crate::start_read_without_pointer(&first, &all)
                .unwrap()
                .wait()
                .unwrap()
                .bitmap,
            original
        );
        let mut warm = first.into_pictures().unwrap().attach(None);
        let mut ahead = take_picture(&mut warm.pictures, &second.layout.monitors()[0]);
        let screen = Screen {
            handle: HMONITOR::default(),
            device: [0; 32],
        };
        let shot = keep(
            &second.gpu(),
            &second.monitors[0].texture,
            &screen,
            bounds,
            false,
            &mut ahead,
        )
        .unwrap();
        assert!(ahead.is_none());
        second.monitors[0].texture = shot.texture;
        assert_eq!(
            crate::start_read_without_pointer(&second, &all)
                .unwrap()
                .wait()
                .unwrap()
                .bitmap,
            expected
        );
        assert_eq!(crate::read_region(&second, &all).unwrap(), expected);
        staging::release_of(&device);
    }

    #[test]
    fn recycling_a_finished_picture_keeps_reads_in_flight_separate() {
        let (device, _) = crate::staging::tests::software_device();
        let (first, original) = generated_frame(&device, 23);
        let monitor = first.layout.monitors()[0].clone();
        let region = snip_geometry::Region::Rect(monitor.bounds);
        let crop = snip_geometry::Region::Rect(rect(-42, 4, -10, 25));
        let cropped = crate::read_region(&first, &crop).unwrap();
        let mut read = crate::start_read(&first, &region).unwrap();
        let mut part = crate::start_read(&first, &crop).unwrap();
        let address = first.monitors[0].texture.as_raw();
        let spare = first.into_pictures().unwrap();
        // A cancelled prefix hands the destinations back without using them.
        let spare = spare.attach(None).into_pictures().unwrap();
        let mut warm = spare.attach(None);
        let mut ahead = take_picture(&mut warm.pictures, &monitor);
        assert!(take_picture(&mut warm.pictures, &monitor).is_none());
        let (mut second, expected) = generated_frame(&device, 211);
        let screen = Screen {
            handle: HMONITOR::default(),
            device: [0; 32],
        };
        let shot = keep(
            &second.gpu(),
            &second.monitors[0].texture,
            &screen,
            monitor.bounds,
            false,
            &mut ahead,
        )
        .unwrap();
        assert!(ahead.is_none());
        assert_eq!(shot.texture.as_raw(), address);
        second.monitors[0].texture = shot.texture;
        assert_eq!(crate::read_region(&second, &region).unwrap(), expected);
        assert_eq!(part.wait().unwrap().bitmap, cropped);
        assert_eq!(read.wait().unwrap().bitmap, original);
    }

    #[test]
    fn spare_pictures_reject_a_different_device_layout_or_capture_path() {
        let (device, _) = crate::staging::tests::software_device();
        let (other, _) = crate::staging::tests::software_device();
        let (frame, _) = generated_frame(&device, 0);
        let mut changed = frame.layout.monitors()[0].clone();
        let spare = frame.into_pictures().unwrap();
        let mut warm = spare.attach(None);
        let same = changed.clone();
        changed.id = MonitorId(8);
        assert!(take_picture(&mut warm.pictures, &changed).is_none());
        changed = same.clone();
        changed.scale_percent = 200;
        assert!(take_picture(&mut warm.pictures, &changed).is_none());
        changed = same;
        changed.hdr = true;
        assert!(take_picture(&mut warm.pictures, &changed).is_none());
        changed.hdr = false;
        changed.bounds.left += 1;
        assert!(take_picture(&mut warm.pictures, &changed).is_none());
        let spare = warm.into_pictures().unwrap();
        let (other_frame, _) = generated_frame(&other, 0);
        let mut other_sessions = other_frame.into_pictures().unwrap().attach(None);
        other_sessions.pictures.clear();
        assert!(spare.attach(Some(other_sessions)).pictures.is_empty());
        let (mut abandoned, _) = generated_frame(&device, 0);
        abandoned.monitors[0].duplication_pointer = Some(dda(false));
        assert!(abandoned.into_pictures().is_none());
        for (method, hdr, clean) in [
            (S, false, Clean::NotNeeded),
            (G, false, Clean::NotNeeded),
            (D, true, Clean::NotNeeded),
            (D, false, Clean::Replaced(Duration::ZERO)),
        ] {
            let (mut frame, _) = generated_frame(&device, 0);
            let m = &mut frame.monitors[0];
            (m.method, m.hdr, m.clean) = (method, hdr, clean);
            assert!(frame.into_pictures().is_none());
        }
    }

    #[test]
    fn spare_pictures_leave_out_worker_inputs_and_abandoned_hdr_targets() {
        let (device, _) = crate::staging::tests::software_device();
        for discard in [false, true] {
            let (mut frame, clean) = generated_frame(&device, 1);
            frame.clean_when_waited_for(0, clean).unwrap();
            if discard {
                // A worker might already hold its own reference even if we
                // no longer need its answer for this crop.
                frame.settle_for_output(rect(0, 0, 32, 32));
                assert!(!frame.clean_pending());
            }
            assert!(frame.into_pictures().is_none());
        }

        let (frame, _) = generated_frame(&device, 2);
        let mut warm = frame.into_pictures().unwrap().attach(None);
        warm.pictures[0].0.hdr = true;
        assert!(warm.into_pictures().is_none());
    }

    fn dda(separate: bool) -> DuplicationPointer {
        DuplicationPointer {
            updated: true,
            separate,
            x: 0,
            y: 0,
            drawn_here: true,
        }
    }

    /// Desktop Duplication's pointer position counts only while it shows the pointer apart:
    /// otherwise it is undefined, and a stale (0, 0) would patch the monitor's corner (found
    /// in review).
    #[test]
    fn a_pointer_position_counts_only_while_the_pointer_is_shown_apart() {
        let bounds = rect(1920, 0, 3840, 1080);
        assert_eq!(duplication_place(Some(dda(false)), bounds), None);
        assert_eq!(
            duplication_place(Some(dda(true)), bounds),
            Some(snip_geometry::Point { x: 1920, y: 0 })
        );
    }

    /// A frame goes into the texture made ahead for it when that one fits; one that does not
    /// fit is left as it was and the frame goes into a new texture. The copies are only sent:
    /// waiting with `GPU_WAIT`'s deadline would fail the test on a loaded machine.
    #[test]
    fn a_frame_goes_into_the_picture_made_ahead_when_it_fits() {
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
        };
        let (mut device, mut context) = (None, None);
        // SAFETY: plain device creation; the out pointers are live locals.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .unwrap();
        let (device, context) = (device.unwrap(), context.unwrap());
        let gpu = Gpu {
            device: &device,
            context: &context,
            owns_context: true,
        };
        let new = |w, h| {
            gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Shown, None)
                .unwrap()
        };
        let screen = Screen {
            handle: HMONITOR::default(),
            device: [0; 32],
        };
        let bounds = rect(0, 0, 64, 32);
        let src = new(64, 32);
        let mut ahead = Some(new(64, 32));
        let made = ahead.as_ref().map(Interface::as_raw);
        let shot = keep(&gpu, &src, &screen, bounds, false, &mut ahead).unwrap();
        assert!(ahead.is_none());
        assert_eq!(Some(shot.texture.as_raw()), made);
        let mut other = Some(new(32, 32));
        let shot = keep(&gpu, &src, &screen, bounds, false, &mut other).unwrap();
        let other = other.expect("left as it was");
        assert_ne!(shot.texture.as_raw(), other.as_raw());
        assert!(fits(&shot.texture, 64, 32));
    }

    #[test]
    fn pointer_only_frames_have_no_desktop_image() {
        let pointer_only = DXGI_OUTDUPL_FRAME_INFO {
            LastMouseUpdateTime: 42,
            ..Default::default()
        };
        assert!(!has_desktop_image(&pointer_only));
        let image = DXGI_OUTDUPL_FRAME_INFO {
            LastPresentTime: 42,
            AccumulatedFrames: 1,
            ..Default::default()
        };
        assert!(has_desktop_image(&image));
    }

    fn frame(mouse_time: i64, visible: bool, x: i32) -> DXGI_OUTDUPL_FRAME_INFO {
        let mut info = DXGI_OUTDUPL_FRAME_INFO {
            LastMouseUpdateTime: mouse_time,
            ..Default::default()
        };
        info.PointerPosition.Visible = visible.into();
        info.PointerPosition.Position.x = x;
        info
    }

    #[test]
    fn the_pointer_state_carries_over_frames_without_pointer_information() {
        let mut p = DuplicationPointer {
            updated: false,
            ..dda(false)
        };
        // A pointer-only frame says the card shows it apart; the desktop frame after it has
        // no pointer information (no change), which must not undo that.
        p.take_frame(&frame(7, true, 40));
        p.take_frame(&frame(0, false, 0));
        assert!(p.updated && p.separate && p.x == 40);
        assert!(!p.in_picture());
        // A later frame says the pointer is no longer apart (Windows draws it in software).
        p.take_frame(&frame(9, false, 41));
        assert!(p.in_picture());
    }

    #[test]
    fn a_picture_holds_the_pointer_as_its_method_tells() {
        // Duplication uses the session's last pointer state, including when no update arrived.
        let pointer = |updated, separate, drawn_here| DuplicationPointer {
            updated,
            separate,
            x: 10,
            y: 20,
            drawn_here,
        };
        for (p, expected) in [
            (dda(false), true),
            (dda(true), false),
            (pointer(true, false, true), true),
            (pointer(true, true, true), false),
            (pointer(true, false, false), false),
            (pointer(false, false, false), false),
            (pointer(false, false, true), true),
        ] {
            assert_eq!(p.in_picture(), expected, "duplication state {p:?}");
            let held = holds_pointer(Some(&p), false, true);
            assert_eq!(held, expected, "picture {p:?}");
        }
        // Graphics Capture that could not leave the pointer out, with the pointer here.
        assert!(holds_pointer(None, true, true));
        assert!(!holds_pointer(None, true, false));
        // Graphics Capture with the pointer left out, and the screen copy: never.
        assert!(!holds_pointer(None, false, true));
    }

    #[test]
    fn methods_keep_the_given_order_without_repeats() {
        assert_eq!(methods_for(&Method::ALL, true).as_slice(), &[D, G, S]);
        assert_eq!(methods_for(&[S, G, S, G], true).as_slice(), &[S, G]);
    }

    #[test]
    fn only_upright_outputs_can_use_a_duplication_frame_as_is() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
        };

        assert!(upright(DXGI_MODE_ROTATION_UNSPECIFIED));
        assert!(upright(DXGI_MODE_ROTATION_IDENTITY));
        assert!(!upright(DXGI_MODE_ROTATION_ROTATE90));
        assert!(!upright(DXGI_MODE_ROTATION_ROTATE180));
        assert!(!upright(DXGI_MODE_ROTATION_ROTATE270));
    }

    #[test]
    fn duplication_is_skipped_on_another_adapter() {
        assert_eq!(methods_for(&Method::ALL, false).as_slice(), &[G, S]);
        assert!(methods_for(&[D], false).as_slice().is_empty());
    }

    #[test]
    fn an_empty_pool_waits_but_device_loss_ends_the_frame_wait() {
        use windows::core::Error;

        // A notification is already queued. Only a genuinely empty pool should
        // consume it and ask for another frame.
        let after = |error| {
            let (send, arrived) = mpsc::channel();
            send.send(()).unwrap();
            let mut first = Some(error);
            let result = wait_for_capture_frame(|| first.take().map_or(Ok(7), Err), Some(&arrived));
            (result, arrived.try_recv().is_ok())
        };
        assert_eq!(after(Error::empty()), (Ok(7), false));
        for code in [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET] {
            let error = Error::from_hresult(code);
            let expected = capture_error("TryGetNextFrame", &error);
            assert_eq!(after(error), (Err(expected), true));
        }
    }

    #[test]
    fn full_screen_game_freeze_disables_deferred_clean_capture() {
        use PointerAction::{DeferToWorker, KeepFinal, TryNextSync};

        // Full-screen games keep the immediate picture even on a protected device.
        let game = |method, rest: &[Method], protected| {
            pointer_action(method, rest, CleanPolicy::KeepImmediate, protected)
        };
        assert_eq!(game(D, &[G, S], true), KeepFinal);
        assert_eq!(game(D, &[G, S], false), KeepFinal);
        assert_eq!(game(G, &[S], true), KeepFinal);

        // Only a protected duplication device with Graphics Capture left may use the worker.
        let desktop = |method, rest: &[Method], protected| {
            pointer_action(method, rest, CleanPolicy::Defer, protected)
        };
        assert_eq!(desktop(D, &[G, S], true), DeferToWorker);
        assert_eq!(desktop(D, &[G], true), DeferToWorker);
        assert_eq!(desktop(D, &[G, S], false), TryNextSync);
        assert_eq!(desktop(D, &[S], true), TryNextSync);
        assert_eq!(desktop(D, &[], true), TryNextSync);
        assert_eq!(desktop(G, &[S], true), TryNextSync);
    }

    #[test]
    fn a_late_hdr_query_cannot_restore_the_previous_displays_white_level() {
        let levels = Mutex::new(WhiteLevels::default());
        let device = [1; 32];
        let old = cached_white_nits(&levels, &device, || {
            // A display change and the new capture both happen while the clean
            // worker is still querying the old monitor under the same name.
            levels.lock().unwrap().clear();
            assert_eq!(cached_white_nits(&levels, &device, || 160.0), 160.0);
            240.0
        });
        assert_eq!(old, 240.0);
        assert_eq!(
            cached_white_nits(&levels, &device, || unreachable!()),
            160.0
        );
    }

    #[test]
    fn same_name_compares_nul_terminated_utf16_ascii_case_insensitively() {
        let u16s = |s: &str| s.encode_utf16().chain([0, 99, 100]).collect::<Vec<u16>>();
        assert!(same_name(&u16s(r"\\.\DISPLAY1"), &u16s(r"\\.\display1")));
        assert!(!same_name(&u16s(r"\\.\DISPLAY1"), &u16s(r"\\.\DISPLAY2")));
        assert!(!same_name(&u16s(r"\\.\DISPLAY1"), &u16s(r"\\.\DISPLAY10")));
    }
}
