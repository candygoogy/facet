//! The device, the targets painted into, and images.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, Rect, RectF, Size};
use snip_win::{CopyJob, Taken, Wake, WinError, copy_off_thread};
use windows::Win32::Foundation::{
    CloseHandle, D2DERR_RECREATE_TARGET, HANDLE, HMODULE, HWND, POINT, RECT, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED,
    D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES, D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND,
    D2D1_DASH_STYLE_SOLID, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_MULTI_THREADED,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_LINE_JOIN_ROUND, D2D1_MAP_OPTIONS_READ,
    D2D1_STROKE_STYLE_PROPERTIES1, D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device,
    ID2D1DeviceContext, ID2D1DeviceContext1, ID2D1Factory1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
    D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Multithread, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_BORDER_MODE_HARD,
    DCOMPOSITION_OPACITY_MODE_MULTIPLY, DCompositionCreateDevice2, IDCompositionAnimation,
    IDCompositionClip, IDCompositionDevice, IDCompositionEffect, IDCompositionEffectGroup,
    IDCompositionScaleTransform, IDCompositionSurface, IDCompositionTarget,
    IDCompositionVirtualSurface, IDCompositionVisual, IDCompositionVisual2,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_PIXEL_GEOMETRY_FLAT,
    DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC, DWriteCreateFactory, IDWriteFactory,
    IDWriteRenderingParams,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_WAS_STILL_DRAWING, DXGI_FRAME_PRESENTATION_MODE_COMPOSED,
    DXGI_FRAME_PRESENTATION_MODE_NONE, DXGI_FRAME_PRESENTATION_MODE_OVERLAY, DXGI_FRAME_STATISTICS,
    DXGI_FRAME_STATISTICS_MEDIA, DXGI_PRESENT, DXGI_PRESENT_PARAMETERS, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice,
    IDXGIDevice3, IDXGIFactory1, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, IDXGISwapChain2,
    IDXGISwapChainMedia,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
use windows::core::Interface;

use crate::backdrop::{
    DIM_DARK_CENTER, DIM_LIGHT_CENTER, VIGNETTE_SIZE, dim_edge, vignette_bitmap,
};
use crate::controls::LightFade;
use crate::easing::CubicCurve;

mod content_fade;
mod dot;
mod hint_layer;
mod selection_line;
pub(crate) mod tiles;
mod underlay;
mod zone_line;
use crate::painter::{
    Backdrop, FormatCache, InkCache, Painter, PreviewLayers, Scratch, SharedFormats,
};
pub use dot::{Dot, DotOpacity, pulse_opacity};
pub use hint_layer::{HintLayer, HintView};
pub use selection_line::SelectionLine;
pub use underlay::{UnderlayLayer, UnderlayUpdate};
pub use zone_line::ZoneLine;

/// Maps a `windows` error to a [`WinError`] with `context`.
pub(crate) fn win(context: &'static str) -> impl FnOnce(windows::core::Error) -> WinError {
    move |e| WinError::new(context, e.code().0)
}

/// The error of every call made on a lost device.
pub(crate) fn lost() -> WinError {
    WinError::new("render: graphics device lost", DXGI_ERROR_DEVICE_REMOVED.0)
}

/// Whether `code` says the device is gone and everything on it must be made again.
pub(crate) fn is_loss(code: i32) -> bool {
    [
        D2DERR_RECREATE_TARGET,
        DXGI_ERROR_DEVICE_REMOVED,
        DXGI_ERROR_DEVICE_RESET,
    ]
    .iter()
    .any(|c| c.0 == code)
}

/// Which renderer draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// The graphics card that drives the primary monitor.
    Hardware,
    /// Windows' software renderer (WARP). Deterministic, so picture tests use it.
    Software,
}

/// One Direct3D device with its Direct2D device. Shared by the renderer and everything
/// made on it, so each can tell when the device is gone.
pub(crate) struct DeviceState {
    pub(crate) d3d: ID3D11Device,
    d2d: ID2D1Device,
    /// A device context used only to make images; Direct2D bitmaps work in every
    /// device context of the same Direct2D device.
    resources: ID2D1DeviceContext,
    /// The small, repeated shadows drawn into fresh controls on this device.
    pub(crate) control_shadows: OnceCell<Rc<Backdrop>>,
    /// It is Windows' software renderer, however it was come by.
    pub(crate) software: bool,
    lost: Cell<bool>,
    /// Pictures copied to the graphics card ([`Renderer::image`]) and read back from it
    /// ([`Target::read_back`]), for tests that count them.
    #[cfg(feature = "test-support")]
    copies: Cell<(usize, usize)>,
    /// Staging textures of [`ReadBack`]s alive on this device, for tests.
    #[cfg(feature = "test-support")]
    staging: Cell<usize>,
}

#[cfg(feature = "test-support")]
thread_local! {
    /// Devices made on this thread ([`Renderer::devices_made`]), for tests.
    static DEVICES_MADE: Cell<usize> = const { Cell::new(0) };
    /// The hardware device fails as on a PC without a working graphics card
    /// ([`Renderer::fail_hardware`]), for tests.
    static HARDWARE_FAILS: Cell<bool> = const { Cell::new(false) };
}

/// The hardware device of [`DeviceState::create`], failing when a test asks it to.
fn hardware_or_test_failure(video: bool) -> Result<ID3D11Device, WinError> {
    #[cfg(feature = "test-support")]
    if HARDWARE_FAILS.with(Cell::get) {
        return Err(lost());
    }
    hardware_device(video)
}

impl DeviceState {
    fn create(
        factory: &ID2D1Factory1,
        backend: Backend,
        video: bool,
    ) -> Result<(DeviceState, Backend), WinError> {
        #[cfg(feature = "test-support")]
        DEVICES_MADE.with(|n| n.set(n.get() + 1));
        let (d3d, used) = match backend {
            Backend::Software => (
                create_d3d(None, D3D_DRIVER_TYPE_WARP, video)?,
                Backend::Software,
            ),
            Backend::Hardware => match hardware_or_test_failure(video) {
                Ok(d) => (d, Backend::Hardware),
                // Without a graphics card, Windows' software renderer is used.
                Err(_) => (
                    create_d3d(None, D3D_DRIVER_TYPE_WARP, video)?,
                    Backend::Software,
                ),
            },
        };
        Ok((DeviceState::on(factory, d3d)?, used))
    }

    /// The Direct2D device and its resource context on the Direct3D device `d3d`.
    fn on(factory: &ID2D1Factory1, d3d: ID3D11Device) -> Result<DeviceState, WinError> {
        let dxgi: IDXGIDevice = d3d.cast().map_err(win("render: IDXGIDevice"))?;
        // SAFETY: `dxgi` is a live device of this thread; the calls only read it.
        let (d2d, resources, adapter) = unsafe {
            let d2d = factory
                .CreateDevice(&dxgi)
                .map_err(win("render: ID2D1Factory1::CreateDevice"))?;
            let resources = d2d
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(win("render: CreateDeviceContext"))?;
            let adapter = dxgi.GetAdapter().and_then(|a| a.GetDesc());
            (d2d, resources, adapter)
        };
        Ok(DeviceState {
            d3d,
            d2d,
            resources,
            control_shadows: OnceCell::new(),
            // "Microsoft Basic Render Driver" has these two numbers on every PC.
            software: adapter.is_ok_and(|a| (a.VendorId, a.DeviceId) == (0x1414, 0x8c)),
            lost: Cell::new(false),
            #[cfg(feature = "test-support")]
            copies: Cell::new((0, 0)),
            #[cfg(feature = "test-support")]
            staging: Cell::new(0),
        })
    }

    fn is_lost(&self) -> bool {
        // SAFETY: a plain query on a live device.
        self.lost.get() || unsafe { self.d3d.GetDeviceRemovedReason() }.is_err()
    }

    /// Counts a copy to the graphics card (`up`) or back from it.
    #[cfg(feature = "test-support")]
    fn count(&self, up: bool) {
        let (to, from) = self.copies.get();
        self.copies
            .set(if up { (to + 1, from) } else { (to, from + 1) });
    }

    #[cfg(not(feature = "test-support"))]
    fn count(&self, _up: bool) {}

    pub(crate) fn mark_lost(&self) {
        self.lost.set(true);
    }

    pub(crate) fn check(&self) -> Result<(), WinError> {
        if self.is_lost() { Err(lost()) } else { Ok(()) }
    }
}

/// Creates a D3D11 device with BGRA support (needed by Direct2D), with the device's
/// immediate context protected for use from more than one thread. With `video`, it asks for
/// video support too (Media Foundation decodes and encodes on it), and goes without it when
/// the driver refuses.
fn create_d3d(
    adapter: Option<&IDXGIAdapter>,
    kind: D3D_DRIVER_TYPE,
    video: bool,
) -> Result<ID3D11Device, WinError> {
    if video {
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        if let Ok(device) = create_d3d_with(adapter, kind, flags) {
            return Ok(device);
        }
    }
    create_d3d_with(adapter, kind, D3D11_CREATE_DEVICE_BGRA_SUPPORT)
}

fn create_d3d_with(
    adapter: Option<&IDXGIAdapter>,
    kind: D3D_DRIVER_TYPE,
    flags: D3D11_CREATE_DEVICE_FLAG,
) -> Result<ID3D11Device, WinError> {
    let levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut device = None;
    // SAFETY: every pointer refers to a live local; `adapter` is a live adapter or none.
    unsafe {
        D3D11CreateDevice(
            adapter,
            kind,
            HMODULE::default(),
            flags,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    }
    .map_err(win("render: D3D11CreateDevice"))?;
    let device: ID3D11Device = device.ok_or(WinError::new("render: D3D11CreateDevice", 0))?;
    protect(&device);
    Ok(device)
}

/// Protects `device`'s immediate context for use from more than one thread: capture
/// (snip-capture) uses the same device, possibly from its worker thread.
fn protect(device: &ID3D11Device) {
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        // SAFETY: a flag on a live device; the old value it returns is not needed.
        let _ = unsafe { mt.SetMultithreadProtected(true) };
    }
}

/// The Direct2D and DirectWrite factories, and the fixed text settings.
fn factories() -> Result<(ID2D1Factory1, IDWriteFactory, IDWriteRenderingParams), WinError> {
    // SAFETY: factory creation with no options; nothing is borrowed.
    let (factory, dwrite) = unsafe {
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)
            .map_err(win("render: D2D1CreateFactory"))?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
            .map_err(win("render: DWriteCreateFactory"))?;
        (factory, dwrite)
    };
    // Fixed text settings, so text looks the same whatever the user's ClearType settings,
    // and picture tests do not depend on them: grayscale, natural symmetric.
    // SAFETY: plain values into a live factory.
    let text_params = unsafe {
        dwrite.CreateCustomRenderingParams(
            1.8,
            0.5,
            0.0,
            DWRITE_PIXEL_GEOMETRY_FLAT,
            DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
        )
    }
    .map_err(win("render: CreateCustomRenderingParams"))?;
    Ok((factory, dwrite, text_params))
}

/// The device on the adapter that drives the primary monitor, or on the default adapter
/// when no adapter reports that monitor (for example in a remote session).
fn hardware_device(video: bool) -> Result<ID3D11Device, WinError> {
    match primary_adapter() {
        Some(adapter) => create_d3d(Some(&adapter), D3D_DRIVER_TYPE_UNKNOWN, video)
            .or_else(|_| create_d3d(None, D3D_DRIVER_TYPE_HARDWARE, video)),
        None => create_d3d(None, D3D_DRIVER_TYPE_HARDWARE, video),
    }
}

fn primary_adapter() -> Option<IDXGIAdapter> {
    // SAFETY: plain queries; the loops stop at the first index the factory rejects.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let primary = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if output.GetDesc().is_ok_and(|d| d.Monitor == primary) {
                    return adapter.cast().ok();
                }
                o += 1;
            }
            a += 1;
        }
        None
    }
}

/// The device, Direct2D factory and text factory. Made at start-up and kept.
///
/// Not `Send`: it lives on the UI thread. Every window there can hold the same one (in an
/// `Rc`), each with its own targets and images. When the graphics card resets, every call
/// fails with a lost-device error ([`Renderer::device_lost`] turns true); whoever sees it
/// first calls [`Renderer::recover_if_lost`], which makes one new device for all of them,
/// and [`Renderer::generation`] changes: each holder then makes its targets and images
/// again.
pub struct Renderer {
    requested: Backend,
    /// Made on the video helper's device ([`Renderer::with_device`]): a device made after a
    /// reset has video support too.
    video: bool,
    used: Cell<Backend>,
    factory: ID2D1Factory1,
    text_params: IDWriteRenderingParams,
    /// Device-independent stroke styles, text formats/layouts, and geometries shared by all
    /// targets on this renderer so `warm_up` pre-populates frame 1 on real overlay windows.
    round: ID2D1StrokeStyle,
    flat: ID2D1StrokeStyle,
    shared_formats: Rc<RefCell<SharedFormats>>,
    dev: RefCell<Rc<DeviceState>>,
    /// How many devices were made after the first ([`Renderer::generation`]).
    generation: Cell<u64>,
    /// The dim's Studio Vignette pictures made so far for [`Renderer::for_layered_window`],
    /// by centre and edge opacity: every monitor's overlay window takes the same two, made
    /// once. Let go of by [`Renderer::trim_idle`].
    vignettes: RefCell<Vec<([u32; 2], Rc<Bitmap>)>>,
}

/// How many vignette pictures a renderer keeps: the dark and the light dim, and room for
/// another dim strength.
const VIGNETTES_KEPT: usize = 4;

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer")
            .field("backend", &self.backend())
            .field("generation", &self.generation.get())
            .finish_non_exhaustive()
    }
}

impl Renderer {
    /// Makes the device and factories.
    ///
    /// `Hardware` uses the adapter that drives the primary monitor and falls back to
    /// Windows' software renderer when no graphics card works; see
    /// [`Renderer::backend`].
    pub fn new(backend: Backend) -> Result<Renderer, WinError> {
        let (factory, dwrite, text_params) = factories()?;
        let (round, flat) = stroke_styles(&factory)?;
        let (dev, used) = DeviceState::create(&factory, backend, false)?;
        Ok(Renderer {
            requested: backend,
            video: false,
            used: Cell::new(used),
            factory,
            text_params,
            round,
            flat,
            shared_formats: Rc::new(RefCell::new(SharedFormats::new(dwrite))),
            dev: RefCell::new(Rc::new(dev)),
            generation: Cell::new(0),
            vignettes: RefCell::new(Vec::new()),
        })
    }

    /// Makes the factories on `device`, made elsewhere with
    /// `D3D11_CREATE_DEVICE_BGRA_SUPPORT` (Direct2D needs it), so what it paints is on that
    /// device: the video helper's, made for Media Foundation too. Its immediate context is
    /// made multithread-protected, as [`Renderer::new`]'s is. After a graphics reset,
    /// [`Renderer::recover_if_lost`] makes a hardware device of its own, as for
    /// [`Renderer::new`] but with video support when the driver gives it: the device's owner
    /// then takes the new [`Renderer::device`].
    pub fn with_device(device: &ID3D11Device) -> Result<Renderer, WinError> {
        let (factory, dwrite, text_params) = factories()?;
        let (round, flat) = stroke_styles(&factory)?;
        protect(device);
        let dev = DeviceState::on(&factory, device.clone())?;
        Ok(Renderer {
            requested: Backend::Hardware,
            video: true,
            used: Cell::new(Backend::Hardware),
            factory,
            text_params,
            round,
            flat,
            shared_formats: Rc::new(RefCell::new(SharedFormats::new(dwrite))),
            dev: RefCell::new(Rc::new(dev)),
            generation: Cell::new(0),
            vignettes: RefCell::new(Vec::new()),
        })
    }

    /// The device now (it changes when [`Renderer::recover_if_lost`] makes a new one).
    pub(crate) fn dev(&self) -> Rc<DeviceState> {
        Rc::clone(&self.dev.borrow())
    }

    /// How many lines `s` wraps onto in `style` at `max_w` pixels wide, at most `max_lines`,
    /// measured directly with DirectWrite without creating an offscreen D2D target.
    pub(crate) fn wrapped_lines(
        &self,
        s: &str,
        style: &crate::painter::TextStyle,
        max_w: f32,
        max_lines: u8,
    ) -> Result<u8, WinError> {
        let lines = max_lines.max(1);
        let line = style.size * 1.5;
        let fit = Some((lines, line.to_bits()));
        let box_size = (max_w, line * f32::from(lines));
        let layout = self
            .shared_formats
            .borrow_mut()
            .layout(s, style, fit, box_size, false)?;
        let mut metrics = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is a live local the call fills in.
        unsafe { layout.GetMetrics(&mut metrics) }.map_err(win("render: wrapped_lines"))?;
        Ok(u8::try_from(metrics.lineCount)
            .unwrap_or(lines)
            .clamp(1, lines))
    }

    /// The width in pixels of `s` on one line in `style`, measured directly with DirectWrite
    /// without creating an offscreen D2D target.
    pub(crate) fn text_width(
        &self,
        s: &str,
        style: &crate::painter::TextStyle,
    ) -> Result<f32, WinError> {
        let (width, _) = self.shared_formats.borrow_mut().text_metrics(
            s,
            style,
            (f32::MAX, f32::MAX),
            false,
            false,
        )?;
        Ok(width)
    }

    /// The summed advance width in pixels of `runs` (`(text, style, tabular)`) on one line of
    /// height `max_h`, measured directly with DirectWrite without creating an offscreen D2D
    /// target. Caching in `passing` with `(f32::MAX, max_h)` lets [`crate::Painter::text_runs`]
    /// reuse the exact same layouts on paint.
    pub(crate) fn text_runs_advance(
        &self,
        runs: &[(&str, crate::painter::TextStyle, bool)],
        max_h: f32,
        passing: bool,
    ) -> Result<f32, WinError> {
        let mut shared = self.shared_formats.borrow_mut();
        let mut total = 0.0f32;
        for &(s, ref style, tabular) in runs {
            if s.is_empty() {
                continue;
            }
            let (_, adv) = shared.text_metrics(s, style, (f32::MAX, max_h), passing, tabular)?;
            total += adv;
        }
        Ok(total)
    }

    #[cfg(test)]
    pub(crate) fn cached_layout_counts(&self) -> (usize, usize) {
        self.shared_formats.borrow().counts()
    }

    #[cfg(test)]
    pub(crate) fn passing_layout_ptrs(
        &self,
    ) -> Vec<windows::Win32::Graphics::DirectWrite::IDWriteTextLayout> {
        self.shared_formats.borrow().passing_layouts()
    }

    /// The backend in use: `Software` after a fallback from `Hardware`.
    pub fn backend(&self) -> Backend {
        // A device supplied by the video helper can also be WARP.
        if self.dev.borrow().software {
            Backend::Software
        } else {
            self.used.get()
        }
    }

    /// The Direct3D 11 device everything is painted with. Capture makes the frozen
    /// screen's textures on it, so they can be drawn with [`Renderer::texture_image`].
    ///
    /// Its immediate context is multithread-protected. It changes after
    /// [`Renderer::recover_if_lost`].
    pub fn device(&self) -> ID3D11Device {
        self.dev().d3d.clone()
    }

    /// Changes each time a new device is made ([`Renderer::recover_if_lost`]): targets
    /// and images made at another generation are on a device that is gone.
    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    /// Lets go of what Direct2D keeps for drawing that has not been used for `unused_ms`
    /// (`ID2D1Device::ClearResources`) and, when `driver`, of the buffers the graphics
    /// driver keeps for the device's next work (`IDXGIDevice3::Trim`, after unbinding the
    /// immediate context's state as it requires). For a renderer with nothing on screen.
    pub fn trim_idle(&self, unused_ms: u32, driver: bool) {
        self.shared_formats.borrow_mut().trim_passing();
        self.vignettes.borrow_mut().clear();
        let dev = self.dev();
        // SAFETY: live devices of this thread; plain calls that only release memory.
        unsafe {
            dev.d2d.ClearResources(unused_ms);
            if !driver {
                return;
            }
            if let Ok(context) = dev.d3d.GetImmediateContext() {
                context.ClearState();
                context.Flush();
            }
            if let Ok(dxgi) = dev.d3d.cast::<IDXGIDevice3>() {
                dxgi.Trim();
            }
        }
    }

    /// How many devices were made on this thread so far (each [`Renderer::new`] and each
    /// recovery), for tests that check none more is made.
    #[cfg(feature = "test-support")]
    pub fn devices_made() -> usize {
        DEVICES_MADE.with(Cell::get)
    }

    /// How many pictures were copied to the graphics card ([`Renderer::image`]) and read
    /// back from it ([`Target::read_back`]) on this device, for tests.
    #[cfg(feature = "test-support")]
    pub fn copies(&self) -> (usize, usize) {
        self.dev().copies.get()
    }

    /// How many read-backs' staging textures ([`Target::start_read_back`]) are alive on
    /// this device, for tests that check none is kept.
    #[cfg(feature = "test-support")]
    pub fn staging_textures(&self) -> usize {
        self.dev().staging.get()
    }

    /// Whether the graphics device was lost (a graphics card reset or removal).
    pub fn device_lost(&self) -> bool {
        self.dev.borrow().is_lost()
    }

    /// Makes a new device after a graphics reset. Targets and images made before stay
    /// unusable and must be made again.
    pub fn recover(&mut self) -> Result<(), WinError> {
        self.renew()
    }

    /// Makes a new device if the one in use was lost, for every holder of this renderer
    /// at once: true when it did (the [`Renderer::generation`] changed). A holder that
    /// comes later finds the new device and makes nothing. Targets and images made before
    /// stay unusable and must be made again.
    pub fn recover_if_lost(&self) -> Result<bool, WinError> {
        if !self.device_lost() {
            return Ok(false);
        }
        self.renew().map(|()| true)
    }

    /// Tries hardware again after the display returns. Keep the working fallback
    /// and all its targets until a complete hardware device is ready. As after
    /// recovery, a true result means all holders must follow the new generation.
    pub fn retry_hardware(&self) -> Result<bool, WinError> {
        self.retry_hardware_with(|| {
            DeviceState::on(&self.factory, hardware_or_test_failure(self.video)?)
        })
    }

    fn retry_hardware_with(
        &self,
        make: impl FnOnce() -> Result<DeviceState, WinError>,
    ) -> Result<bool, WinError> {
        if self.requested != Backend::Hardware || self.backend() != Backend::Software {
            return Ok(false);
        }
        let dev = make()?;
        if dev.software {
            return Ok(false);
        }
        self.dev.borrow().mark_lost();
        self.replace_device(dev, Backend::Hardware);
        Ok(true)
    }

    fn renew(&self) -> Result<(), WinError> {
        let (dev, used) = DeviceState::create(&self.factory, self.requested, self.video)?;
        self.replace_device(dev, used);
        Ok(())
    }

    fn replace_device(&self, dev: DeviceState, used: Backend) {
        *self.dev.borrow_mut() = Rc::new(dev);
        self.used.set(used);
        self.generation.set(self.generation.get() + 1);
    }

    /// The GPU scheduling priority of the device's work, relative to other programs' (-7
    /// to 7, 0 normal), or `None` when it cannot be read.
    pub fn gpu_priority(&self) -> Option<i32> {
        let dxgi: IDXGIDevice = self.dev().d3d.cast().ok()?;
        // SAFETY: a plain query on a live device.
        unsafe { dxgi.GetGPUThreadPriority() }.ok()
    }

    /// Sets the GPU scheduling priority of the device's work (`IDXGIDevice::
    /// SetGPUThreadPriority`, relative mode: -7 to 7, 0 normal). False when Windows refuses
    /// it.
    pub fn set_gpu_priority(&self, priority: i32) -> bool {
        let Ok(dxgi) = self.dev().d3d.cast::<IDXGIDevice>() else {
            return false;
        };
        // SAFETY: a plain value on a live device.
        unsafe { dxgi.SetGPUThreadPriority(priority) }.is_ok()
    }

    /// Makes every hardware device this thread asks for next fail (`true`) as on a PC
    /// without a working graphics card, or work again (`false`), for tests of the
    /// software fallback.
    #[cfg(feature = "test-support")]
    pub fn fail_hardware(fails: bool) {
        HARDWARE_FAILS.with(|f| f.set(fails));
    }

    /// Marks the device as lost, as a graphics card reset would, without touching the
    /// graphics card.
    #[cfg(feature = "test-support")]
    pub fn simulate_device_lost(&self) {
        self.dev().mark_lost();
    }

    /// An off-screen target of `size` (at least 1×1), for picture tests and painting that is
    /// read back. What it holds at first isn't promised: whoever paints only a part of it
    /// clears it first ([`Painter::clear`]). On Windows' software renderer, which tests that
    /// don't clear run on, it is emptied here.
    pub fn offscreen(&self, size: Size) -> Result<Target, WinError> {
        self.dev().check()?;
        let size = at_least_one(size);
        let ctx = self.context()?;
        let bitmap = new_bitmap(
            &ctx,
            size,
            D2D1_BITMAP_OPTIONS_TARGET,
            D2D1_ALPHA_MODE_PREMULTIPLIED,
        )?;
        // SAFETY: `bitmap` was made by `ctx` for drawing into.
        unsafe { ctx.SetTarget(&bitmap) };
        if self.dev().software {
            // Now and then a new bitmap there holds what was in its memory before.
            // SAFETY: a drawing of its own on the context just made.
            let ended = unsafe {
                ctx.BeginDraw();
                ctx.Clear(None);
                ctx.EndDraw(None, None)
            };
            if ended.as_ref().is_err_and(|e| is_loss(e.code().0)) {
                self.dev().mark_lost();
            }
            ended.map_err(win("render: EndDraw"))?;
        }
        self.target(ctx, size, bitmap, None)
    }

    /// A target for the client area of the window `hwnd`, sized to it.
    ///
    /// With `transparent`, the swap chain is a DirectComposition visual with premultiplied
    /// alpha, so transparent pixels show what is behind the window; the window should then
    /// have `WS_EX_NOREDIRECTIONBITMAP`. Otherwise it is an opaque flip-model swap chain.
    /// The swap chain queues at most one frame and tells when the display has taken it:
    /// [`Target::frame_waitable`] signals when the next frame can be painted, once per
    /// display refresh while frames keep coming.
    pub fn for_paced_window(&self, hwnd: isize, transparent: bool) -> Result<Target, WinError> {
        self.window_target(hwnd, transparent)
    }

    /// The layers of the window `hwnd` (its client area), stacked by DirectComposition,
    /// bottom to top ([`Layers`]): `picture`, an opaque (`DXGI_ALPHA_MODE_IGNORE`) target that
    /// is not paced, for what is painted once before the window shows, a DirectComposition
    /// surface (one buffer, shown from the commit after each painting, which [`Target::present`]
    /// makes) — opaque so DWM can occlude a borderless full-screen VRR/MPO game swap chain
    /// underneath (letting a focused overlay run at the display's full refresh rate instead of
    /// the game's VRR cadence; unfocused overlays where the game keeps foreground still see
    /// VRR stretch while idle); the dim, which the compositor draws by
    /// itself (four bands clipping a cached Studio Vignette surface stretched across the
    /// window over the parts [`Layers::set_bands`] gives, with `dim` as the dark-theme
    /// center opacity, 0.0 to 1.0); and `marks`, a paced premultiplied-alpha target, as
    /// [`Renderer::for_paced_window`] makes one: a composition swap chain, so DWM keeps
    /// composing the overlay instead of handing it to independent flip. At first the
    /// picture is opaque black (overwritten before the window is shown), no band shows, and
    /// nothing fades.
    ///
    /// The window should have `WS_EX_NOREDIRECTIONBITMAP`, and no other target.
    pub fn for_layered_window(
        &self,
        hwnd: isize,
        dim: f32,
    ) -> Result<(Target, Target, Layers), WinError> {
        self.dev().check()?;
        let hwnd = HWND(hwnd as *mut c_void);
        let size = client_size(hwnd)?;
        let dev = self.dev();
        let d3d = &dev.d3d;
        let dxgi: IDXGIDevice = d3d.cast().map_err(win("render: IDXGIDevice"))?;
        let paced = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        let marks_swap = composition_swap_chain(d3d, &dxgi, size, paced)?;
        // SAFETY: live devices and swap chains; `hwnd` was checked by GetClientRect.
        let picture = unsafe {
            let device = composition_device(&dxgi)?;
            let target = device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(win("render: CreateTargetForHwnd"))?;
            let visual = || device.CreateVisual().map_err(win("render: CreateVisual"));
            let effect = || {
                device
                    .CreateEffectGroup()
                    .map_err(win("render: CreateEffectGroup"))
            };
            let (root, underlay, dim_group, marks) = (visual()?, visual()?, visual()?, visual()?);
            let underlay_effect = effect()?;
            let (highlight_guard, highlight) = (visual()?, visual()?);
            let highlight_effect = effect()?;
            let highlight_scale = device
                .CreateScaleTransform()
                .map_err(win("render: CreateScaleTransform"))?;
            let anim = || {
                device
                    .CreateAnimation()
                    .map_err(win("render: CreateAnimation"))
            };
            let underlay_opacity_anim = anim()?;
            let (highlight_scale_x_anim, highlight_scale_y_anim, highlight_opacity_anim) =
                (anim()?, anim()?, anim()?);
            let selection = visual()?;
            let selection_effect = effect()?;
            let selection_opacity_anim = anim()?;
            let hint = visual()?;
            let hint_effect = effect()?;
            let hint_opacity_anim = anim()?;
            let band_clips = [visual()?, visual()?, visual()?, visual()?];
            let bands = [visual()?, visual()?, visual()?, visual()?];
            let (dim_effect, marks_effect) = (effect()?, effect()?);
            // The light's cover, made once with its opacity's animation, which each fade
            // refills ([`Layers::show_light_cover`]).
            let (cover_clip, cover, cover_effect) = (visual()?, visual()?, effect()?);
            let cover_animation = anim()?;
            let dim_ctx = self.context()?;
            let dark_bmp = self.vignette(dim, dim_edge(dim));
            let surface_dark =
                bitmap_surface(&dim_ctx, &device, &dark_bmp, "render: dim dark surface")?;
            let light_center = if dim <= 0.0 {
                0.0
            } else {
                (dim + (DIM_LIGHT_CENTER - DIM_DARK_CENTER)).min(0.85)
            };
            let light_bmp = self.vignette(light_center, dim_edge(light_center));
            let surface_light =
                bitmap_surface(&dim_ctx, &device, &light_bmp, "render: dim light surface")?;
            // A surface is painted opaque black at once (always overwritten with the frozen
            // screenshot before the window shows), which allocates its memory now and tells
            // DWM that the overlay's root visual is fully opaque so it occludes any VRR/MPO
            // game swap chain underneath.
            let clear = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            };
            let what = "render: the picture's surface";
            let surface = filled_surface(&dim_ctx, &device, size, clear, true, what)?;
            // Multiply: an opacity is applied to the pixels as they are composed, without
            // the off-screen surface a group's opacity otherwise takes (Windows 8.1 and
            // later; without it the result is the same, at a higher cost). Right for the
            // dim's bands, which never overlap.
            let multiply = [&dim_group, &marks].into_iter().all(|v| {
                v.cast::<IDCompositionVisual2>()
                    .and_then(|v| v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY))
                    .is_ok()
            });
            // The underlay layer ([`UnderlayLayer`]) sits directly above the frozen picture
            // and below `dim_group` and `SelectionLine`, holding Quick markup drawings and
            // Scan text highlights. Its virtual surface is created lazily only when a drawing
            // or Scan text highlight actually shows, so normal opens and drags pay zero cost.
            let _ = underlay
                .cast::<IDCompositionVisual2>()
                .and_then(|v| v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY));
            underlay
                .SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)
                .and_then(|()| underlay.SetClip2(&D2D_RECT_F::default()))
                .map_err(win("render: underlay setup"))?;
            set_opacity(&underlay, &underlay_effect, 0.0).map_err(win("render: underlay setup"))?;
            // Linear filtering stretches the 256x144 inner vignette smoothly across the
            // monitor (a 1-px clamped pad around the surface keeps atlas neighbours out);
            // hard border mode keeps band clip edges pixel-exact with no seam.
            dim_group
                .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)
                .and_then(|()| dim_group.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD))
                .map_err(win("render: dim setup"))?;
            // The highlight's layer, the zone line's ([`ZoneLine`]): hidden (at 0) until
            // shown; scaled about its centre while it closes in, by whole source pixels so its
            // thin line stays crisp (its edges, stretched along, are the same all along); its
            // opacity multiplied in as it is composed where the device can.
            let _ = highlight
                .cast::<IDCompositionVisual2>()
                .and_then(|v| v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY));
            // Its scale is on it only while it closes in ([`Layers::scale_highlight`]), and it
            // lies under a guard whose clip the scale never moves
            // ([`Layers::guard_highlight`]): empty until a line is placed.
            highlight
                .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)
                .and_then(|()| highlight_guard.SetClip2(&D2D_RECT_F::default()))
                .and_then(|()| {
                    highlight_guard.AddVisual(&highlight, false, None::<&IDCompositionVisual>)
                })
                .map_err(win("render: highlight setup"))?;
            set_opacity(&highlight, &highlight_effect, 0.0)
                .map_err(win("render: highlight setup"))?;
            // The selection line layer ([`SelectionLine`]) sits between highlight and marks,
            // hidden at 0 until a rectangle selection shows. Nearest-neighbor + hard border
            // mode keep stretched 1-px template edges and integer clips crisp. Leave default
            // layer opacity mode so overlapping base/dashes/handles fade cleanly together on
            // exit (when opacity == 1.0, `set_opacity` clears the effect at zero cost).
            selection
                .SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR)
                .and_then(|()| selection.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD))
                .map_err(win("render: selection setup"))?;
            set_opacity(&selection, &selection_effect, 0.0)
                .map_err(win("render: selection setup"))?;
            // The hint/breadcrumb layer sits above marks, hidden at 0 until a hint shows,
            // with opacity multiplied in as composed so fades need no off-screen pass.
            let _ = hint
                .cast::<IDCompositionVisual2>()
                .and_then(|v| v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY));
            set_opacity(&hint, &hint_effect, 0.0).map_err(win("render: hint setup"))?;
            // A child goes in front of its parent's content; added with `insertAbove` false
            // and no reference, in front of the siblings added before (`AddVisual`).
            // Each band uses a clip parent (identity transform, monitor-pixel clip) over a
            // content child (vignette scale transform) so the transform never scales the
            // clip rectangle.
            for (clip, band) in band_clips.iter().zip(&bands) {
                set_vignette_transform(band, size).map_err(win("render: dim transform"))?;
                clip.AddVisual(band, false, None::<&IDCompositionVisual>)
                    .and_then(|()| dim_group.AddVisual(clip, false, None::<&IDCompositionVisual>))
                    .map_err(win("render: AddVisual"))?;
            }
            // The cover lies in the bands' hole, so it overlaps none of them either; its own
            // opacity is multiplied in as it is composed where the device can. It keeps the
            // dim's picture and stretch, hidden by an empty clip (and at 0) until a fade
            // shows it, so showing and hiding it set its clip alone.
            let _ = cover
                .cast::<IDCompositionVisual2>()
                .and_then(|v| v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY));
            set_vignette_transform(&cover, size)
                .and_then(|()| cover.SetContent(&surface_dark))
                .and_then(|()| cover_clip.SetClip2(&D2D_RECT_F::default()))
                .and_then(|()| set_opacity(&cover, &cover_effect, 0.0))
                .map_err(win("render: light cover setup"))?;
            cover_clip
                .AddVisual(&cover, false, None::<&IDCompositionVisual>)
                .and_then(|()| {
                    dim_group.AddVisual(&cover_clip, false, None::<&IDCompositionVisual>)
                })
                .map_err(win("render: AddVisual"))?;
            let picture_content: windows::core::IUnknown = surface
                .cast()
                .map_err(win("render: the picture's content"))?;
            root.SetContent(&picture_content)
                .and_then(|()| marks.SetContent(&marks_swap))
                .and_then(|()| root.AddVisual(&underlay, false, None::<&IDCompositionVisual>))
                .and_then(|()| root.AddVisual(&dim_group, false, None::<&IDCompositionVisual>))
                .and_then(|()| {
                    root.AddVisual(&highlight_guard, false, None::<&IDCompositionVisual>)
                })
                .and_then(|()| root.AddVisual(&selection, false, None::<&IDCompositionVisual>))
                .and_then(|()| root.AddVisual(&marks, false, None::<&IDCompositionVisual>))
                .and_then(|()| root.AddVisual(&hint, false, None::<&IDCompositionVisual>))
                .and_then(|()| target.SetRoot(&root))
                .and_then(|()| device.Commit())
                .map_err(win("render: DirectComposition setup"))?;
            #[cfg(any(test, feature = "test-support"))]
            let commit_tracker = Rc::new(CommitTracker::new());
            let layers = Layers {
                device,
                _root: root,
                underlay,
                underlay_effect,
                underlay_opacity_anim,
                underlay_set: Cell::new(MarksSet::Held(0.0)),
                underlay_clip: Cell::new(None),
                dim: dim_group,
                band_clips,
                bands,
                shown: Cell::new([None; 4]),
                cover_clip,
                cover,
                cover_effect,
                cover_animation,
                cover_shown: Cell::new(None),
                monitor_size: Cell::new(size),
                dark: Cell::new(true),
                marks_set: Cell::new(MarksSet::Held(1.0)),
                marks,
                surface_dark,
                surface_light,
                dim_effect,
                marks_effect,
                multiply,
                highlight_guard,
                highlight_guarded: Cell::new(Some(Rect::default())),
                highlight,
                highlight_effect,
                highlight_scale,
                highlight_closing: Cell::new(false),
                highlight_scale_x_anim,
                highlight_scale_y_anim,
                highlight_opacity_anim,
                highlight_set: Cell::new(MarksSet::Held(0.0)),
                selection,
                selection_effect,
                selection_opacity_anim,
                selection_set: Cell::new(MarksSet::Held(0.0)),
                #[cfg(any(test, feature = "test-support"))]
                commit_tracker,
                hint,
                hint_effect,
                hint_opacity_anim,
                hint_set: Cell::new(MarksSet::Held(0.0)),
                window_size: size,
                picture_content,
                dim_set: RefCell::new(DimSet::Held(1.0)),
                strip: RefCell::new(None),
                targets: Targets::new(target),
            };
            (layers, surface, dim_ctx)
        };
        let (layers, surface, ctx) = picture;
        // The context paints into the surface only between a painting's begin and end: the
        // target's own bitmap is a stand-in, never shown.
        let stand_in = new_bitmap(
            &ctx,
            Size { w: 1, h: 1 },
            D2D1_BITMAP_OPTIONS_TARGET,
            D2D1_ALPHA_MODE_PREMULTIPLIED,
        )?;
        let mut picture = self.target(ctx, size, stand_in, None)?;
        picture.surface = Some(SurfaceLayer {
            device: layers.device.clone(),
            visual: layers._root.clone(),
            surface,
            opaque: true,
            drawing: None,
            area: None,
            origin: None,
            trim: None,
            #[cfg(any(test, feature = "test-support"))]
            commit_tracker: Some(layers.commit_tracker()),
            _targets: layers.targets.clone(),
        });
        let marks = self.swap_chain_target(marks_swap, size, true, paced, true, None)?;
        Ok((picture, marks, layers))
    }

    /// The dim's Studio Vignette picture of `center` and `edge` opacity, 1-pixel padded, as
    /// [`vignette_bitmap`] makes it: made the first time, then kept for the next window.
    fn vignette(&self, center: f32, edge: f32) -> Rc<Bitmap> {
        let key = [center.to_bits(), edge.to_bits()];
        let mut kept = self.vignettes.borrow_mut();
        if let Some((_, b)) = kept.iter().find(|(k, _)| *k == key) {
            return Rc::clone(b);
        }
        let made = Rc::new(vignette_bitmap(VIGNETTE_SIZE, center, edge, 1));
        if kept.len() >= VIGNETTES_KEPT {
            kept.remove(0);
        }
        kept.push((key, Rc::clone(&made)));
        made
    }

    /// [`Renderer::for_paced_window`]'s target.
    fn window_target(&self, hwnd: isize, transparent: bool) -> Result<Target, WinError> {
        self.dev().check()?;
        let hwnd = HWND(hwnd as *mut c_void);
        let size = client_size(hwnd)?;
        let dev = self.dev();
        let d3d = &dev.d3d;
        let dxgi: IDXGIDevice = d3d.cast().map_err(win("render: IDXGIDevice"))?;
        let flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        if transparent {
            let swap = composition_swap_chain(d3d, &dxgi, size, flags)?;
            // SAFETY: live devices and swap chain; `hwnd` was checked by GetClientRect.
            let composition = unsafe {
                let comp = composition_device(&dxgi)?;
                let target = comp
                    .CreateTargetForHwnd(hwnd, true)
                    .map_err(win("render: CreateTargetForHwnd"))?;
                let visual = comp.CreateVisual().map_err(win("render: CreateVisual"))?;
                visual
                    .SetContent(&swap)
                    .and_then(|()| target.SetRoot(&visual))
                    .and_then(|()| comp.Commit())
                    .map_err(win("render: DirectComposition setup"))?;
                Composition {
                    device: comp,
                    visual,
                    dot: None,
                    fade: None,
                    _targets: Targets::new(target),
                }
            };
            return self.swap_chain_target(swap, size, true, flags, true, Some(composition));
        }
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.w,
            Height: size.h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags.0 as u32,
            ..Default::default()
        };
        // SAFETY: `desc` and the devices are live; `hwnd` was checked by GetClientRect.
        let swap = unsafe {
            let factory: IDXGIFactory2 = dxgi
                .GetAdapter()
                .and_then(|a| a.GetParent())
                .map_err(win("render: IDXGIFactory2"))?;
            factory
                .CreateSwapChainForHwnd(d3d, hwnd, &desc, None, None)
                .map_err(win("render: CreateSwapChainForHwnd"))?
        };
        self.swap_chain_target(swap, size, false, flags, true, None)
    }

    /// A target painting into `swap`, made with `flags`: transparent (premultiplied,
    /// flip-sequential) or opaque, paced (with a frame latency waitable object) or not.
    fn swap_chain_target(
        &self,
        swap: IDXGISwapChain1,
        size: Size,
        transparent: bool,
        flags: DXGI_SWAP_CHAIN_FLAG,
        paced: bool,
        composition: Option<Composition>,
    ) -> Result<Target, WinError> {
        let waitable = if paced {
            // SAFETY: a live swap chain made with the waitable flag. The handle is closed
            // when the target is dropped.
            unsafe {
                let swap2: IDXGISwapChain2 = swap.cast().map_err(win("render: IDXGISwapChain2"))?;
                swap2
                    .SetMaximumFrameLatency(1)
                    .map_err(win("render: SetMaximumFrameLatency"))?;
                Some(swap2.GetFrameLatencyWaitableObject()).filter(|h| !h.is_invalid())
            }
        } else {
            None
        };
        let alpha = if transparent {
            D2D1_ALPHA_MODE_PREMULTIPLIED
        } else {
            D2D1_ALPHA_MODE_IGNORE
        };
        let ctx = self.context()?;
        let bitmap = bind_swap_chain(&ctx, &swap, alpha)?;
        self.target(
            ctx,
            size,
            bitmap,
            Some(Window {
                media: swap.cast::<IDXGISwapChainMedia>().ok(),
                swap,
                alpha,
                flags,
                waitable,
                sequential: transparent,
                composition,
            }),
        )
    }

    /// An image of a CPU bitmap, kept on the device.
    ///
    /// A picture longer than [`tiles::MAX_SIDE`] either way, which one bitmap of the
    /// graphics card cannot hold, is held in tiles, all made now; it is drawn as any other.
    pub fn image(&self, b: &Bitmap) -> Result<Image, WinError> {
        let dev = self.dev();
        dev.check()?;
        check_bitmap(b)?;
        if tiles::needs_tiles(b.size) {
            let tiles = tiles::Tiles::new(b.size, None);
            tiles.make_all(&dev, b)?;
            return self.tiled(b.size, tiles);
        }
        let props = props(D2D1_BITMAP_OPTIONS_NONE, D2D1_ALPHA_MODE_PREMULTIPLIED);
        // SAFETY: `b.bgra` holds `h` rows of `w * 4` bytes, checked above; it is copied.
        let bitmap = unsafe {
            dev.resources.CreateBitmap(
                D2D_SIZE_U {
                    width: b.size.w,
                    height: b.size.h,
                },
                Some(b.bgra.as_ptr().cast()),
                b.size.w * 4,
                &props,
            )
        }
        .map_err(win("render: CreateBitmap"))?;
        dev.count(true);
        Ok(Image {
            bitmap,
            size: b.size,
            dev,
            tiles: None,
        })
    }

    /// [`Renderer::image`] of a picture shared with its owner: a picture held in tiles
    /// keeps `picture` (not a copy of it) and makes each tile the first time a painting
    /// draws it, so a tall picture's first frame waits only for the tiles it shows. A
    /// tile that cannot be made then fails that painting ([`Painter::finish`]).
    pub fn image_of(&self, picture: &Arc<Bitmap>) -> Result<Image, WinError> {
        if !tiles::needs_tiles(picture.size) {
            return self.image(picture);
        }
        self.dev().check()?;
        check_bitmap(picture)?;
        let tiles = tiles::Tiles::new(picture.size, Some(Arc::clone(picture)));
        self.tiled(picture.size, tiles)
    }

    /// An image held in `tiles`; its own bitmap is a 1 x 1 stand-in, never drawn, that
    /// names the picture (a blur's kept result is checked against it).
    fn tiled(&self, size: Size, tiles: tiles::Tiles) -> Result<Image, WinError> {
        let dev = self.dev();
        let bitmap = new_bitmap(
            &dev.resources,
            Size { w: 1, h: 1 },
            D2D1_BITMAP_OPTIONS_NONE,
            D2D1_ALPHA_MODE_PREMULTIPLIED,
        )?;
        Ok(Image {
            bitmap,
            size,
            dev,
            tiles: Some(Rc::new(tiles)),
        })
    }

    /// An image that shows `texture` without copying it: for the frozen screen.
    ///
    /// The texture must be on [`Renderer::device`], `DXGI_FORMAT_B8G8R8A8_UNORM`, one mip
    /// level, with `D3D11_BIND_SHADER_RESOURCE`. Its alpha is ignored: it is drawn opaque.
    pub fn texture_image(&self, texture: &ID3D11Texture2D) -> Result<Image, WinError> {
        self.dev().check()?;
        let surface: IDXGISurface = texture.cast().map_err(win("render: IDXGISurface"))?;
        let props = props(D2D1_BITMAP_OPTIONS_NONE, D2D1_ALPHA_MODE_IGNORE);
        // SAFETY: `surface` and `props` are live; Direct2D checks the surface's device.
        let (bitmap, size) = unsafe {
            let bitmap = self
                .dev()
                .resources
                .CreateBitmapFromDxgiSurface(&surface, Some(&props))
                .map_err(win("render: CreateBitmapFromDxgiSurface"))?;
            let px = bitmap.GetPixelSize();
            (
                bitmap,
                Size {
                    w: px.width,
                    h: px.height,
                },
            )
        };
        Ok(Image {
            bitmap,
            size,
            dev: self.dev(),
            tiles: None,
        })
    }

    /// A new device context set up for painting in physical pixels.
    pub(crate) fn context(&self) -> Result<ID2D1DeviceContext, WinError> {
        // SAFETY: plain calls on live objects.
        unsafe {
            let ctx = self
                .dev()
                .d2d
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(win("render: CreateDeviceContext"))?;
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            ctx.SetTextRenderingParams(&self.text_params);
            Ok(ctx)
        }
    }

    /// A target that paints into `surface` with `ctx`, `size` pixels: its own bitmap is a
    /// stand-in, never shown, as the context paints into the surface only between a
    /// painting's begin and end.
    pub(crate) fn surface_target(
        &self,
        ctx: ID2D1DeviceContext,
        size: Size,
        surface: SurfaceLayer,
    ) -> Result<Target, WinError> {
        let stand_in = new_bitmap(
            &ctx,
            Size { w: 1, h: 1 },
            D2D1_BITMAP_OPTIONS_TARGET,
            D2D1_ALPHA_MODE_PREMULTIPLIED,
        )?;
        let mut t = self.target(ctx, size, stand_in, None)?;
        t.surface = Some(surface);
        Ok(t)
    }

    /// Creates a premultiplied BGRA DirectComposition virtual surface of `size` (clamped to
    /// at least 1x1), binds it as the content of every visual in `visuals`, and wraps it in
    /// a [`Target`].
    pub(super) fn virtual_surface_target(
        &self,
        layers: &Layers,
        size: Size,
        visuals: &[IDCompositionVisual],
    ) -> Result<(Target, IDCompositionSurface), WinError> {
        let size = Size {
            w: size.w.max(1),
            h: size.h.max(1),
        };
        // SAFETY: plain calls on live objects of one device.
        let (virtual_surface, surface): (IDCompositionVirtualSurface, IDCompositionSurface) = unsafe {
            let v = layers
                .device
                .CreateVirtualSurface(
                    size.w,
                    size.h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )
                .map_err(win("render: CreateVirtualSurface"))?;
            let s: IDCompositionSurface = v.cast().map_err(win("render: IDCompositionSurface"))?;
            for vis in visuals {
                vis.SetContent(&s)
                    .map_err(win("render: IDCompositionVisual::SetContent"))?;
            }
            (v, s)
        };
        let ctx = self.context()?;
        let target = self.surface_target(
            ctx,
            size,
            SurfaceLayer {
                device: layers.device.clone(),
                visual: visuals[0].clone(),
                surface: surface.clone(),
                opaque: false,
                drawing: None,
                area: None,
                origin: None,
                trim: Some(virtual_surface),
                #[cfg(any(test, feature = "test-support"))]
                commit_tracker: Some(layers.commit_tracker()),
                _targets: layers.targets.clone(),
            },
        )?;
        Ok((target, surface))
    }

    fn target(
        &self,
        ctx: ID2D1DeviceContext,
        size: Size,
        bitmap: ID2D1Bitmap1,
        window: Option<Window>,
    ) -> Result<Target, WinError> {
        // SAFETY: plain values into a live context.
        let brush = unsafe {
            ctx.CreateSolidColorBrush(&Default::default(), None)
                .map_err(win("render: CreateSolidColorBrush"))?
        };
        let dev = self.dev();
        // A window's target marks and waits for its frames' drawing on the card: its event
        // query is made now, off any frame's way (the device's first costs ~0.6 ms).
        let fence = window.as_ref().and_then(|_| event_query(&dev.d3d));
        Ok(Target {
            dev,
            res: TargetResources {
                factory: self.factory.clone(),
                brush,
                last_color: None,
                round: self.round.clone(),
                flat: self.flat.clone(),
                ctx1: ctx.cast().ok(),
                ctx,
                formats: FormatCache::new(Rc::clone(&self.shared_formats)),
                ink: InkCache::default(),
                scratch: Scratch::default(),
                preview: PreviewLayers::default(),
            },
            bitmap,
            window,
            surface: None,
            signals_taken: 0,
            #[cfg(any(test, feature = "test-support"))]
            signals_held_back: false,
            #[cfg(any(test, feature = "test-support"))]
            signal_waited_for: false,
            #[cfg(any(test, feature = "test-support"))]
            immediate_presents: 0,
            #[cfg(any(test, feature = "test-support"))]
            synced_presents: 0,
            fence,
            drawn: None,
            size,
            pending: None,
        })
    }
}

/// A new event query on `device` (`D3D11_QUERY_EVENT`), not yet ended; `None` when it
/// could not be made.
fn event_query(device: &ID3D11Device) -> Option<ID3D11Query> {
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    // SAFETY: a plain call on a live device; `query` receives the new query.
    unsafe { device.CreateQuery(&desc, Some(&mut query)) }.ok()?;
    query
}

/// Device-independent round-cap and flat-cap stroke styles shared by all targets on a
/// [`Renderer`].
fn stroke_styles(
    factory: &ID2D1Factory1,
) -> Result<(ID2D1StrokeStyle, ID2D1StrokeStyle), WinError> {
    let round = D2D1_STROKE_STYLE_PROPERTIES1 {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_FLAT,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
        transformType: D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
    };
    let flat = D2D1_STROKE_STYLE_PROPERTIES1 {
        startCap: D2D1_CAP_STYLE_FLAT,
        endCap: D2D1_CAP_STYLE_FLAT,
        ..round
    };
    // SAFETY: plain values into a live factory.
    unsafe {
        let round_style = factory
            .CreateStrokeStyle(&round, None)
            .map_err(win("render: CreateStrokeStyle"))?;
        let flat_style = factory
            .CreateStrokeStyle(&flat, None)
            .map_err(win("render: CreateStrokeStyle (flat)"))?;
        Ok((round_style.into(), flat_style.into()))
    }
}

const E_INVALIDARG: i32 = windows::Win32::Foundation::E_INVALIDARG.0;
const E_FAIL: i32 = windows::Win32::Foundation::E_FAIL.0;
/// A DirectComposition surface of `size` (premultiplied BGRA) made on `device`, every pixel
/// `colour` (straight alpha, premultiplied as it is written), drawn with `ctx`. `what`
/// names a failure of the drawing.
fn filled_surface(
    ctx: &ID2D1DeviceContext,
    device: &IDCompositionDevice,
    size: Size,
    colour: D2D1_COLOR_F,
    opaque: bool,
    what: &'static str,
) -> Result<IDCompositionSurface, WinError> {
    let dxgi_alpha = if opaque {
        DXGI_ALPHA_MODE_IGNORE
    } else {
        DXGI_ALPHA_MODE_PREMULTIPLIED
    };
    let d2d_alpha = if opaque {
        D2D1_ALPHA_MODE_IGNORE
    } else {
        D2D1_ALPHA_MODE_PREMULTIPLIED
    };
    // SAFETY: plain calls on live objects; the surface is drawn between its BeginDraw
    // and EndDraw, the device context between its own, and let go of before EndDraw.
    unsafe {
        let surface = device
            .CreateSurface(size.w, size.h, DXGI_FORMAT_B8G8R8A8_UNORM, dxgi_alpha)
            .map_err(win("render: CreateSurface"))?;
        let mut at = POINT::default();
        let dxgi: IDXGISurface = surface
            .BeginDraw(None, &mut at)
            .map_err(win("render: IDCompositionSurface::BeginDraw"))?;
        let drawn = (|| {
            let props = props(
                D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                d2d_alpha,
            );
            let bitmap = ctx.CreateBitmapFromDxgiSurface(&dxgi, Some(&props))?;
            ctx.SetTarget(&bitmap);
            ctx.BeginDraw();
            // The surface may be a part of a larger one: only its pixels, from `at`.
            let area = surface_area(at, size);
            ctx.PushAxisAlignedClip(&d2d_rect(area), D2D1_ANTIALIAS_MODE_ALIASED);
            ctx.Clear(Some(&colour));
            ctx.PopAxisAlignedClip();
            let ended = ctx.EndDraw(None, None);
            ctx.SetTarget(None);
            ended
        })();
        let ended = surface.EndDraw();
        drawn.and(ended).map_err(win(what))?;
        Ok(surface)
    }
}

/// A DirectComposition surface of `src.size` (premultiplied BGRA) made on `device`,
/// uploaded 1:1 from the CPU bitmap `src` using `ctx`. `what` names a failure.
fn bitmap_surface(
    ctx: &ID2D1DeviceContext,
    device: &IDCompositionDevice,
    src: &Bitmap,
    what: &'static str,
) -> Result<IDCompositionSurface, WinError> {
    let expected = (src.size.w as usize)
        .saturating_mul(src.size.h as usize)
        .saturating_mul(4);
    if src.size.w == 0 || src.size.h == 0 || src.bgra.len() != expected {
        return Err(WinError::new(what, E_INVALIDARG));
    }
    let src_props = props(D2D1_BITMAP_OPTIONS_NONE, D2D1_ALPHA_MODE_PREMULTIPLIED);
    // SAFETY: `src.bgra` holds `h` rows of `w * 4` bytes (checked above); `ctx` and
    // `device` are live objects on this thread; the D2D context target is released before
    // `IDCompositionSurface::EndDraw`.
    unsafe {
        let src_bitmap = ctx
            .CreateBitmap(
                D2D_SIZE_U {
                    width: src.size.w,
                    height: src.size.h,
                },
                Some(src.bgra.as_ptr().cast()),
                src.size.w * 4,
                &src_props,
            )
            .map_err(win("render: CreateBitmap"))?;
        let surface = device
            .CreateSurface(
                src.size.w,
                src.size.h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )
            .map_err(win("render: CreateSurface"))?;
        let mut at = POINT::default();
        let dxgi: IDXGISurface = surface
            .BeginDraw(None, &mut at)
            .map_err(win("render: IDCompositionSurface::BeginDraw"))?;
        let drawn = (|| {
            let target_props = props(
                D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                D2D1_ALPHA_MODE_PREMULTIPLIED,
            );
            let target = ctx.CreateBitmapFromDxgiSurface(&dxgi, Some(&target_props))?;
            ctx.SetTarget(&target);
            ctx.BeginDraw();
            let area = d2d_rect(surface_area(at, src.size));
            ctx.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
            ctx.Clear(Some(&D2D1_COLOR_F::default()));
            ctx.DrawBitmap(
                &src_bitmap,
                Some(&area),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
                None,
            );
            ctx.PopAxisAlignedClip();
            let ended = ctx.EndDraw(None, None);
            ctx.SetTarget(None);
            ended
        })();
        let ended = surface.EndDraw();
        drawn.and(ended).map_err(win(what))?;
        Ok(surface)
    }
}

/// Sets `band`'s transform so the inner [`VIGNETTE_SIZE`] of the 1-px-padded vignette
/// surface spans `[0..monitor.w, 0..monitor.h]`.
unsafe fn set_vignette_transform(
    band: &IDCompositionVisual,
    monitor: Size,
) -> windows::core::Result<()> {
    let sx = monitor.w as f32 / VIGNETTE_SIZE.w as f32;
    let sy = monitor.h as f32 / VIGNETTE_SIZE.h as f32;
    // The type `windows` takes is reached through a struct that holds one (it does not
    // re-export `windows_numerics`).
    let mut m = D2D1_BRUSH_PROPERTIES::default().transform;
    m.M11 = sx;
    m.M22 = sy;
    m.M31 = -sx;
    m.M32 = -sy;
    // SAFETY: caller ensures `band` is a live visual on this thread.
    unsafe { band.SetTransform2(&m) }
}

/// The pixels of a surface of `size` in the DXGI surface its BeginDraw gave, from `at`.
fn surface_area(at: POINT, size: Size) -> RectF {
    let (x, y) = (at.x as f32, at.y as f32);
    RectF {
        left: x,
        top: y,
        right: x + size.w as f32,
        bottom: y + size.h as f32,
    }
}

fn d2d_rect(r: RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// The DirectComposition targets of a window and of what shows the same surfaces (its edge
/// strip), shared by all that hold a surface or a visual of theirs, each as its **last**
/// field, so the targets go after them, whatever order the holders are dropped in.
///
/// A target released while one of its visuals, or a surface they show, is still held is
/// never given back: DirectComposition keeps the surface's memory and its device for as long
/// as the program runs. Emptying the visuals and committing first does not change that.
#[derive(Clone)]
pub(crate) struct Targets(Rc<RefCell<Vec<IDCompositionTarget>>>);

impl Targets {
    pub(crate) fn new(target: IDCompositionTarget) -> Targets {
        Targets(Rc::new(RefCell::new(vec![target])))
    }

    /// Keeps `target`, whose visuals show surfaces of these, as long as these.
    fn add(&self, target: IDCompositionTarget) {
        self.0.borrow_mut().push(target);
    }
}

/// A target painted into a DirectComposition surface (the picture layer of
/// [`Renderer::for_layered_window`]): one buffer, shown from the commit that follows each
/// painting. A surface has no frame statistics and cannot be read back.
pub(crate) struct SurfaceLayer {
    /// The window's layers' device, whose commit shows the surface.
    pub(crate) device: IDCompositionDevice,
    /// The visual whose content the surface is.
    pub(crate) visual: IDCompositionVisual,
    pub(crate) surface: IDCompositionSurface,
    /// True for an opaque surface (`DXGI_ALPHA_MODE_IGNORE`), false for premultiplied alpha.
    pub(crate) opaque: bool,
    /// While a painting is under way (from [`Target::begin`] to the painter's end), where
    /// the surface's pixels are in the DXGI surface it paints into (DirectComposition may
    /// keep several surfaces in one).
    pub(crate) drawing: Option<RectF>,
    /// The part of the surface the next painting paints ([`Target::begin_area`]); `None`:
    /// all of it.
    pub(crate) area: Option<Rect>,
    /// While a painting of a part is under way, where the surface's (0, 0) is in what the
    /// context paints into.
    pub(crate) origin: Option<(f32, f32)>,
    /// A virtual surface, which keeps memory only for the parts painted, and lets go of the
    /// others ([`Target::trim_surface`]).
    pub(crate) trim: Option<IDCompositionVirtualSurface>,
    /// Shared test-only commit tracker for surfaces attached to a [`Layers`] device so direct
    /// device commits (`Target::present` / `Target::present_immediate`) record snapshots too.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) commit_tracker: Option<Rc<CommitTracker>>,
    /// Its window's targets, last ([`Targets`]).
    pub(crate) _targets: Targets,
}

/// Test-only tracker shared between a [`Layers`] instance and every [`SurfaceLayer`] on its
/// DirectComposition device so every `IDCompositionDevice::Commit()` records a [`CommitSnapshot`].
#[cfg(any(test, feature = "test-support"))]
pub(crate) struct CommitTracker {
    bands: Cell<[Option<Rect>; 4]>,
    selection_placed: Cell<Option<Rect>>,
    selection_set: Cell<MarksSet>,
    highlight_set: Cell<MarksSet>,
    underlay_clip: Cell<Option<Rect>>,
    underlay_set: Cell<MarksSet>,
    commits: RefCell<Vec<CommitSnapshot>>,
}

#[cfg(any(test, feature = "test-support"))]
impl CommitTracker {
    fn new() -> Self {
        Self {
            bands: Cell::new([None; 4]),
            selection_placed: Cell::new(None),
            selection_set: Cell::new(MarksSet::Held(0.0)),
            highlight_set: Cell::new(MarksSet::Held(0.0)),
            underlay_clip: Cell::new(None),
            underlay_set: Cell::new(MarksSet::Held(0.0)),
            commits: RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn record(&self) {
        let selection_set = self.selection_set.get();
        let selection_placed = if selection_set == MarksSet::Held(0.0) {
            None
        } else {
            self.selection_placed.get()
        };
        self.commits.borrow_mut().push(CommitSnapshot {
            bands: self.bands.get(),
            selection_placed,
            selection_set,
            highlight_set: self.highlight_set.get(),
            underlay_clip: self.underlay_clip.get(),
            underlay_set: self.underlay_set.get(),
        });
    }
}

impl SurfaceLayer {
    /// Starts painting the whole surface with `ctx`, whose target it becomes.
    fn begin_draw(
        &mut self,
        ctx: &ID2D1DeviceContext,
        dev: &DeviceState,
        size: Size,
    ) -> Result<(), WinError> {
        let mut at = POINT::default();
        let update = self.area.map(|r| RECT {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        });
        let update_ptr = update.as_ref().map(|r| r as *const RECT);
        // SAFETY: a live surface; no other surface of its device is being drawn (each is
        // drawn only between a target's begin and its painter's end, on this thread). The
        // update rectangle, if any, is a live local.
        let dxgi: IDXGISurface = match unsafe { self.surface.BeginDraw(update_ptr, &mut at) } {
            Ok(s) => s,
            Err(e) => {
                if is_loss(e.code().0) {
                    dev.mark_lost();
                }
                return Err(win("render: IDCompositionSurface::BeginDraw")(e));
            }
        };
        let props = props(
            D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            if self.opaque {
                D2D1_ALPHA_MODE_IGNORE
            } else {
                D2D1_ALPHA_MODE_PREMULTIPLIED
            },
        );
        // SAFETY: `dxgi` is the surface's DXGI surface while it is being drawn; the bitmap
        // made of it is let go before EndDraw ([`SurfaceLayer::end_draw`]), or right here.
        unsafe {
            match ctx.CreateBitmapFromDxgiSurface(&dxgi, Some(&props)) {
                Ok(bitmap) => ctx.SetTarget(&bitmap),
                Err(e) => {
                    let _ = self.surface.EndDraw();
                    return Err(win("render: CreateBitmapFromDxgiSurface")(e));
                }
            }
        }
        match self.area {
            Some(r) => {
                let part = Size {
                    w: r.width(),
                    h: r.height(),
                };
                self.drawing = Some(surface_area(at, part));
                self.origin = Some(((at.x - r.left) as f32, (at.y - r.top) as f32));
            }
            None => {
                self.drawing = Some(surface_area(at, size));
                self.origin = None;
            }
        }
        Ok(())
    }

    /// Ends the painting [`SurfaceLayer::begin_draw`] started, once `ctx`'s drawing has
    /// ended. Nothing to do when none is under way.
    fn end_draw(&mut self, ctx: &ID2D1DeviceContext, dev: &DeviceState) -> Result<(), WinError> {
        if self.drawing.take().is_none() {
            return Ok(());
        }
        self.origin = None;
        // SAFETY: the context's drawing has ended; its target, the bitmap of the surface's
        // DXGI surface, is let go before the EndDraw that matches `begin_draw`'s BeginDraw.
        let ended = unsafe {
            ctx.SetTarget(None);
            self.surface.EndDraw()
        };
        if let Err(e) = &ended
            && is_loss(e.code().0)
        {
            dev.mark_lost();
        }
        ended.map_err(win("render: IDCompositionSurface::EndDraw"))
    }
}

/// The size of `hwnd`'s client area, at least 1×1.
fn client_size(hwnd: HWND) -> Result<Size, WinError> {
    let mut rc = RECT::default();
    // SAFETY: `rc` is a live local; a bad handle makes the call fail, not misbehave.
    unsafe { GetClientRect(hwnd, &mut rc) }.map_err(win("render: GetClientRect"))?;
    Ok(at_least_one(Size {
        w: u32::try_from(rc.right - rc.left).unwrap_or(0),
        h: u32::try_from(rc.bottom - rc.top).unwrap_or(0),
    }))
}

/// A DirectComposition device drawing its surfaces with `dxgi`, asked for as a version 1
/// device but made by `DCompositionCreateDevice2`: its objects are version 2 ones underneath,
/// so a visual casts to `IDCompositionVisual2` and takes the multiply opacity mode (a device
/// from `DCompositionCreateDevice` refuses the cast). Nothing else changes.
pub(crate) fn composition_device(dxgi: &IDXGIDevice) -> Result<IDCompositionDevice, WinError> {
    // SAFETY: a live DXGI device; the call only makes the composition device.
    unsafe { DCompositionCreateDevice2(dxgi) }.map_err(win("render: DCompositionCreateDevice2"))
}

/// A swap chain for a DirectComposition visual: premultiplied alpha, flip-sequential (the
/// back buffer keeps its pixels between frames, which presenting only a part,
/// [`Target::present_parts`], needs), made with `flags`.
fn composition_swap_chain(
    d3d: &ID3D11Device,
    dxgi: &IDXGIDevice,
    size: Size,
    flags: DXGI_SWAP_CHAIN_FLAG,
) -> Result<IDXGISwapChain1, WinError> {
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: size.w,
        Height: size.h,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        Scaling: DXGI_SCALING_STRETCH,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: flags.0 as u32,
        ..Default::default()
    };
    // SAFETY: `desc` and the devices are live.
    unsafe {
        let factory: IDXGIFactory2 = dxgi
            .GetAdapter()
            .and_then(|a| a.GetParent())
            .map_err(win("render: IDXGIFactory2"))?;
        factory
            .CreateSwapChainForComposition(d3d, &desc, None)
            .map_err(win("render: CreateSwapChainForComposition"))
    }
}

/// How a window made by [`Renderer::for_layered_window`] is composed, bottom to top: its
/// `picture` target; the dim, drawn by the desktop compositor over the bands
/// [`Layers::set_bands`] gives, at an opacity it sets or animates by itself; its `marks`
/// target, whose opacity can fade too. A band, an opacity or a fade costs no painting.
///
/// Changes take effect together at [`Layers::commit`]: all of one commit show in the same
/// compositor frame. A swap chain's frames are not part of that: present a frame before the
/// commit of the bands that go with it, at once, on the same thread, so both normally make
/// the same compositor frame; DirectComposition does not promise it. A picture painted into
/// its surface is part of it: its [`Target::present`] is a commit.
pub struct Layers {
    device: IDCompositionDevice,
    /// The root: its content is the picture (a surface), its children the
    /// underlay, dim, highlight, selection, marks, and hint above it.
    _root: IDCompositionVisual,
    /// Directly above the picture and below `dim` and `selection`: Quick markup drawings and
    /// Scan text highlights ([`Renderer::underlay_layer`]), clipped atomically in hardware.
    pub(crate) underlay: IDCompositionVisual,
    underlay_effect: IDCompositionEffectGroup,
    underlay_opacity_anim: IDCompositionAnimation,
    /// How the underlay layer's opacity was last set ([`Layers::underlay_set`]).
    underlay_set: Cell<MarksSet>,
    /// Hardware clip rect currently set on `underlay` (window pixels); `None`: empty clip.
    underlay_clip: Cell<Option<Rect>>,
    /// The dim's bands, under one visual whose opacity is the dim's.
    dim: IDCompositionVisual,
    /// Per-band clip visuals (identity transform, monitor-pixel clip rects) so the
    /// content visual's vignette scale transform does not distort the clip.
    band_clips: [IDCompositionVisual; 4],
    /// Per-band content visuals (vignette surface stretched across the full monitor).
    bands: [IDCompositionVisual; 4],
    /// What each band shows now (window pixels); `None` when it shows nothing.
    shown: Cell<[Option<Rect>; 4]>,
    /// The light's cover ([`Layers::show_light_cover`]): a clip visual over a content visual,
    /// as a band, in the dim's group, its content always the dim's (an empty clip hides it);
    /// its opacity, and the animation each fade refills.
    cover_clip: IDCompositionVisual,
    cover: IDCompositionVisual,
    cover_effect: IDCompositionEffectGroup,
    cover_animation: IDCompositionAnimation,
    /// Where the cover lies now (window pixels) and when its fade began; `None`: hidden.
    cover_shown: Cell<Option<(Rect, Instant)>>,
    /// Client size used to scale the vignette surface across the window.
    monitor_size: Cell<Size>,
    /// Whether the dark (`true`) or light (`false`) vignette surface is active.
    dark: Cell<bool>,
    marks: IDCompositionVisual,
    /// Cached 258×146 padded Studio Vignette surfaces for dark and light themes.
    surface_dark: IDCompositionSurface,
    surface_light: IDCompositionSurface,
    /// The opacity of `dim`, and of `marks`, while they are not fully opaque.
    dim_effect: IDCompositionEffectGroup,
    marks_effect: IDCompositionEffectGroup,
    multiply: bool,
    /// How the marks were last set ([`Layers::marks_set`]).
    marks_set: Cell<MarksSet>,
    /// Between the dim and the marks: the zone line's pieces ([`Renderer::zone_line`]), its
    /// opacity and its scale about a centre, which the compositor can animate by itself
    /// ([`Layers::scale_highlight`], [`Layers::fade_highlight`]). The animations are made once
    /// and refilled via `Reset()` so zone appearances allocate no COM objects.
    highlight: IDCompositionVisual,
    /// The highlight's parent: its clip bounds what the highlight's layer can show, whatever
    /// that layer's scale is ([`Layers::guard_highlight`]).
    highlight_guard: IDCompositionVisual,
    /// The guard's clip as last set (window pixels); `None`: no clip.
    highlight_guarded: Cell<Option<Rect>>,
    highlight_effect: IDCompositionEffectGroup,
    /// The scale the highlight's layer closes in with: the layer's transform only while it
    /// does (`highlight_closing`), so a line that flies or rests cannot be scaled by it.
    highlight_scale: IDCompositionScaleTransform,
    highlight_closing: Cell<bool>,
    highlight_scale_x_anim: IDCompositionAnimation,
    highlight_scale_y_anim: IDCompositionAnimation,
    highlight_opacity_anim: IDCompositionAnimation,
    /// How the highlight's opacity was last set ([`Layers::highlight_set`]).
    highlight_set: Cell<MarksSet>,
    /// Between `highlight` and `marks`: the rectangle selection line ([`Renderer::selection_line`]),
    /// updated in the same commit as the dim bands so outline and dim never split by a frame.
    pub(crate) selection: IDCompositionVisual,
    selection_effect: IDCompositionEffectGroup,
    selection_opacity_anim: IDCompositionAnimation,
    /// How the selection line's opacity was last set ([`Layers::selection_set`]).
    selection_set: Cell<MarksSet>,
    /// Shared test-only tracker recording every commit on `self.device` (including direct
    /// surface commits via `Target::present`, `make_strip`, and `mirror_strip`).
    #[cfg(any(test, feature = "test-support"))]
    commit_tracker: Rc<CommitTracker>,
    /// Above `marks`: the overlay's hint / zones breadcrumb ([`Renderer::hint_layer`]),
    /// animated in and out natively by DirectComposition without repaints.
    hint: IDCompositionVisual,
    hint_effect: IDCompositionEffectGroup,
    hint_opacity_anim: IDCompositionAnimation,
    /// How the hint's opacity was last set ([`Layers::hint_set`]).
    hint_set: Cell<MarksSet>,
    /// The window's client size when the layers were made.
    window_size: Size,
    /// The root's content: the picture's surface or swap chain, which the edge strip
    /// shows too.
    picture_content: windows::core::IUnknown,
    /// How the dim's opacity was last set, for the edge strip to follow.
    dim_set: RefCell<DimSet>,
    /// The edge strip, once made ([`Layers::make_strip`]).
    strip: RefCell<Option<Strip>>,
    /// The window's target, and the strip's: last ([`Targets`]).
    pub(crate) targets: Targets,
}

/// How the dim's opacity was last set ([`Layers::dim_set`]).
#[derive(Debug, Clone, PartialEq)]
pub enum DimSet {
    /// Held at this opacity.
    Held(f32),
    /// Following `curve` from `begin` (the compositor's clock; `None`: from the first frame
    /// that took the commit).
    Fading {
        /// The curve.
        curve: CubicCurve,
        /// When it began.
        begin: Option<i64>,
    },
}

/// A second window's view of the bottom row of a [`Layers`] window: the picture and the
/// dim as they are there, for a window one row tall over that row ([`Layers::make_strip`]).
struct Strip {
    _root: IDCompositionVisual,
    dim: IDCompositionVisual,
    dim_effect: IDCompositionEffectGroup,
    band_clips: [IDCompositionVisual; 4],
    bands: [IDCompositionVisual; 4],
    /// What its dim was last set to ([`Layers::mirror_strip`]).
    mirrored: Option<DimSet>,
}

/// How the highlight's layer closes in ([`Layers::scale_highlight`]): its scale about
/// `centre` (window pixels) follows the curves, `elapsed` into them already.
#[derive(Debug, Clone)]
pub struct HighlightEntrance {
    /// The centre the layer is scaled about, in window pixels.
    pub centre: (f32, f32),
    /// Its scale across over time.
    pub scale_x: CubicCurve,
    /// Its scale down over time.
    pub scale_y: CubicCurve,
    /// How far into the curves the compositor's current frame is.
    pub elapsed: Duration,
}

/// Snapshot of compositor visual state recorded at each [`Layers::commit`] call in test
/// builds, used to prove that dim bands, `SelectionLine`, and `UnderlayLayer` never split
/// across separate commits.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CommitSnapshot {
    /// Dim bands active at this commit (window pixels).
    pub bands: [Option<Rect>; 4],
    /// Where `SelectionLine` was placed at this commit (window pixels), `None` when hidden.
    pub selection_placed: Option<Rect>,
    /// Opacity state of `Layers::selection` at this commit.
    pub selection_set: MarksSet,
    /// Opacity state of `Layers::highlight` (`ZoneLine`) at this commit.
    pub highlight_set: MarksSet,
    /// Hardware clip active on `Layers::underlay` at this commit (window pixels).
    pub underlay_clip: Option<Rect>,
    /// Opacity state of `Layers::underlay` at this commit.
    pub underlay_set: MarksSet,
}

/// How [`Layers`] last set the opacity of the marks (or of the highlight's layer, which
/// stands in for their line): held at a value, or following a curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MarksSet {
    /// Held at this opacity ([`Layers::set_marks`]).
    Held(f32),
    /// Following a curve ([`Layers::fade_marks`]) that ends at `to` after `seconds`.
    Fading {
        /// Where it ends.
        to: f32,
        /// How long it takes.
        seconds: f64,
    },
}

impl MarksSet {
    fn of(curve: &CubicCurve) -> MarksSet {
        MarksSet::Fading {
            to: curve.end,
            seconds: curve.duration,
        }
    }
}

impl Layers {
    fn active_surface(&self) -> &IDCompositionSurface {
        if self.dark.get() {
            &self.surface_dark
        } else {
            &self.surface_light
        }
    }

    /// The dim covers `bands` (window pixels, at most four, which should not overlap): each
    /// band clips the monitor-wide Studio Vignette surface to whole-pixel edges; an empty
    /// band shows nothing. `None`: no band shows, the dim is painted elsewhere. Takes
    /// effect at the next [`Layers::commit`]; bands as they already are cost nothing.
    pub fn set_bands(&self, bands: Option<&[Rect; 4]>) -> Result<(), WinError> {
        let mut shown = self.shown.get();
        let surface = self.active_surface();
        let monitor = self.monitor_size.get();
        for (i, (clip_visual, band)) in self.band_clips.iter().zip(&self.bands).enumerate() {
            let want = bands.map(|b| b[i]).filter(|r| !r.is_empty());
            if shown[i] == want {
                continue;
            }
            // SAFETY: plain calls on live objects of one device.
            unsafe {
                match want {
                    None => band
                        .SetContent(None::<&windows::core::IUnknown>)
                        .and_then(|()| clip_visual.SetClip(None::<&IDCompositionClip>)),
                    Some(r) => {
                        let clip = D2D_RECT_F {
                            left: r.left as f32,
                            top: r.top as f32,
                            right: r.right as f32,
                            bottom: r.bottom as f32,
                        };
                        let setup = if shown[i].is_none() {
                            set_vignette_transform(band, monitor)
                                .and_then(|()| band.SetContent(surface))
                        } else {
                            Ok(())
                        };
                        setup.and_then(|()| clip_visual.SetClip2(&clip))
                    }
                }
            }
            .map_err(win("render: Layers::set_bands"))?;
            shown[i] = want;
            self.shown.set(shown);
            #[cfg(any(test, feature = "test-support"))]
            self.commit_tracker.bands.set(shown);
        }
        Ok(())
    }

    /// Switches the cached vignette surface between dark (`true`) and light (`false`)
    /// themes, re-applying the active surface to any currently shown bands. Returns
    /// `Ok(true)` if the theme changed, `Ok(false)` otherwise. Takes effect at the next
    /// [`Layers::commit`].
    pub fn set_dim_theme(&self, dark: bool) -> Result<bool, WinError> {
        if self.dark.get() == dark {
            return Ok(false);
        }
        let surface = if dark {
            &self.surface_dark
        } else {
            &self.surface_light
        };
        let shown = self.shown.get();
        let bands = self.bands.iter().enumerate();
        for band in bands
            .filter(|(i, _)| shown[*i].is_some())
            .map(|(_, b)| b)
            .chain([&self.cover])
        {
            // SAFETY: plain call on live objects of one device.
            unsafe { band.SetContent(surface) }.map_err(win("render: Layers::set_dim_theme"))?;
        }
        self.dark.set(dark);
        Ok(true)
    }

    /// Updates the monitor size used to scale the vignette across the window and refreshes
    /// transforms of any currently shown bands. Takes effect at the next [`Layers::commit`].
    pub fn set_dim_size(&self, size: Size) -> Result<(), WinError> {
        let size = at_least_one(size);
        if self.monitor_size.get() == size {
            return Ok(());
        }
        let shown = self.shown.get();
        let bands = self.bands.iter().enumerate();
        for band in bands
            .filter(|(i, _)| shown[*i].is_some())
            .map(|(_, b)| b)
            .chain([&self.cover])
        {
            // SAFETY: plain call on a live visual of one device.
            unsafe { set_vignette_transform(band, size) }
                .map_err(win("render: Layers::set_dim_size"))?;
        }
        self.monitor_size.set(size);
        Ok(())
    }

    /// What the bands show now (window pixels; `None` for a band that shows nothing), as
    /// [`Layers::set_bands`] last set them.
    pub fn bands(&self) -> [Option<Rect>; 4] {
        self.shown.get()
    }

    /// The light's cover: the dim over `rect` (window pixels, in the bands' hole), its
    /// opacity on `fade`'s line from `fade.from` to `fade.to`, which the compositor runs by
    /// itself from where it is now (`fade.since` on the caller's clock); `None` hides it.
    /// The same rectangle and fade as before cost nothing; another rectangle moves its clip
    /// only; a new fade (another `since`) refills the one animation the layers keep. Takes
    /// effect at the next [`Layers::commit`]. True when anything changed.
    pub fn show_light_cover(&self, cover: Option<(Rect, &LightFade)>) -> Result<bool, WinError> {
        let shown = self.cover_shown.get();
        let want = cover.map(|(r, f)| (r, f.since));
        if shown == want {
            return Ok(false);
        }
        let set = || -> windows::core::Result<()> {
            // SAFETY: plain calls on live objects of one device; the animation is copied by
            // SetOpacity, so refilling it later changes nothing already set.
            unsafe {
                let Some((r, fade)) = cover else {
                    return self.cover_clip.SetClip2(&D2D_RECT_F::default());
                };
                self.cover_clip.SetClip2(&D2D_RECT_F {
                    left: r.left as f32,
                    top: r.top as f32,
                    right: r.right as f32,
                    bottom: r.bottom as f32,
                })?;
                if shown.map(|s| s.1) == Some(fade.since) {
                    return Ok(());
                }
                let length = fade.length().as_secs_f64();
                if length <= 0.0 {
                    return set_opacity(&self.cover, &self.cover_effect, fade.to);
                }
                let a = &self.cover_animation;
                a.Reset()?;
                if let Ok(stats) = self.device.GetFrameStatistics()
                    && stats.timeFrequency > 0
                {
                    let elapsed = Instant::now().saturating_duration_since(fade.since);
                    let back = (elapsed.as_secs_f64() * stats.timeFrequency as f64) as i64;
                    let _ = a.SetAbsoluteBeginTime(stats.currentTime - back);
                }
                a.AddCubic(
                    0.0,
                    fade.from,
                    ((fade.to - fade.from) as f64 / length) as f32,
                    0.0,
                    0.0,
                )?;
                a.End(length, fade.to)?;
                self.cover_effect.SetOpacity(a)?;
                self.cover.SetEffect(&self.cover_effect)
            }
        };
        set().map_err(win("render: Layers::show_light_cover"))?;
        self.cover_shown.set(want);
        Ok(true)
    }

    /// Where the light's cover lies now (window pixels); `None` while hidden.
    pub fn light_cover(&self) -> Option<Rect> {
        self.cover_shown.get().map(|(r, _)| r)
    }

    /// The dim shows at `opacity` (0.0 to 1.0), held there, from the next commit.
    pub fn set_dim(&self, opacity: f32) -> Result<(), WinError> {
        set_opacity(&self.dim, &self.dim_effect, opacity)
            .map_err(win("render: Layers::set_dim"))?;
        *self.dim_set.borrow_mut() = DimSet::Held(opacity);
        Ok(())
    }

    /// The marks show at `opacity` (0.0 to 1.0), held there, from the next commit.
    pub fn set_marks(&self, opacity: f32) -> Result<(), WinError> {
        set_opacity(&self.marks, &self.marks_effect, opacity)
            .map_err(win("render: Layers::set_marks"))?;
        self.marks_set.set(MarksSet::Held(opacity));
        Ok(())
    }

    /// How the marks' opacity was last set, held or fading.
    pub fn marks_set(&self) -> MarksSet {
        self.marks_set.get()
    }

    /// The dim's opacity follows `curve` from now (the compositor's current time: a frame
    /// it shows later samples the curve that far in), then holds at its end. Nothing needs
    /// painting meanwhile. From the next commit.
    pub fn fade_dim(&self, curve: &CubicCurve) -> Result<(), WinError> {
        let begin = self
            .fade(&self.dim, &self.dim_effect, curve, 0)
            .map_err(win("render: Layers::fade_dim"))?;
        self.note_dim_fade(curve, begin);
        Ok(())
    }

    /// As [`Layers::fade_dim`], the curve begun `frames_ago` compositor frames before now:
    /// the compositor's first frame that takes the commit already shows the curve that far
    /// in. The overlay's entrance uses it so the dim's first visible step comes with the
    /// capture bar's first frame, as Snipping Tool's does, not a refresh or two after it
    /// (the curve's first steps are too faint to change a pixel).
    pub fn fade_dim_begun(&self, curve: &CubicCurve, frames_ago: u32) -> Result<(), WinError> {
        let begin = self
            .fade(&self.dim, &self.dim_effect, curve, frames_ago)
            .map_err(win("render: Layers::fade_dim_begun"))?;
        self.note_dim_fade(curve, begin);
        Ok(())
    }

    fn note_dim_fade(&self, curve: &CubicCurve, begin: Option<i64>) {
        *self.dim_set.borrow_mut() = DimSet::Fading {
            curve: curve.clone(),
            begin,
        };
    }

    /// How the dim's opacity was last set: held, or the curve it follows and when it began.
    pub fn dim_set(&self) -> DimSet {
        self.dim_set.borrow().clone()
    }

    /// Makes, ahead and unseen, the edge strip: `hwnd`, a window one row of pixels tall
    /// over this window's bottom row, shows that row as this window does (the picture, and
    /// the dim once [`Layers::mirror_strip`] sets it). For a window that must stop
    /// covering its monitor without its look changing: made a row shorter, the strip
    /// shows the row it gave up. `hwnd` should have `WS_EX_NOREDIRECTIONBITMAP`.
    pub fn make_strip(&self, hwnd: isize) -> Result<(), WinError> {
        let make = || -> windows::core::Result<Strip> {
            // SAFETY: plain calls on live objects of one device; `hwnd` is the caller's
            // live window.
            unsafe {
                let target = self
                    .device
                    .CreateTargetForHwnd(HWND(hwnd as *mut c_void), true)?;
                let visual = || self.device.CreateVisual();
                let (root, dim) = (visual()?, visual()?);
                let dim_effect = self.device.CreateEffectGroup()?;
                let band_clips = [visual()?, visual()?, visual()?, visual()?];
                let bands = [visual()?, visual()?, visual()?, visual()?];
                if self.multiply {
                    dim.cast::<IDCompositionVisual2>()?
                        .SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY)?;
                }
                dim.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
                dim.SetBorderMode(DCOMPOSITION_BORDER_MODE_HARD)?;
                for (clip, band) in band_clips.iter().zip(&bands) {
                    clip.AddVisual(band, false, None::<&IDCompositionVisual>)?;
                    dim.AddVisual(clip, false, None::<&IDCompositionVisual>)?;
                }
                // The window's bottom row at the strip's top.
                root.SetOffsetY2(1.0 - self.window_size.h as f32)?;
                root.SetContent(&self.picture_content)?;
                root.AddVisual(&dim, false, None::<&IDCompositionVisual>)?;
                target.SetRoot(&root)?;
                self.device.Commit()?;
                #[cfg(any(test, feature = "test-support"))]
                self.commit_tracker.record();
                self.targets.add(target);
                Ok(Strip {
                    _root: root,
                    dim,
                    dim_effect,
                    band_clips,
                    bands,
                    mirrored: None,
                })
            }
        };
        let strip = make().map_err(win("render: Layers::make_strip"))?;
        *self.strip.borrow_mut() = Some(strip);
        Ok(())
    }

    /// The edge strip's dim shows what this window's dim shows now: the same bands, theme
    /// and stretch, and its opacity held where it is or on the same curve from the same
    /// moment, so the two fade as one. Committed at once. False without a strip.
    pub fn mirror_strip(&self) -> Result<bool, WinError> {
        let mut strip = self.strip.borrow_mut();
        let Some(s) = strip.as_mut() else {
            return Ok(false);
        };
        let surface = self.active_surface();
        let monitor = self.monitor_size.get();
        let shown = self.shown.get();
        let dim_set = self.dim_set();
        let mirror = || -> windows::core::Result<()> {
            // SAFETY: plain calls on live objects of one device.
            unsafe {
                for ((clip, band), want) in s.band_clips.iter().zip(&s.bands).zip(shown) {
                    match want {
                        None => {
                            band.SetContent(None::<&windows::core::IUnknown>)?;
                            clip.SetClip(None::<&IDCompositionClip>)?;
                        }
                        Some(r) => {
                            set_vignette_transform(band, monitor)?;
                            band.SetContent(surface)?;
                            clip.SetClip2(&D2D_RECT_F {
                                left: r.left as f32,
                                top: r.top as f32,
                                right: r.right as f32,
                                bottom: r.bottom as f32,
                            })?;
                        }
                    }
                }
                match &dim_set {
                    DimSet::Held(opacity) => set_opacity(&s.dim, &s.dim_effect, *opacity)?,
                    DimSet::Fading { curve, begin } => {
                        let animation = self.device.CreateAnimation()?;
                        if let Some(begin) = begin {
                            let _ = animation.SetAbsoluteBeginTime(*begin);
                        }
                        for p in &curve.pieces {
                            animation.AddCubic(
                                p.begin,
                                p.constant,
                                p.linear,
                                p.quadratic,
                                p.cubic,
                            )?;
                        }
                        animation.End(curve.duration, curve.end)?;
                        s.dim_effect.SetOpacity(&animation)?;
                        s.dim.SetEffect(&s.dim_effect)?;
                    }
                }
                self.device.Commit()
            }
        };
        mirror().map_err(win("render: Layers::mirror_strip"))?;
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.record();
        s.mirrored = Some(dim_set);
        Ok(true)
    }

    /// What the edge strip's dim was last set to ([`Layers::mirror_strip`]); `None` without
    /// a strip or before.
    pub fn strip_dim(&self) -> Option<DimSet> {
        self.strip
            .borrow()
            .as_ref()
            .and_then(|s| s.mirrored.clone())
    }

    /// The marks' opacity follows `curve`, as [`Layers::fade_dim`] the dim's.
    pub fn fade_marks(&self, curve: &CubicCurve) -> Result<(), WinError> {
        self.fade(&self.marks, &self.marks_effect, curve, 0)
            .map_err(win("render: Layers::fade_marks"))?;
        self.marks_set.set(MarksSet::of(curve));
        Ok(())
    }

    fn fade(
        &self,
        visual: &IDCompositionVisual,
        effect: &IDCompositionEffectGroup,
        curve: &CubicCurve,
        frames_ago: u32,
    ) -> windows::core::Result<Option<i64>> {
        // SAFETY: plain calls on live objects of one device; the animation is copied by
        // SetOpacity, so it may go after.
        unsafe {
            let animation = self.device.CreateAnimation()?;
            // Without a begin time, the curve would start at the first frame that takes the
            // commit, a frame or so later than the caller's clock.
            let mut began = None;
            if let Ok(stats) = self.device.GetFrameStatistics() {
                let rate = stats.currentCompositionRate;
                let begin = begin_time(
                    stats.currentTime,
                    stats.timeFrequency,
                    (rate.Numerator, rate.Denominator),
                    frames_ago,
                );
                began = animation.SetAbsoluteBeginTime(begin).ok().map(|()| begin);
            }
            for p in &curve.pieces {
                animation.AddCubic(p.begin, p.constant, p.linear, p.quadratic, p.cubic)?;
            }
            animation.End(curve.duration, curve.end)?;
            effect.SetOpacity(&animation)?;
            visual.SetEffect(effect)?;
            Ok(began)
        }
    }

    /// The highlight's layer is scaled about a centre from the next commit as `entrance`
    /// closes it in, which the compositor runs by itself; at its own size with `None`.
    ///
    /// The scale is the layer's transform only while it closes in. With `None` the layer
    /// gets a plain transform that scales nothing, and the scale itself is put back to 1:
    /// what the scale's animations do after that cannot reach the line (a line stretched
    /// to twice its height about another zone's centre was seen, 2026-12-17, with the
    /// scale only set back to 1 while its animation ran).
    pub fn scale_highlight(&self, entrance: Option<&HighlightEntrance>) -> Result<(), WinError> {
        let set = || -> windows::core::Result<()> {
            // SAFETY: plain calls on live objects of one device; the animations are copied
            // by the setters, so refilling them later changes nothing already set.
            unsafe {
                match entrance {
                    None => {
                        // The type `windows` takes is reached through a struct that holds
                        // one (it does not re-export `windows_numerics`).
                        let mut still = D2D1_BRUSH_PROPERTIES::default().transform;
                        still.M11 = 1.0;
                        still.M22 = 1.0;
                        self.highlight.SetTransform2(&still)?;
                        self.highlight_scale.SetScaleX2(1.0)?;
                        self.highlight_scale.SetScaleY2(1.0)
                    }
                    Some(e) => {
                        let begin = self.begin_for_elapsed(e.elapsed);
                        fill_animation(&self.highlight_scale_x_anim, &e.scale_x, begin)?;
                        fill_animation(&self.highlight_scale_y_anim, &e.scale_y, begin)?;
                        self.highlight_scale.SetCenterX2(e.centre.0)?;
                        self.highlight_scale.SetCenterY2(e.centre.1)?;
                        self.highlight_scale
                            .SetScaleX(&self.highlight_scale_x_anim)?;
                        self.highlight_scale
                            .SetScaleY(&self.highlight_scale_y_anim)?;
                        self.highlight.SetTransform(&self.highlight_scale)
                    }
                }
            }
        };
        set().map_err(win("render: Layers::scale_highlight"))?;
        self.highlight_closing.set(entrance.is_some());
        Ok(())
    }

    /// Whether the highlight's layer has its closing-in scale on it now
    /// ([`Layers::scale_highlight`]).
    pub fn highlight_closing(&self) -> bool {
        self.highlight_closing.get()
    }

    /// Nothing of the highlight's layer shows outside `rect` (window pixels) from the next
    /// commit, whatever its scale does: the clip is its parent's, which no scale moves.
    /// `None` lifts it. As it already is costs nothing.
    pub fn guard_highlight(&self, rect: Option<Rect>) -> Result<(), WinError> {
        if self.highlight_guarded.get() == rect {
            return Ok(());
        }
        // SAFETY: plain calls on a live visual of this device.
        unsafe {
            match rect {
                Some(r) => self.highlight_guard.SetClip2(&D2D_RECT_F {
                    left: r.left as f32,
                    top: r.top as f32,
                    right: r.right as f32,
                    bottom: r.bottom as f32,
                }),
                None => self.highlight_guard.SetClip(None::<&IDCompositionClip>),
            }
        }
        .map_err(win("render: Layers::guard_highlight"))?;
        self.highlight_guarded.set(rect);
        Ok(())
    }

    /// The guard's clip as [`Layers::guard_highlight`] last set it.
    pub fn highlight_guard(&self) -> Option<Rect> {
        self.highlight_guarded.get()
    }

    /// The highlight's opacity follows `curve`, begun `elapsed` before the compositor's
    /// current time, which runs it by itself; it holds at the curve's end.
    pub fn fade_highlight(&self, curve: &CubicCurve, elapsed: Duration) -> Result<(), WinError> {
        if curve.duration <= 0.0 {
            set_opacity(&self.highlight, &self.highlight_effect, curve.end)
                .map_err(win("render: Layers::fade_highlight"))?;
            self.highlight_set.set(MarksSet::Held(curve.end));
            #[cfg(any(test, feature = "test-support"))]
            self.commit_tracker
                .highlight_set
                .set(MarksSet::Held(curve.end));
            return Ok(());
        }
        // SAFETY: plain calls on live objects of one device; the animation is copied by
        // SetOpacity, so refilling it later changes nothing already set.
        unsafe {
            let begin = self.begin_for_elapsed(elapsed);
            fill_animation(&self.highlight_opacity_anim, curve, begin)
                .and_then(|()| {
                    self.highlight_effect
                        .SetOpacity(&self.highlight_opacity_anim)
                })
                .and_then(|()| self.highlight.SetEffect(&self.highlight_effect))
        }
        .map_err(win("render: Layers::fade_highlight"))?;
        let set = MarksSet::of(curve);
        self.highlight_set.set(set);
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.highlight_set.set(set);
        Ok(())
    }

    /// The highlight's layer shows nothing from the next commit (what was painted into it
    /// stays).
    pub fn hide_highlight(&self) -> Result<(), WinError> {
        set_opacity(&self.highlight, &self.highlight_effect, 0.0)
            .map_err(win("render: Layers::hide_highlight"))?;
        self.highlight_set.set(MarksSet::Held(0.0));
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.highlight_set.set(MarksSet::Held(0.0));
        Ok(())
    }

    /// How the highlight's opacity was last set: held, or the curve it follows.
    pub fn highlight_set(&self) -> MarksSet {
        self.highlight_set.get()
    }

    /// The selection line's layer shows at `opacity` (0.0 to 1.0), held there, from the next
    /// commit.
    pub fn set_selection(&self, opacity: f32) -> Result<(), WinError> {
        set_opacity(&self.selection, &self.selection_effect, opacity)
            .map_err(win("render: Layers::set_selection"))?;
        self.selection_set.set(MarksSet::Held(opacity));
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker
            .selection_set
            .set(MarksSet::Held(opacity));
        Ok(())
    }

    /// The selection line's opacity follows `curve` from the compositor's current time and
    /// holds at its end, from the next commit.
    pub fn fade_selection(&self, curve: &CubicCurve) -> Result<(), WinError> {
        if curve.duration <= 0.0 {
            return self.set_selection(curve.end);
        }
        // SAFETY: plain calls on live objects of one device; the animation is copied by
        // SetOpacity, so refilling it later changes nothing already set.
        unsafe {
            let begin = self.begin_for_elapsed(Duration::ZERO);
            fill_animation(&self.selection_opacity_anim, curve, begin)
                .and_then(|()| {
                    self.selection_effect
                        .SetOpacity(&self.selection_opacity_anim)
                })
                .and_then(|()| self.selection.SetEffect(&self.selection_effect))
        }
        .map_err(win("render: Layers::fade_selection"))?;
        let set = MarksSet::of(curve);
        self.selection_set.set(set);
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.selection_set.set(set);
        Ok(())
    }

    /// The selection line's layer shows nothing from the next commit (what was painted into
    /// its surfaces stays warm until released).
    pub fn hide_selection(&self) -> Result<(), WinError> {
        set_opacity(&self.selection, &self.selection_effect, 0.0)
            .map_err(win("render: Layers::hide_selection"))?;
        self.selection_set.set(MarksSet::Held(0.0));
        #[cfg(any(test, feature = "test-support"))]
        {
            self.commit_tracker.selection_set.set(MarksSet::Held(0.0));
            self.commit_tracker.selection_placed.set(None);
        }
        Ok(())
    }

    /// Returns a clone of the shared commit tracker for surfaces created on `self.device`.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn commit_tracker(&self) -> Rc<CommitTracker> {
        Rc::clone(&self.commit_tracker)
    }

    /// Records the selection line's placed rectangle for commit-snapshot assertions.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn note_selection_placed(&self, rect: Option<Rect>) {
        self.commit_tracker.selection_placed.set(rect);
    }

    /// Returns all [`CommitSnapshot`]s recorded since creation or the last
    /// [`Layers::clear_commits`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn commits(&self) -> Vec<CommitSnapshot> {
        self.commit_tracker.commits.borrow().clone()
    }

    /// Clears recorded [`CommitSnapshot`]s.
    #[cfg(any(test, feature = "test-support"))]
    pub fn clear_commits(&self) {
        self.commit_tracker.commits.borrow_mut().clear();
    }

    /// How the selection line's opacity was last set: held, or the curve it follows.
    pub fn selection_set(&self) -> MarksSet {
        self.selection_set.get()
    }

    /// Sets `underlay`'s hardware clip rectangle (window pixels; `None`: empty clip). Returns
    /// `Ok(true)` if the clip changed and needs a commit.
    pub fn set_underlay_clip(&self, clip: Option<Rect>) -> Result<bool, WinError> {
        let clip = clip.filter(|r| !r.is_empty());
        if self.underlay_clip.get() == clip {
            return Ok(false);
        }
        let d2d = clip.map_or_else(D2D_RECT_F::default, |r| D2D_RECT_F {
            left: r.left as f32,
            top: r.top as f32,
            right: r.right as f32,
            bottom: r.bottom as f32,
        });
        // SAFETY: plain call on a live visual of this device.
        unsafe { self.underlay.SetClip2(&d2d) }
            .map_err(win("render: Layers::set_underlay_clip"))?;
        self.underlay_clip.set(clip);
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.underlay_clip.set(clip);
        Ok(true)
    }

    /// Sets the underlay layer's opacity (`0.0` to `1.0`) from the next commit.
    pub fn set_underlay(&self, opacity: f32) -> Result<(), WinError> {
        let o = opacity.clamp(0.0, 1.0);
        set_opacity(&self.underlay, &self.underlay_effect, o)
            .map_err(win("render: Layers::set_underlay"))?;
        self.underlay_set.set(MarksSet::Held(o));
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.underlay_set.set(MarksSet::Held(o));
        Ok(())
    }

    /// The underlay layer's opacity follows `curve` from the compositor's current time and
    /// holds at its end, from the next commit.
    pub fn fade_underlay(&self, curve: &CubicCurve) -> Result<(), WinError> {
        if curve.duration <= 0.0 {
            return self.set_underlay(curve.end);
        }
        // SAFETY: plain calls on live objects of one device; the animation is copied by
        // SetOpacity, so refilling it later changes nothing already set.
        unsafe {
            let begin = self.begin_for_elapsed(Duration::ZERO);
            fill_animation(&self.underlay_opacity_anim, curve, begin)
                .and_then(|()| self.underlay_effect.SetOpacity(&self.underlay_opacity_anim))
                .and_then(|()| self.underlay.SetEffect(&self.underlay_effect))
        }
        .map_err(win("render: Layers::fade_underlay"))?;
        let set = MarksSet::of(curve);
        self.underlay_set.set(set);
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.underlay_set.set(set);
        Ok(())
    }

    /// Hides the underlay layer (opacity `0.0` and empty clip) from the next commit.
    pub fn hide_underlay(&self) -> Result<(), WinError> {
        self.set_underlay_clip(None)?;
        set_opacity(&self.underlay, &self.underlay_effect, 0.0)
            .map_err(win("render: Layers::hide_underlay"))?;
        self.underlay_set.set(MarksSet::Held(0.0));
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.underlay_set.set(MarksSet::Held(0.0));
        Ok(())
    }

    /// How the underlay layer's opacity was last set: held, or the curve it follows.
    pub fn underlay_set(&self) -> MarksSet {
        self.underlay_set.get()
    }

    /// Hardware clip currently set on the underlay layer (window pixels), if any.
    pub fn underlay_clip(&self) -> Option<Rect> {
        self.underlay_clip.get()
    }

    /// The hint layer's opacity follows `curve`, begun `elapsed` before the compositor's
    /// current time, and holds at the curve's end.
    pub fn fade_hint(&self, curve: &CubicCurve, elapsed: Duration) -> Result<(), WinError> {
        if curve.duration <= 0.0 {
            set_opacity(&self.hint, &self.hint_effect, curve.end)
                .map_err(win("render: Layers::fade_hint"))?;
            self.hint_set.set(MarksSet::Held(curve.end));
            return Ok(());
        }
        // SAFETY: plain calls on live objects of one device; the animation is copied by
        // SetOpacity, so refilling it later changes nothing already set.
        unsafe {
            let begin = self.begin_for_elapsed(elapsed);
            fill_animation(&self.hint_opacity_anim, curve, begin)
                .and_then(|()| self.hint_effect.SetOpacity(&self.hint_opacity_anim))
                .and_then(|()| self.hint.SetEffect(&self.hint_effect))
        }
        .map_err(win("render: Layers::fade_hint"))?;
        self.hint_set.set(MarksSet::of(curve));
        Ok(())
    }

    /// The hint layer shows nothing from the next commit.
    pub fn hide_hint(&self) -> Result<(), WinError> {
        set_opacity(&self.hint, &self.hint_effect, 0.0)
            .map_err(win("render: Layers::hide_hint"))?;
        self.hint_set.set(MarksSet::Held(0.0));
        Ok(())
    }

    /// How the hint layer's opacity was last set: held, or the curve it follows.
    pub fn hint_set(&self) -> MarksSet {
        self.hint_set.get()
    }

    /// Compositor frame clock timestamp `elapsed` before `GetFrameStatistics().currentTime`.
    fn begin_for_elapsed(&self, elapsed: Duration) -> Option<i64> {
        // SAFETY: plain call on a live device; only fills in frame statistics.
        unsafe { self.device.GetFrameStatistics() }
            .ok()
            .filter(|stats| stats.timeFrequency > 0)
            .map(|stats| {
                let back = (elapsed.as_secs_f64() * stats.timeFrequency as f64) as i64;
                stats.currentTime - back
            })
    }

    /// Sends every change since the last commit to the compositor, to show together in one
    /// of its frames.
    pub fn commit(&self) -> Result<(), WinError> {
        // SAFETY: a plain call on a live device.
        unsafe { self.device.Commit() }.map_err(win("render: IDCompositionDevice::Commit"))?;
        #[cfg(any(test, feature = "test-support"))]
        self.commit_tracker.record();
        Ok(())
    }

    /// Whether the opacities are applied as they are composed (DirectComposition's multiply
    /// mode), rather than through an off-screen surface. For the log.
    pub fn multiplies(&self) -> bool {
        self.multiply
    }

    /// When the desktop compositor's next frame is expected, and at what rate it makes
    /// frames, from `IDCompositionDevice::GetFrameStatistics` (`nextEstimatedFrameTime`,
    /// `currentCompositionRate`). The compositor makes one frame for every display per cycle;
    /// a frame presented before that frame starts is in it. `None` when Windows cannot say,
    /// or says something implausible (a rate outside 20 to 1000 frames per second, a next
    /// frame further than a second from now).
    pub fn compositor_clock(&self) -> Option<CompositorClock> {
        // SAFETY: a live device; the call only fills in the statistics.
        let stats = unsafe { self.device.GetFrameStatistics() }.ok()?;
        let at = Instant::now();
        let rate = stats.currentCompositionRate;
        if rate.Numerator == 0 || rate.Denominator == 0 || stats.timeFrequency <= 0 {
            return None;
        }
        let hz = f64::from(rate.Numerator) / f64::from(rate.Denominator);
        if !(20.0..=1000.0).contains(&hz) {
            return None;
        }
        let ahead = stats
            .nextEstimatedFrameTime
            .checked_sub(stats.currentTime)? as f64
            / stats.timeFrequency as f64;
        if ahead.abs() > 1.0 {
            return None;
        }
        let offset = Duration::from_secs_f64(ahead.abs());
        let next = if ahead >= 0.0 {
            at.checked_add(offset)?
        } else {
            at.checked_sub(offset)?
        };
        Some(CompositorClock {
            next,
            period: Duration::from_secs_f64(1.0 / hz),
        })
    }
}

impl Layers {
    /// When the desktop compositor expects its next frame, as it says it
    /// (`IDCompositionDevice::GetFrameStatistics`, `nextEstimatedFrameTime`), in
    /// `QueryPerformanceCounter` ticks: the statistics' `currentTime` is that counter and
    /// `timeFrequency` its rate, which [`Layers::compositor_clock`] relies on too. `None`
    /// when Windows cannot say, or when its rate is not `qpc_freq` (ticks a second).
    pub fn compositor_next_frame_qpc(&self, qpc_freq: i64) -> Option<i64> {
        // SAFETY: a live device; the call only fills in the statistics.
        let stats = unsafe { self.device.GetFrameStatistics() }.ok()?;
        (stats.timeFrequency == qpc_freq && stats.nextEstimatedFrameTime > 0)
            .then_some(stats.nextEstimatedFrameTime)
    }
}

/// `visual` at `opacity` through `effect`, or with no effect at all when fully opaque, which
/// costs the compositor nothing.
pub(crate) fn set_opacity(
    visual: &IDCompositionVisual,
    effect: &IDCompositionEffectGroup,
    opacity: f32,
) -> windows::core::Result<()> {
    // SAFETY: plain calls on live objects of one device.
    unsafe {
        if opacity >= 1.0 {
            visual.SetEffect(None::<&IDCompositionEffect>)
        } else {
            effect.SetOpacity2(opacity.max(0.0))?;
            visual.SetEffect(effect)
        }
    }
}

/// Refills a reusable DirectComposition `animation` with `curve`, starting at `begin` on the
/// compositor's clock when given.
fn fill_animation(
    animation: &IDCompositionAnimation,
    curve: &CubicCurve,
    begin: Option<i64>,
) -> windows::core::Result<()> {
    // SAFETY: plain calls on a live animation of this device; callers attach it via a
    // setter that copies its segments before the next reset.
    unsafe {
        animation.Reset()?;
        if let Some(begin) = begin {
            let _ = animation.SetAbsoluteBeginTime(begin);
        }
        for p in &curve.pieces {
            animation.AddCubic(p.begin, p.constant, p.linear, p.quadratic, p.cubic)?;
        }
        animation.End(curve.duration, curve.end)
    }
}

/// What [`Layers::compositor_clock`] tells: the compositor's frames come every `period`,
/// one of them (an estimate) at `next`, which may already be past.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompositorClock {
    /// One of the compositor's frames: the next, by its estimate when asked.
    pub next: Instant,
    /// The time between two of its frames.
    pub period: Duration,
}

/// What [`Target::swap_sample`] tells: by one of the display's refreshes, the last present
/// it had shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapSample {
    /// The last present shown, numbered as `GetLastPresentCount` numbers them.
    pub present_count: u32,
    /// The refresh that present was shown at, a running count as `sync_refresh_count`
    /// (`DXGI_FRAME_STATISTICS::PresentRefreshCount`).
    pub present_refresh_count: u32,
    /// The refresh, a running count of the display's refreshes.
    pub sync_refresh_count: u32,
    /// When that refresh was, in `QueryPerformanceCounter` ticks.
    pub sync_qpc: i64,
}

fn at_least_one(s: Size) -> Size {
    Size {
        w: s.w.max(1),
        h: s.h.max(1),
    }
}

fn props(options: D2D1_BITMAP_OPTIONS, alpha: D2D1_ALPHA_MODE) -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: alpha,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: options,
        ..Default::default()
    }
}

fn new_bitmap(
    ctx: &ID2D1DeviceContext,
    size: Size,
    options: D2D1_BITMAP_OPTIONS,
    alpha: D2D1_ALPHA_MODE,
) -> Result<ID2D1Bitmap1, WinError> {
    tiles::within_one_bitmap(size.w, size.h).map_err(win("render: CreateBitmap"))?;
    let props = props(options, alpha);
    // SAFETY: no source data; `props` is a live local.
    unsafe {
        ctx.CreateBitmap(
            D2D_SIZE_U {
                width: size.w,
                height: size.h,
            },
            None,
            0,
            &props,
        )
    }
    .map_err(win("render: CreateBitmap"))
}

/// Makes the swap chain's back buffer the target of `ctx`.
fn bind_swap_chain(
    ctx: &ID2D1DeviceContext,
    swap: &IDXGISwapChain1,
    alpha: D2D1_ALPHA_MODE,
) -> Result<ID2D1Bitmap1, WinError> {
    let props = props(
        D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        alpha,
    );
    // SAFETY: buffer 0 of a live flip-model swap chain is a DXGI surface.
    unsafe {
        let surface: IDXGISurface = swap.GetBuffer(0).map_err(win("render: GetBuffer"))?;
        let bitmap = ctx
            .CreateBitmapFromDxgiSurface(&surface, Some(&props))
            .map_err(win("render: CreateBitmapFromDxgiSurface"))?;
        ctx.SetTarget(&bitmap);
        Ok(bitmap)
    }
}

/// A picture on the device, ready to draw with [`Painter::bitmap`].
///
/// Belongs to the device it was made on; after [`Renderer::recover`] make it again. A clone
/// is another handle to the same picture on the device, not a copy of its pixels.
#[derive(Clone)]
pub struct Image {
    /// The picture on the device; for one held in tiles, a 1 x 1 stand-in that only names
    /// it (never drawn).
    pub(crate) bitmap: ID2D1Bitmap1,
    size: Size,
    pub(crate) dev: Rc<DeviceState>,
    /// The tiles of a picture larger than one bitmap can be ([`tiles`]); `None` for every
    /// other picture, which is `bitmap` itself.
    pub(crate) tiles: Option<Rc<tiles::Tiles>>,
}

impl Image {
    /// Width and height in pixels.
    pub fn size(&self) -> Size {
        self.size
    }

    /// Whether the picture is held in tiles (larger than one bitmap of the graphics card).
    pub fn is_tiled(&self) -> bool {
        self.tiles.is_some()
    }

    /// For a picture held in tiles, the tile holding all of `r` (picture pixels), made now
    /// if it is not yet, and where its first pixel lies in the picture; `None` when no tile
    /// holds all of it (or the picture is not in tiles).
    pub(crate) fn tile_holding(
        &self,
        r: Rect,
    ) -> Result<Option<(ID2D1Bitmap1, snip_geometry::Point)>, WinError> {
        let Some(tiles) = &self.tiles else {
            return Ok(None);
        };
        let find = |spans: &[tiles::Span], a: i32, b: i32| {
            spans
                .iter()
                .position(|s| a >= s.held.0 as i32 && b <= s.held.1 as i32)
        };
        let (Some(i), Some(j)) = (
            find(&tiles.cols, r.left, r.right),
            find(&tiles.rows, r.top, r.bottom),
        ) else {
            return Ok(None);
        };
        let at = snip_geometry::Point {
            x: tiles.cols[i].held.0 as i32,
            y: tiles.rows[j].held.0 as i32,
        };
        Ok(Some((tiles.bitmap(&self.dev, i, j)?, at)))
    }

    /// How many of its tiles are on the graphics card (0 for a picture not in tiles), for
    /// tests of when they are made.
    #[cfg(feature = "test-support")]
    pub fn tiles_made(&self) -> usize {
        self.tiles.as_ref().map_or(0, |t| t.made())
    }
}

/// Fails for a bitmap with no pixels or whose buffer does not match its size.
fn check_bitmap(b: &Bitmap) -> Result<(), WinError> {
    let expected = (b.size.w as usize)
        .saturating_mul(b.size.h as usize)
        .saturating_mul(4);
    if b.size.w == 0 || b.size.h == 0 || b.bgra.len() != expected {
        return Err(WinError::new(
            "render: image of a malformed bitmap",
            E_INVALIDARG,
        ));
    }
    Ok(())
}

/// The DirectComposition objects of a transparent window, kept alive with it, and the dot
/// shown over its content ([`Target::show_dot`]), made at its first use.
struct Composition {
    device: IDCompositionDevice,
    /// The root visual, whose content is the swap chain.
    visual: IDCompositionVisual,
    dot: Option<dot::DotLayer>,
    /// The opacity played on `visual` ([`Target::fade_content`]), once one is.
    fade: Option<content_fade::ContentFade>,
    /// The window's target, last ([`Targets`]).
    _targets: Targets,
}

struct Window {
    swap: IDXGISwapChain1,
    /// Cached `IDXGISwapChainMedia` interface for [`Target::presentation_mode`], queried once
    /// when the swap chain is created to avoid per-frame COM `QueryInterface` calls.
    media: Option<IDXGISwapChainMedia>,
    alpha: D2D1_ALPHA_MODE,
    /// The swap chain's flags, which `ResizeBuffers` must repeat.
    flags: DXGI_SWAP_CHAIN_FLAG,
    /// The frame latency waitable object of a paced window.
    waitable: Option<HANDLE>,
    /// Flip-sequential, so parts of a frame can be presented.
    sequential: bool,
    composition: Option<Composition>,
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(h) = self.waitable.take() {
            // SAFETY: the handle came from GetFrameLatencyWaitableObject and is closed once.
            let _ = unsafe { CloseHandle(h) };
        }
    }
}

/// What a [`Painter`] needs from its target.
pub(crate) struct TargetResources {
    pub(crate) factory: ID2D1Factory1,
    pub(crate) ctx: ID2D1DeviceContext,
    pub(crate) brush: ID2D1SolidColorBrush,
    /// Last colour written into `brush` via `SetColor`, skipping redundant COM calls.
    pub(crate) last_color: Option<[u8; 4]>,
    pub(crate) round: ID2D1StrokeStyle,
    /// Flat ends and round joins: the highlighter's.
    pub(crate) flat: ID2D1StrokeStyle,
    /// The context as a Direct2D 1.2 one, for geometry realizations; `None` if it is not.
    pub(crate) ctx1: Option<ID2D1DeviceContext1>,
    pub(crate) formats: FormatCache,
    /// Ink chunks tessellated so far ([`Painter::ink`]).
    pub(crate) ink: InkCache,
    /// Scratch bitmaps and effects for blurs.
    pub(crate) scratch: Scratch,
    pub(crate) preview: PreviewLayers,
}

/// Something to paint into: an off-screen bitmap or a window.
pub struct Target {
    pub(crate) dev: Rc<DeviceState>,
    pub(crate) res: TargetResources,
    bitmap: ID2D1Bitmap1,
    window: Option<Window>,
    /// The DirectComposition surface painted into instead of `bitmap` (a stand-in then),
    /// for the picture layer of [`Renderer::for_layered_window`].
    surface: Option<SurfaceLayer>,
    size: Size,
    /// The error of a [`Painter`] that was dropped without [`Painter::finish`].
    pub(crate) pending: Option<WinError>,
    /// How many frame signals [`Target::frame_ready`] has taken.
    signals_taken: u64,
    /// A test holds the signals back: [`Target::frame_ready`] finds none.
    #[cfg(any(test, feature = "test-support"))]
    signals_held_back: bool,
    /// A test waited for a signal, which the next [`Target::frame_ready`] takes.
    #[cfg(any(test, feature = "test-support"))]
    signal_waited_for: bool,
    /// How many `SyncInterval = 0` swap-chain presents completed on this target.
    #[cfg(any(test, feature = "test-support"))]
    immediate_presents: u64,
    /// How many `SyncInterval = 1` swap-chain presents completed on this target.
    #[cfg(any(test, feature = "test-support"))]
    synced_presents: u64,
    /// The event query a window's target ends for [`Target::mark_drawn`] and
    /// [`Target::wait_for_gpu`], made with the target and used again for each mark: making
    /// the device's first query costs ~0.6 ms, each later one ~0.01 ms, on the first
    /// visible frame's way.
    fence: Option<ID3D11Query>,
    /// The mark [`Target::mark_drawn`] left after this painting's drawing, until
    /// [`Target::wait_for_drawn`] takes it or the next painting begins.
    drawn: Option<ID3D11Query>,
}

impl Target {
    /// Drops what the target keeps between frames to paint faster: the blurs' free scratch
    /// bitmaps, the tessellated ink and the preview layers. For a hidden or closing window, the next
    /// frame makes again what it needs. The blur effects stay (they hold no pixels).
    pub fn trim(&mut self) {
        self.res.scratch.trim();
        self.res.ink.clear();
        self.res.preview = PreviewLayers::default();
    }

    /// The free blur scratch bitmaps and the ink tessellations kept, for tests of
    /// [`Target::trim`].
    #[cfg(feature = "test-support")]
    pub fn kept(&self) -> (usize, usize) {
        (self.res.scratch.free_count(), self.res.ink.len())
    }

    /// How many blur scratch bitmaps it has made, for tests.
    #[cfg(feature = "test-support")]
    pub fn scratch_made(&self) -> usize {
        self.res.scratch.created()
    }

    /// How many blur results it has made, for tests that check they are kept.
    #[cfg(feature = "test-support")]
    pub fn blurs_made(&self) -> usize {
        self.res.scratch.made()
    }

    /// How many summaries of the drawing's strokes it has worked out from their points,
    /// for tests that check they are kept.
    #[cfg(feature = "test-support")]
    pub fn ink_summaries_made(&self) -> usize {
        self.res.ink.summaries_made()
    }

    /// Starts painting. Fails when the device is lost.
    ///
    /// The painting ends with [`Painter::finish`], or when the painter is dropped; an error
    /// then is returned by the next [`Target::present`] or [`Target::read_back`].
    pub fn begin(&mut self) -> Result<Painter<'_>, WinError> {
        if let Some(s) = &mut self.surface {
            s.area = None;
        }
        self.begin_drawing()
    }

    /// For a target painting into a surface: starts painting `area` of it alone (in the
    /// surface's pixels, inside it), the rest kept as it is; what is painted outside it is
    /// left out. Painting is in the surface's pixels, as with [`Target::begin`]. For other
    /// targets, as [`Target::begin`].
    pub fn begin_area(&mut self, area: Rect) -> Result<Painter<'_>, WinError> {
        if let Some(s) = &mut self.surface {
            s.area = Some(area);
        }
        self.begin_drawing()
    }

    fn begin_drawing(&mut self) -> Result<Painter<'_>, WinError> {
        self.dev.check()?;
        self.pending = None;
        self.drawn = None;
        if let Some(s) = &mut self.surface {
            s.begin_draw(&self.res.ctx, &self.dev, self.size)?;
        }
        Ok(Painter::new(self))
    }

    /// For a target painting into a virtual surface: lets go of the memory of every part
    /// but `keep` (surface pixels); those parts show nothing until painted again. Does
    /// nothing for other targets.
    pub fn trim_surface(&self, keep: &[Rect]) -> Result<(), WinError> {
        let Some(v) = self.surface.as_ref().and_then(|s| s.trim.as_ref()) else {
            return Ok(());
        };
        let rects: Vec<RECT> = keep
            .iter()
            .map(|r| RECT {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            })
            .collect();
        // SAFETY: a live virtual surface, not being drawn; the rectangles are live.
        unsafe { v.Trim(Some(&rects)) }.map_err(win("render: IDCompositionVirtualSurface::Trim"))
    }

    /// While a painting into a surface is under way, where its pixels are in what the
    /// context paints into; `None` otherwise.
    pub(crate) fn surface_area(&self) -> Option<RectF> {
        self.surface.as_ref().and_then(|s| s.drawing)
    }

    /// While a painting of a part of a surface is under way ([`Target::begin_area`]), where
    /// the surface's (0, 0) is in what the context paints into.
    pub(crate) fn surface_origin(&self) -> Option<(f32, f32)> {
        self.surface.as_ref().and_then(|s| s.origin)
    }

    /// Ends a painting into a surface, once the context's drawing has ended. Does nothing
    /// for other targets.
    pub(crate) fn end_surface(&mut self) -> Result<(), WinError> {
        match &mut self.surface {
            Some(s) => s.end_draw(&self.res.ctx, &self.dev),
            None => Ok(()),
        }
    }

    /// Whether this target paints into an opaque DirectComposition surface
    /// (`DXGI_ALPHA_MODE_IGNORE`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_opaque_surface(&self) -> bool {
        self.surface.as_ref().is_some_and(|s| s.opaque)
    }

    /// The actual DXGI swap-chain alpha mode reported by `IDXGISwapChain1::GetDesc1`, or
    /// `None` for off-screen and DirectComposition surface targets.
    #[cfg(any(test, feature = "test-support"))]
    pub fn swap_chain_alpha_mode(&self) -> Option<&'static str> {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_STRAIGHT;

        let w = self.window.as_ref()?;
        // SAFETY: live swap chain; `GetDesc1` returns a plain descriptor by value.
        let desc = unsafe { w.swap.GetDesc1() }.ok()?;
        Some(match desc.AlphaMode {
            DXGI_ALPHA_MODE_PREMULTIPLIED => "premultiplied",
            DXGI_ALPHA_MODE_STRAIGHT => "straight",
            DXGI_ALPHA_MODE_IGNORE => "ignore",
            _ => "unspecified",
        })
    }

    /// Whether it paints into a DirectComposition surface (a window's picture layer),
    /// which keeps what was painted into it until it is painted again, shown or hidden.
    pub fn is_surface(&self) -> bool {
        self.surface.is_some()
    }

    /// What this off-screen target holds, as a picture to draw from (the pixels it holds
    /// now; painting into it again changes them). For a window's target it is its back
    /// buffer: use it only for off-screen targets.
    pub fn as_image(&self) -> Image {
        Image {
            bitmap: self.bitmap.clone(),
            size: self.size,
            dev: Rc::clone(&self.dev),
            tiles: None,
        }
    }

    /// The size in pixels.
    pub fn size(&self) -> Size {
        self.size
    }

    /// Shows what was painted. Does nothing for an off-screen target. For a surface (the
    /// picture layer of [`Renderer::for_layered_window`]) it is a commit of the window's
    /// layers: changes made to the [`Layers`] before it show with it.
    pub fn present(&mut self) -> Result<(), WinError> {
        self.pending.map_or(Ok(()), Err)?;
        self.dev.check()?;
        if let Some(s) = &self.surface {
            // SAFETY: a plain call on a live device; the painting has ended.
            let hr = unsafe { s.device.Commit() };
            if let Err(e) = &hr
                && is_loss(e.code().0)
            {
                self.dev.mark_lost();
            }
            let res = hr.map_err(win("render: IDCompositionDevice::Commit"));
            #[cfg(any(test, feature = "test-support"))]
            if res.is_ok()
                && let Some(tracker) = &s.commit_tracker
            {
                tracker.record();
            }
            return res;
        }
        let Some(w) = &self.window else {
            return Ok(());
        };
        // SAFETY: a live swap chain; painting has ended.
        let hr = unsafe { w.swap.Present(1, DXGI_PRESENT(0)) };
        if is_loss(hr.0) {
            self.dev.mark_lost();
        }
        let res = hr.ok().map_err(win("render: Present"));
        #[cfg(any(test, feature = "test-support"))]
        if res.is_ok() {
            self.synced_presents += 1;
        }
        res
    }

    /// Shows what was painted without waiting for the next vblank (`SyncInterval = 0`).
    /// For windows that share a UI thread with other animated swap chains or pace their own
    /// frames through a waitable frame latency object or compositor clock. Does nothing for
    /// an off-screen target.
    pub fn present_immediate(&mut self) -> Result<(), WinError> {
        self.pending.map_or(Ok(()), Err)?;
        self.dev.check()?;
        if let Some(s) = &self.surface {
            // SAFETY: a plain call on a live device; the painting has ended.
            let hr = unsafe { s.device.Commit() };
            if let Err(e) = &hr
                && is_loss(e.code().0)
            {
                self.dev.mark_lost();
            }
            let res = hr.map_err(win("render: IDCompositionDevice::Commit"));
            #[cfg(any(test, feature = "test-support"))]
            if res.is_ok()
                && let Some(tracker) = &s.commit_tracker
            {
                tracker.record();
            }
            return res;
        }
        let Some(w) = &self.window else {
            return Ok(());
        };
        // SAFETY: a live swap chain; painting has ended.
        let hr = unsafe { w.swap.Present(0, DXGI_PRESENT(0)) };
        if is_loss(hr.0) {
            self.dev.mark_lost();
        }
        let res = hr.ok().map_err(win("render: Present"));
        #[cfg(any(test, feature = "test-support"))]
        if res.is_ok() {
            self.immediate_presents += 1;
        }
        res
    }

    /// Waits, for at most `limit`, until the graphics card has done the work submitted so
    /// far on this target's device: its frame just presented is painted, so the compositor
    /// can take it at its next frame. True when it has; false on time-out or a failure.
    ///
    /// Issued after a present, it also waits for whatever the present queued on the card:
    /// where the frame was painted whole, [`Target::mark_drawn`] and
    /// [`Target::wait_for_drawn`] wait for the drawing alone.
    pub fn wait_for_gpu(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        self.end_event()
            .is_some_and(|query| self.wait_event(&query, until))
    }

    /// Marks, on the graphics card, the end of the painting that has just finished
    /// ([`Painter::finish`]), before its present: [`Target::wait_for_drawn`] then waits for
    /// that drawing alone, not for what the present queues after it. For a frame painted
    /// whole (`Present1` copies a frame of parts' other pixels from the frame before after
    /// the mark). The next [`Target::begin`] drops a mark not waited for. False when the
    /// mark could not be made.
    pub fn mark_drawn(&mut self) -> bool {
        self.drawn = self.end_event();
        self.drawn.is_some()
    }

    /// Waits, for at most `limit`, until the graphics card has done the drawing
    /// [`Target::mark_drawn`] marked. `None` when there is no mark; otherwise true when the
    /// drawing is done (the mark is taken), false on time-out or a failure (the mark stays,
    /// for another wait).
    pub fn wait_for_drawn(&mut self, limit: Duration) -> Option<bool> {
        let until = Instant::now() + limit;
        let done = self.wait_event(self.drawn.as_ref()?, until);
        if done {
            self.drawn = None;
        }
        Some(done)
    }

    /// An event query ended on the device's immediate context: done once the card has done
    /// all the work submitted before it. The target's own ([`Target::fence`]), ended again,
    /// when it has one; else a new one. `None` when it could not be made.
    fn end_event(&self) -> Option<ID3D11Query> {
        let query = match &self.fence {
            Some(q) => q.clone(),
            None => event_query(&self.dev.d3d)?,
        };
        // SAFETY: plain calls on a live device; the query is of that device.
        unsafe { self.dev.d3d.GetImmediateContext().ok()?.End(&query) };
        Some(query)
    }

    /// Waits until `until` for the event query `query` ([`Target::end_event`]). True when
    /// the work before it is done; false on time-out or a failure.
    fn wait_event(&self, query: &ID3D11Query, until: Instant) -> bool {
        // SAFETY: plain calls on a live device; `done` is a live local of the size given.
        unsafe {
            let Ok(ctx) = self.dev.d3d.GetImmediateContext() else {
                return false;
            };
            // The work before the query reaches the card (a present has sent it already).
            ctx.Flush();
            let mut done = 0i32;
            let size = std::mem::size_of::<i32>() as u32;
            loop {
                match ctx.GetData(query, Some((&raw mut done).cast()), size, 0) {
                    Ok(()) if done != 0 => return true,
                    Ok(()) => {}
                    Err(_) => return false,
                }
                if Instant::now() >= until {
                    return false;
                }
                std::thread::yield_now();
            }
        }
    }

    /// Whether [`Target::present_parts`] works: a window whose swap chain is flip-sequential
    /// (a transparent one).
    pub fn can_present_parts(&self) -> bool {
        self.window.as_ref().is_some_and(|w| w.sequential)
    }

    /// Shows a frame in which only `parts` (target pixels) were painted; every other pixel
    /// must be as in the frame presented before, which Windows copies over itself. Each part
    /// must have been painted completely (`IDXGISwapChain1::Present1` with dirty
    /// rectangles). Parts are clipped to the target; when none is left, nothing is
    /// presented. Fails for a target where [`Target::can_present_parts`] is false; does
    /// nothing for an off-screen one.
    pub fn present_parts(&mut self, parts: &[Rect]) -> Result<(), WinError> {
        self.present_parts_with(parts, 1)
    }

    /// Like [`Target::present_parts`], but without waiting for the next vblank
    /// (`SyncInterval = 0`). For paced windows that share a UI thread with other animated
    /// swap chains.
    pub fn present_parts_immediate(&mut self, parts: &[Rect]) -> Result<(), WinError> {
        self.present_parts_with(parts, 0)
    }

    fn present_parts_with(&mut self, parts: &[Rect], sync_interval: u32) -> Result<(), WinError> {
        self.pending.map_or(Ok(()), Err)?;
        self.dev.check()?;
        if self.surface.is_some() {
            return Err(WinError::new(
                "render: parts presented on a surface",
                E_INVALIDARG,
            ));
        }
        let Some(w) = &self.window else {
            return Ok(());
        };
        if !w.sequential {
            return Err(WinError::new(
                "render: parts presented on a swap chain that discards",
                E_INVALIDARG,
            ));
        }
        let bounds = Rect {
            left: 0,
            top: 0,
            right: i32::try_from(self.size.w).unwrap_or(i32::MAX),
            bottom: i32::try_from(self.size.h).unwrap_or(i32::MAX),
        };
        const STACK_CAP: usize = 16;
        let mut stack = [RECT::default(); STACK_CAP];
        let mut count = 0usize;
        let mut heap: Vec<RECT> = Vec::new();
        for r in parts.iter().filter_map(|r| r.intersect(&bounds)) {
            let rect = RECT {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            };
            if heap.is_empty() && count < STACK_CAP {
                stack[count] = rect;
                count += 1;
            } else {
                if heap.is_empty() {
                    heap.reserve(parts.len());
                    heap.extend_from_slice(&stack[..count]);
                }
                heap.push(rect);
            }
        }
        let dirty: &mut [RECT] = if heap.is_empty() {
            &mut stack[..count]
        } else {
            &mut heap[..]
        };
        if dirty.is_empty() {
            return Ok(());
        }
        let params = DXGI_PRESENT_PARAMETERS {
            DirtyRectsCount: u32::try_from(dirty.len()).unwrap_or(u32::MAX),
            pDirtyRects: dirty.as_mut_ptr(),
            pScrollRect: std::ptr::null_mut(),
            pScrollOffset: std::ptr::null_mut(),
        };
        // SAFETY: a live swap chain; painting has ended; `params` points at `dirty`, which
        // outlives the call.
        let hr = unsafe { w.swap.Present1(sync_interval, DXGI_PRESENT(0), &params) };
        if is_loss(hr.0) {
            self.dev.mark_lost();
        }
        let res = hr.ok().map_err(win("render: Present1"));
        #[cfg(any(test, feature = "test-support"))]
        if res.is_ok() {
            if sync_interval == 0 {
                self.immediate_presents += 1;
            } else {
                self.synced_presents += 1;
            }
        }
        res
    }

    /// How the last frames reached the screen, from `IDXGISwapChainMedia::
    /// GetFrameStatisticsMedia`: "composed" (by the desktop compositor), "overlay" (scanned
    /// out on its own: independent flip or a hardware overlay plane), "none" or "failure";
    /// `None` for an off-screen target or when Windows cannot tell (before the first frame
    /// was shown, for example). For the log.
    pub fn presentation_mode(&self) -> Option<&'static str> {
        let media = self.window.as_ref()?.media.as_ref()?;
        let mut stats = DXGI_FRAME_STATISTICS_MEDIA::default();
        // SAFETY: `stats` is a live local the call fills in.
        unsafe { media.GetFrameStatisticsMedia(&mut stats) }.ok()?;
        Some(match stats.CompositionMode {
            DXGI_FRAME_PRESENTATION_MODE_COMPOSED => "composed",
            DXGI_FRAME_PRESENTATION_MODE_OVERLAY => "overlay",
            DXGI_FRAME_PRESENTATION_MODE_NONE => "none",
            _ => "failure",
        })
    }

    /// The handle that signals when a paced window's swap chain can take the next frame
    /// (see [`Renderer::for_paced_window`]); `None` for other targets. Waiting on it takes
    /// the signal. Valid while the target lives.
    pub fn frame_waitable(&self) -> Option<HANDLE> {
        self.window.as_ref().and_then(|w| w.waitable)
    }

    /// Takes the signals of [`Target::frame_waitable`] that are already there, without
    /// waiting, and tells whether there was one: the swap chain can take a frame now.
    ///
    /// Call it before painting a frame that was not waited for, so the signal of an earlier
    /// frame does not count for a later one. Always `false` for a target that is not paced.
    pub fn frame_ready(&mut self) -> bool {
        let Some(h) = self.frame_waitable() else {
            return false;
        };
        let mut ready = false;
        #[cfg(any(test, feature = "test-support"))]
        {
            if self.signals_held_back {
                return false;
            }
            if std::mem::take(&mut self.signal_waited_for) {
                ready = true;
                self.signals_taken += 1;
            }
        }
        // The object counts the frames the display took; frames painted without waiting
        // (such as immediate presents under VRR) can stack multiple credits on retirement.
        // Drain up to 64 rounds (breaks immediately on the first WAIT_TIMEOUT, so fixed-rate
        // desktops do at most 1-2 iterations while clearing any stacked VRR burst credits).
        for _ in 0..64 {
            // SAFETY: a live handle owned by this target; a zero timeout never blocks.
            if unsafe { WaitForSingleObject(h, 0) } != WAIT_OBJECT_0 {
                break;
            }
            ready = true;
            self.signals_taken += 1;
        }
        ready
    }

    /// How many frame signals [`Target::frame_ready`] has taken since the target was made:
    /// a caller that compares it before and after a call knows whether that call took one.
    pub fn signals_taken(&self) -> u64 {
        self.signals_taken
    }

    /// With `on`, [`Target::frame_ready`] finds no signal whatever the display does, so a test
    /// of a swap chain without one does not depend on when the last frame retires.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_signals_back(&mut self, on: bool) {
        self.signals_held_back = on;
    }

    /// Waits until the display has taken a frame, however long that takes, and leaves the
    /// signal for the next [`Target::frame_ready`] to take. False for a target not paced.
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait_for_signal(&mut self) -> bool {
        let Some(h) = self.frame_waitable() else {
            return false;
        };
        // SAFETY: a live handle owned by this target.
        self.signal_waited_for |=
            unsafe { WaitForSingleObject(h, windows::Win32::System::Threading::INFINITE) }
                == WAIT_OBJECT_0;
        self.signal_waited_for
    }

    /// How many `SyncInterval = 0` swap-chain presents completed on this target.
    #[cfg(any(test, feature = "test-support"))]
    pub fn immediate_presents(&self) -> u64 {
        self.immediate_presents
    }

    /// How many `SyncInterval = 1` swap-chain presents completed on this target.
    #[cfg(any(test, feature = "test-support"))]
    pub fn synced_presents(&self) -> u64 {
        self.synced_presents
    }

    /// Whether the display has taken the last frame presented, from the swap chain's frame
    /// statistics (`IDXGISwapChain::GetFrameStatistics`, for flip-model swap chains): the
    /// last present the display showed is the last one made (`GetLastPresentCount`). Then a
    /// frame presented now is queued behind none, whether or not the frame signal is there.
    /// `None` for an off-screen target, or when Windows cannot say (no frame shown yet, or
    /// the statistics are disjoint), with the two counts when it can, for the log.
    pub fn last_frame_shown(&self) -> Option<(bool, u32, u32)> {
        let w = self.window.as_ref()?;
        let mut stats = DXGI_FRAME_STATISTICS::default();
        // SAFETY: a live swap chain; `stats` is a live local the call fills in.
        unsafe { w.swap.GetFrameStatistics(&mut stats) }.ok()?;
        // SAFETY: a live swap chain; plain query.
        let last = unsafe { w.swap.GetLastPresentCount() }.ok()?;
        Some((stats.PresentCount == last, stats.PresentCount, last))
    }

    /// Which refresh the display was at when Windows last updated the swap chain's frame
    /// statistics, and the last present shown by then (`IDXGISwapChain::GetFrameStatistics`:
    /// `PresentCount`, `SyncRefreshCount`, `SyncQPCTime`). One call that neither blocks nor
    /// waits on the GPU, cheap enough for every frame of a drag. `None` for an off-screen
    /// target, or when Windows cannot say (no frame shown yet, the statistics disjoint, or
    /// all zeros).
    pub fn swap_sample(&self) -> Option<SwapSample> {
        let w = self.window.as_ref()?;
        let mut stats = DXGI_FRAME_STATISTICS::default();
        // SAFETY: a live swap chain; `stats` is a live local the call fills in.
        unsafe { w.swap.GetFrameStatistics(&mut stats) }.ok()?;
        (stats.SyncRefreshCount != 0).then_some(SwapSample {
            present_count: stats.PresentCount,
            present_refresh_count: stats.PresentRefreshCount,
            sync_refresh_count: stats.SyncRefreshCount,
            sync_qpc: stats.SyncQPCTime,
        })
    }

    /// The number of the last present made (`IDXGISwapChain::GetLastPresentCount`), as
    /// [`SwapSample::present_count`] numbers the presents shown. `None` for an off-screen
    /// target, or when Windows cannot say.
    pub fn last_present_count(&self) -> Option<u32> {
        let w = self.window.as_ref()?;
        // SAFETY: a live swap chain; plain query.
        unsafe { w.swap.GetLastPresentCount() }.ok()
    }

    /// When the desktop compositor expects its next frame (`IDCompositionDevice::
    /// GetFrameStatistics`, `nextEstimatedFrameTime`) in `QueryPerformanceCounter` ticks,
    /// for a transparent window target backed by DirectComposition. `None` for non-composed
    /// targets, or when Windows cannot say or reports a different clock rate.
    pub fn compositor_next_frame_qpc(&self, qpc_freq: i64) -> Option<i64> {
        let comp = self.window.as_ref()?.composition.as_ref()?;
        // SAFETY: a live DirectComposition device; fills in the statistics.
        let stats = unsafe { comp.device.GetFrameStatistics() }.ok()?;
        (stats.timeFrequency == qpc_freq && stats.nextEstimatedFrameTime > 0)
            .then_some(stats.nextEstimatedFrameTime)
    }

    /// The pixels last painted, as premultiplied BGRA. For a window, call it before
    /// [`Target::present`]. Fails for a surface, whose pixels cannot be read.
    pub fn read_back(&self) -> Result<Bitmap, WinError> {
        self.pending.map_or(Ok(()), Err)?;
        self.dev.check()?;
        self.readable()?;
        let ctx = &self.res.ctx;
        let alpha = self
            .window
            .as_ref()
            .map_or(D2D1_ALPHA_MODE_PREMULTIPLIED, |w| w.alpha);
        let cpu = new_bitmap(
            ctx,
            self.size,
            D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            alpha,
        )?;
        let row = self.size.w as usize * 4;
        let rows = self.size.h as usize;
        // SAFETY: `cpu` has the target's size; while mapped, `bits` points at `h` rows of
        // `pitch >= w * 4` bytes, read only before `Unmap`.
        let bgra = unsafe {
            cpu.CopyFromBitmap(None, &self.bitmap, None)
                .map_err(win("render: CopyFromBitmap"))?;
            let map = cpu
                .Map(D2D1_MAP_OPTIONS_READ)
                .map_err(win("render: ID2D1Bitmap1::Map"))?;
            let pitch = map.pitch as usize;
            let mapped = MappedRows {
                data: map.bits,
                pitch,
                row,
                rows,
            };
            let bgra = copy_rows(mapped, &|| false).unwrap_or_default();
            cpu.Unmap().map_err(win("render: ID2D1Bitmap1::Unmap"))?;
            bgra
        };
        self.dev.count(false);
        Ok(Bitmap {
            size: self.size,
            bgra,
        })
    }

    /// Has the graphics card copy the pixels last painted (as [`Target::read_back`] gives
    /// them) into a staging texture, and returns without waiting for it:
    /// [`ReadBack::poll`] takes them on a later turn. `keep`, a read-back done with, lends
    /// its staging texture when it fits (same device and size); a copy it had not given
    /// yet is replaced and never comes. For a window, call it before [`Target::present`].
    /// Fails for a surface, as [`Target::read_back`] does.
    pub fn start_read_back(&self, keep: Option<ReadBack>) -> Result<ReadBack, WinError> {
        self.start_read_rect(
            Rect {
                left: 0,
                top: 0,
                right: self.size.w as i32,
                bottom: self.size.h as i32,
            },
            keep,
        )
    }

    /// Like [Self::start_read_back], limited to a rectangle in target pixels.
    /// The result starts with that rectangle's top-left pixel.
    pub(crate) fn start_read_rect(
        &self,
        part: Rect,
        keep: Option<ReadBack>,
    ) -> Result<ReadBack, WinError> {
        if part.is_empty()
            || part.left < 0
            || part.top < 0
            || part.right as u32 > self.size.w
            || part.bottom as u32 > self.size.h
        {
            return Err(WinError::new("render: read-back rectangle", E_INVALIDARG));
        }
        let size = part.size();
        self.pending.map_or(Ok(()), Err)?;
        self.dev.check()?;
        self.readable()?;
        // SAFETY: plain queries on live objects; a target bitmap has a surface (the swap
        // chain's buffer, or the texture Direct2D made for it).
        let src: ID3D11Texture2D = unsafe { self.bitmap.GetSurface() }
            .map_err(win("render: ID2D1Bitmap1::GetSurface"))?
            .cast()
            .map_err(win("render: ID3D11Texture2D"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a live local the call fills in.
        unsafe { src.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            || desc.SampleDesc.Count != 1
            || desc.Width < self.size.w
            || desc.Height < self.size.h
        {
            return Err(WinError::new("render: read-back source", E_INVALIDARG));
        }
        let mut rb = match keep.filter(|k| Rc::ptr_eq(&k.dev, &self.dev) && k.size == size) {
            Some(mut k) => {
                // Its texture is copied into again: a copy of its pixels still on the copy
                // thread stops first, and it is unmapped.
                k.settle();
                k
            }
            None => ReadBack::new(&self.dev, size)?,
        };
        let area = D3D11_BOX {
            left: part.left as u32,
            top: part.top as u32,
            front: 0,
            right: part.right as u32,
            bottom: part.bottom as u32,
            back: 1,
        };
        // SAFETY: both textures are on this device, BGRA8 (checked above); `area` lies
        // inside `src` (checked above) and is the staging texture's size. Painting has
        // ended: Direct2D's EndDraw sent its work to this context first. Flush only sends
        // the queued work to the graphics card.
        unsafe {
            rb.context
                .CopySubresourceRegion(&rb.staging, 0, 0, 0, 0, &src, 0, Some(&area));
            rb.context.Flush();
        }
        rb.pending = true;
        self.dev.count(false);
        Ok(rb)
    }

    /// Fails for a surface: DirectComposition gives its pixels only to paint them.
    fn readable(&self) -> Result<(), WinError> {
        match self.surface {
            Some(_) => Err(WinError::new(
                "render: a surface cannot be read back",
                E_INVALIDARG,
            )),
            None => Ok(()),
        }
    }

    /// What was last painted, as an image to draw in another target's painting (never in
    /// this one's), without copying it.
    pub(crate) fn image(&self) -> Image {
        Image {
            bitmap: self.bitmap.clone(),
            size: self.size,
            dev: Rc::clone(&self.dev),
            tiles: None,
        }
    }

    /// Changes the size (at least 1×1). The content is undefined until painted again.
    pub fn resize(&mut self, size: Size) -> Result<(), WinError> {
        self.dev.check()?;
        let size = at_least_one(size);
        if size == self.size {
            return Ok(());
        }
        let ctx = &self.res.ctx;
        if let Some(s) = &mut self.surface {
            if s.drawing.is_some() {
                return Err(WinError::new(
                    "render: a surface resized while painted",
                    E_INVALIDARG,
                ));
            }
            // A surface keeps its size: a new one, transparent until painted, takes its
            // place from the next commit.
            let clear = if s.opaque {
                D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                }
            } else {
                D2D1_COLOR_F::default()
            };
            let what = "render: the picture's surface";
            let surface = filled_surface(ctx, &s.device, size, clear, s.opaque, what)?;
            // SAFETY: a plain call on live objects of one device.
            unsafe { s.visual.SetContent(&surface) }
                .map_err(win("render: IDCompositionVisual::SetContent"))?;
            s.surface = surface;
            self.size = size;
            return Ok(());
        }
        match &self.window {
            None => {
                let bitmap = new_bitmap(
                    ctx,
                    size,
                    D2D1_BITMAP_OPTIONS_TARGET,
                    D2D1_ALPHA_MODE_PREMULTIPLIED,
                )?;
                // SAFETY: `bitmap` was made by `ctx` for drawing into.
                unsafe { ctx.SetTarget(&bitmap) };
                self.bitmap = bitmap;
            }
            Some(w) => {
                // ResizeBuffers needs every reference to the old buffers released: unset the
                // target and swap our bitmap of buffer 0 for a 1x1 stand-in first.
                // SAFETY: `ctx` and the swap chain are live; nothing refers to the buffers.
                unsafe { ctx.SetTarget(None) };
                self.bitmap = new_bitmap(
                    ctx,
                    Size { w: 1, h: 1 },
                    D2D1_BITMAP_OPTIONS_TARGET,
                    D2D1_ALPHA_MODE_PREMULTIPLIED,
                )?;
                // SAFETY: as above.
                unsafe {
                    w.swap
                        .ResizeBuffers(0, size.w, size.h, DXGI_FORMAT_UNKNOWN, w.flags)
                }
                .map_err(win("render: ResizeBuffers"))?;
                self.bitmap = bind_swap_chain(ctx, &w.swap, w.alpha)?;
            }
        }
        self.size = size;
        Ok(())
    }
}

/// A target's pixels on their way back from the graphics card ([`Target::start_read_back`]).
///
/// [`ReadBack::poll`] takes them once the card has copied them, never waiting, so the
/// thread that paints goes on meanwhile; a large picture is copied out of the mapped
/// staging texture on the copy thread ([`snip_win::copy_off_thread`]), so this thread only
/// maps and unmaps it. It keeps its staging texture, which the next read-back of the same
/// size may reuse. Use it on the thread that renders, like the target. Dropping it, with a
/// copy under way or not, is safe (a copy on the copy thread is stopped and waited for
/// first); after a lost device, polling fails.
pub struct ReadBack {
    dev: Rc<DeviceState>,
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    size: Size,
    /// A copy was started and its pixels were not taken yet.
    pending: bool,
    /// The staging texture is mapped for the copy thread: unmapped once it is done.
    mapped: bool,
    /// The copy thread copying the mapped pixels out.
    copy: Option<CopyJob<Option<Vec<u8>>>>,
    /// Called on the copy thread when its copy is done ([`ReadBack::wake_with`]).
    wake: Option<Wake>,
}

/// From this many bytes on (about 512 x 512 pixels) a read-back is copied out on the copy
/// thread; a smaller one at once, where handing it over would cost a later turn for a copy
/// of a fraction of a millisecond.
pub const OFF_THREAD_MIN: usize = 1 << 20;

/// Rows copied between two looks at whether the copy is still wanted.
const BAND: usize = 64;

impl ReadBack {
    fn new(dev: &Rc<DeviceState>, size: Size) -> Result<ReadBack, WinError> {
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
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        // SAFETY: `desc` is complete and `staging` a live local; plain calls on a live
        // device.
        let context = unsafe {
            dev.d3d
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(win("render: CreateTexture2D (staging)"))?;
            dev.d3d
                .GetImmediateContext()
                .map_err(win("render: GetImmediateContext"))?
        };
        let staging = staging.ok_or(WinError::new("render: CreateTexture2D (staging)", 0))?;
        #[cfg(feature = "test-support")]
        dev.staging.set(dev.staging.get() + 1);
        Ok(ReadBack {
            dev: Rc::clone(dev),
            context,
            staging,
            size,
            pending: false,
            mapped: false,
            copy: None,
            wake: None,
        })
    }

    /// The pixels, as [`Target::read_back`] gives them, once the graphics card has copied
    /// them (and, for a large picture, the copy thread has copied them out), else `None`
    /// (ask again on a later turn). Never waits. Once it has given them, `None` until the
    /// read-back is started again.
    pub fn poll(&mut self) -> Result<Option<Bitmap>, WinError> {
        self.take(false)
    }

    /// [`ReadBack::poll`], waiting for the graphics card when it is not done yet: `None`
    /// only when no copy is under way.
    pub fn wait(&mut self) -> Result<Option<Bitmap>, WinError> {
        self.take(true)
    }

    /// Has `wake` called (on the copy thread) each time the copy thread has copied this
    /// read-back's pixels out, so a thread that waits for messages looks again at once.
    pub fn wake_with(&mut self, wake: Wake) {
        self.wake = Some(wake);
    }

    /// Whether the copy thread is copying the pixels out now.
    pub fn copying(&self) -> bool {
        self.copy.is_some()
    }

    /// [`ReadBack::wait`] or [`ReadBack::poll`], as requested by the flattening.
    pub(crate) fn take(&mut self, wait: bool) -> Result<Option<Bitmap>, WinError> {
        if let Some(mut copy) = self.copy.take() {
            let got = if wait {
                copy.wait().flatten()
            } else {
                match copy.try_take() {
                    Taken::Running => {
                        self.copy = Some(copy);
                        return Ok(None);
                    }
                    Taken::Done(bgra) => bgra,
                    Taken::Lost => None,
                }
            };
            // The copy thread is done with the mapped pixels.
            self.unmap();
            self.dev.check()?;
            let bgra = got.ok_or(WinError::new("render: read-back copy", E_FAIL))?;
            return Ok(Some(Bitmap {
                size: self.size,
                bgra,
            }));
        }
        if !self.pending {
            return Ok(None);
        }
        if let Err(e) = self.dev.check() {
            self.pending = false;
            return Err(e);
        }
        let flags = if wait {
            0
        } else {
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a staging texture with CPU read access on this context, not mapped (each
        // map is undone below, or by `unmap` once the copy thread is done). Without
        // DO_NOT_WAIT, Map waits for the copy.
        let result = unsafe {
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, flags, Some(&mut mapped))
        };
        match result {
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
            Err(e) => {
                if is_loss(e.code().0) {
                    self.dev.mark_lost();
                }
                self.pending = false;
                return Err(win("render: ID3D11DeviceContext::Map")(e));
            }
            Ok(()) => {}
        }
        self.pending = false;
        self.mapped = true;
        let row = self.size.w as usize * 4;
        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < row {
            self.unmap();
            return Err(WinError::new("render: read-back map", E_INVALIDARG));
        }
        let rows = MappedRows {
            data: mapped.pData.cast::<u8>().cast_const(),
            pitch,
            row,
            rows: self.size.h as usize,
        };
        if !wait && row.saturating_mul(rows.rows) >= OFF_THREAD_MIN {
            self.copy = Some(copy_off_thread(
                move |stop: &AtomicBool| {
                    // SAFETY: the texture stays mapped until this job has ended: `take`
                    // unmaps it only once the job's result is in, and `settle` (dropping,
                    // reusing the texture) stops the job and waits for it first.
                    unsafe { copy_rows(rows, &|| stop.load(Ordering::Acquire)) }
                },
                self.wake.clone(),
            ));
            // The job may be done already (it ran here when the copy thread could not).
            return self.take(false);
        }
        // SAFETY: mapped until `unmap` below.
        let bgra = unsafe { copy_rows(rows, &|| false) };
        self.unmap();
        let bgra = bgra.ok_or(WinError::new("render: read-back copy", E_FAIL))?;
        Ok(Some(Bitmap {
            size: self.size,
            bgra,
        }))
    }

    /// For a caller that copies the pixels out itself ([`copy_rows_into`]): the staging
    /// texture mapped, once the graphics card has copied into it, else `None` (ask again;
    /// with `wait`, waits for the card instead). The rows stay valid until
    /// [`ReadBack::unmap_rows`], which the caller calls once nothing reads them any more.
    pub(crate) fn map_rows(&mut self, wait: bool) -> Result<Option<MappedRows>, WinError> {
        if !self.pending || self.mapped || self.copy.is_some() {
            return Ok(None);
        }
        if let Err(e) = self.dev.check() {
            self.pending = false;
            return Err(e);
        }
        let flags = if wait {
            0
        } else {
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a staging texture with CPU read access on this context, not mapped
        // (checked above; undone by `unmap_rows`). Without DO_NOT_WAIT, Map waits.
        let result = unsafe {
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, flags, Some(&mut mapped))
        };
        match result {
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
            Err(e) => {
                if is_loss(e.code().0) {
                    self.dev.mark_lost();
                }
                self.pending = false;
                return Err(win("render: ID3D11DeviceContext::Map")(e));
            }
            Ok(()) => {}
        }
        self.pending = false;
        self.mapped = true;
        let row = self.size.w as usize * 4;
        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < row {
            self.unmap();
            return Err(WinError::new("render: read-back map", E_INVALIDARG));
        }
        Ok(Some(MappedRows {
            data: mapped.pData.cast::<u8>().cast_const(),
            pitch,
            row,
            rows: self.size.h as usize,
        }))
    }

    /// Undoes [`ReadBack::map_rows`]: only once nothing reads its rows any more.
    pub(crate) fn unmap_rows(&mut self) {
        self.unmap();
    }

    /// Unmaps the staging texture if it is mapped. Only once nothing reads it any more.
    fn unmap(&mut self) {
        if std::mem::take(&mut self.mapped) {
            // SAFETY: the texture was mapped by `take`, and the copy thread is done with it
            // (every caller took its result or stopped it first).
            unsafe { self.context.Unmap(&self.staging, 0) };
        }
    }

    /// Stops a copy of the pixels still on the copy thread, waits for it, and unmaps the
    /// texture: its pixels never come.
    fn settle(&mut self) {
        if let Some(copy) = self.copy.take() {
            copy.stop();
        }
        self.unmap();
        self.pending = false;
    }
}

impl Drop for ReadBack {
    fn drop(&mut self) {
        self.settle();
        #[cfg(feature = "test-support")]
        self.dev
            .staging
            .set(self.dev.staging.get().saturating_sub(1));
    }
}

/// The rows of a mapped staging texture, sendable to the copy thread.
#[derive(Clone, Copy)]
pub(crate) struct MappedRows {
    data: *const u8,
    /// Bytes from one row's start to the next's.
    pitch: usize,
    /// Bytes of pixels in a row.
    row: usize,
    rows: usize,
}

// SAFETY: a plain address of memory the mapping keeps valid; reading it from another thread
// is allowed (only Map and Unmap belong to the context's thread). The `ReadBack` that sends
// it keeps the texture mapped until the reading thread is done.
unsafe impl Send for MappedRows {}
// SAFETY: mapped staging rows are read-only while mapped and every worker reads disjoint rows.
unsafe impl Sync for MappedRows {}

/// The pixels of `src` as one block of rows with no gap; `None` once `stop` says so
/// (looked at every [`BAND`] rows).
///
/// # Safety
/// `src` stays mapped until this returns: `rows` rows of `row` bytes, `pitch` apart.
unsafe fn copy_rows(src: MappedRows, stop: &(dyn Fn() -> bool + Sync)) -> Option<Vec<u8>> {
    let row = src.row;
    let rows = src.rows;
    let total = row * rows;
    if total == 0 {
        return Some(Vec::new());
    }
    let copy_band = |dst_band: &mut [u8], y0: usize| {
        // Capture `src` whole (`MappedRows: Sync`) rather than the bare `*const u8`.
        let mapped = &src;
        // Keep the workers copying one row at a time even without padding.
        // Copying a whole band at once slowed opaque editor readback.
        for (dy, dst_row) in dst_band.chunks_exact_mut(mapped.row).enumerate() {
            // SAFETY: while mapped (the caller's promise), `mapped.data` holds `rows` rows
            // `pitch` apart, each at least `row` bytes long.
            let line = unsafe {
                std::slice::from_raw_parts(mapped.data.add((y0 + dy) * mapped.pitch), mapped.row)
            };
            dst_row.copy_from_slice(line);
        }
    };

    if total < OFF_THREAD_MIN || rows <= BAND {
        let mut bgra = Vec::with_capacity(total);
        let mut y = 0;
        while y < rows {
            if stop() {
                return None;
            }
            let band = BAND.min(rows - y);
            if src.pitch == row {
                // SAFETY: while mapped, `src.data` holds `rows` contiguous rows of `row` bytes.
                bgra.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(src.data.add(y * row), band * row)
                });
            } else {
                for y in y..y + band {
                    // SAFETY: while mapped, `src.data` holds `rows` rows `pitch` apart, each
                    // at least `row` bytes long. Copied, not zeroed first.
                    bgra.extend_from_slice(unsafe {
                        std::slice::from_raw_parts(src.data.add(y * src.pitch), row)
                    });
                }
            }
            y += band;
        }
        return Some(bgra);
    }

    // Large capture (>= 1 MiB): `vec![0; total]` obtains demand-zero pages from the OS without
    // touching them, and `snip_win::split` faults and writes bands across worker threads.
    let mut bgra = vec![0u8; total];
    let stopped = AtomicBool::new(false);
    let band_bytes = BAND * row;
    let bands: Vec<std::sync::Mutex<&mut [u8]>> = bgra
        .chunks_mut(band_bytes)
        .map(std::sync::Mutex::new)
        .collect();
    let whole = snip_win::split(bands.len(), &|i| {
        if stopped.load(Ordering::Relaxed) || stop() {
            stopped.store(true, Ordering::Relaxed);
            return;
        }
        if let Ok(mut band) = bands[i].lock() {
            copy_band(&mut band, i * BAND);
        }
    });
    drop(bands);
    if stopped.load(Ordering::Relaxed) {
        return None;
    }
    if !whole {
        // A task panicked and may have left its band unwritten: copy all of it here, as
        // before the copy was split, so the picture is whole or the panic surfaces as it did.
        copy_band(&mut bgra, 0);
    }
    Some(bgra)
}

/// A band to copy out of a painting, or straight from the picture where nothing is drawn.
pub(crate) enum BandRows<'a> {
    Mapped(MappedRows),
    Picture(&'a Bitmap, Rect),
}

/// Copies the rows of `src` into `dst`, one row every `pitch` bytes from its start, shared
/// among [`snip_win::split`]'s threads [`BAND`] rows at a time. False once `stop` says so
/// (looked at every [`BAND`] rows) or when `dst` is too short for the rows; what was written
/// by then stays.
///
/// # Safety
/// A mapped source must stay mapped until this returns. Its `rows` rows must each
/// hold `row` bytes, spaced by the source's pitch, independent of the destination.
pub(crate) unsafe fn copy_rows_into(
    src: BandRows<'_>,
    dst: &mut [u8],
    pitch: usize,
    stop: &(dyn Fn() -> bool + Sync),
) -> bool {
    let (row, rows) = match &src {
        BandRows::Mapped(m) => (m.row, m.rows),
        BandRows::Picture(_, part) => (part.width() as usize * 4, part.height() as usize),
    };
    if rows == 0 {
        return true;
    }
    let need = (rows - 1).saturating_mul(pitch).saturating_add(row);
    let Some(dst) = dst.get_mut(..need) else {
        return false;
    };
    if pitch < row {
        return false;
    }
    let copy_chunk = |chunk: &mut [u8], y0: usize| {
        for k in 0..BAND.min(rows - y0) {
            let y = y0 + k;
            let line = match &src {
                BandRows::Mapped(mapped) => {
                    // SAFETY: while mapped (the caller's promise), `mapped.data` holds `rows` rows
                    // `mapped.pitch` apart, each at least `row` bytes long, and `y < rows`.
                    unsafe { std::slice::from_raw_parts(mapped.data.add(y * mapped.pitch), row) }
                }
                BandRows::Picture(b, part) => {
                    let at = ((part.top as usize + y) * b.size.w as usize + part.left as usize) * 4;
                    &b.bgra[at..at + row]
                }
            };
            let Some(d) = chunk.get_mut(k * pitch..k * pitch + row) else {
                return;
            };
            d.copy_from_slice(line);
        }
    };
    let stopped = AtomicBool::new(false);
    let chunks: Vec<std::sync::Mutex<&mut [u8]>> = dst
        .chunks_mut(BAND * pitch)
        .map(std::sync::Mutex::new)
        .collect();
    let whole = snip_win::split(chunks.len(), &|i| {
        if stopped.load(Ordering::Relaxed) || stop() {
            stopped.store(true, Ordering::Relaxed);
            return;
        }
        if let Ok(mut chunk) = chunks[i].lock() {
            copy_chunk(&mut chunk, i * BAND);
        }
    });
    if stopped.load(Ordering::Relaxed) {
        return false;
    }
    if !whole {
        // A task panicked and may have left its rows unwritten: copy them all here, so the
        // picture is whole or the panic surfaces.
        for (i, chunk) in chunks.into_iter().enumerate() {
            let chunk = chunk
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            copy_chunk(chunk, i * BAND);
        }
    }
    true
}

/// An animation's begin time, `frames_ago` compositor frames before `now` (both in the
/// compositor's time, `freq` ticks a second) at the composition rate `rate` (numerator,
/// denominator, frames a second); `now` when the rate is unknown.
pub(crate) fn begin_time(now: i64, freq: i64, rate: (u32, u32), frames_ago: u32) -> i64 {
    let (num, den) = rate;
    if frames_ago == 0 || num == 0 || freq <= 0 {
        return now;
    }
    now - freq * i64::from(frames_ago) * i64::from(den) / i64::from(num)
}

#[cfg(test)]
mod vignette_tests {
    use super::*;

    #[test]
    fn each_vignette_is_made_once_until_the_renderer_trims() {
        let r = Renderer::new(Backend::Software).unwrap();
        let (center, edge) = (DIM_DARK_CENTER, dim_edge(DIM_DARK_CENTER));
        let first = r.vignette(center, edge);
        assert!(*first == vignette_bitmap(VIGNETTE_SIZE, center, edge, 1));
        assert!(Rc::ptr_eq(&first, &r.vignette(center, edge)));
        let light = r.vignette(0.5, dim_edge(0.5));
        assert!(*light == vignette_bitmap(VIGNETTE_SIZE, 0.5, dim_edge(0.5), 1));
        r.trim_idle(0, false);
        assert!(!Rc::ptr_eq(&first, &r.vignette(center, edge)));
    }
}

#[cfg(test)]
mod software_tests {
    use super::*;

    #[test]
    fn only_a_hardware_fallback_retries_and_only_real_hardware_replaces_it() {
        let mut r = Renderer::new(Backend::Software).unwrap();
        let original = r.dev();
        let requests = Cell::new(0);
        // Keep all the devices off screen. Only the adapter answers change.
        let try_adapter = |r: &Renderer, software: Option<bool>| {
            r.retry_hardware_with(|| {
                requests.set(requests.get() + 1);
                let Some(software) = software else {
                    return Err(lost());
                };
                let mut dev = DeviceState::create(&r.factory, Backend::Software, false)?.0;
                dev.software = software;
                Ok(dev)
            })
        };
        // A picture test requested software on purpose.
        assert!(!try_adapter(&r, Some(false)).unwrap());
        assert_eq!(requests.get(), 0);

        r.requested = Backend::Hardware;
        assert!(try_adapter(&r, None).is_err());
        assert!(!try_adapter(&r, Some(true)).unwrap());
        assert!(Rc::ptr_eq(&original, &r.dev()));
        assert!(!original.is_lost());
        assert_eq!(r.generation(), 0);

        assert!(try_adapter(&r, Some(false)).unwrap());
        assert!(original.is_lost());
        assert!(!r.device_lost());
        assert_eq!(r.backend(), Backend::Hardware);
        assert_eq!(r.generation(), 1);
        assert!(!try_adapter(&r, Some(false)).unwrap());
        assert_eq!(requests.get(), 3);
    }

    /// Blurs are drawn another way on it, also when the device was made elsewhere.
    #[test]
    fn the_software_renderer_is_known_by_its_device() {
        let r = Renderer::new(Backend::Software).unwrap();
        assert!(r.dev().software);
        let same = Renderer::with_device(&r.dev().d3d).unwrap();
        assert!(same.dev().software);
        assert_eq!(same.backend(), Backend::Software);
    }
}

#[cfg(test)]
mod begin_tests {
    #[test]
    fn an_animation_begun_a_frame_ago_starts_one_refresh_back() {
        // 240 frames a second on a 10 MHz clock: one frame is 41 666 ticks.
        assert_eq!(
            super::begin_time(1_000_000, 10_000_000, (240, 1), 1),
            958_334
        );
        assert_eq!(
            super::begin_time(1_000_000, 10_000_000, (240, 1), 0),
            1_000_000
        );
        // An unknown rate leaves the begin at now.
        assert_eq!(
            super::begin_time(1_000_000, 10_000_000, (0, 1), 1),
            1_000_000
        );
    }
}

#[cfg(test)]
mod copy_rows_tests {
    use super::*;

    #[test]
    fn copy_rows_keeps_every_pixel_across_sizes_and_pitches() {
        // Both small (< OFF_THREAD_MIN) and large (>= OFF_THREAD_MIN), tight and padded pitch.
        for &(w, h, pad) in &[
            (13usize, 5usize, 0usize),
            (13, 5, 16),
            (600, 500, 0),
            (600, 500, 64),
        ] {
            let row = w * 4;
            let pitch = row + pad;
            let mut src = vec![0u8; pitch * h];
            for y in 0..h {
                for x in 0..w {
                    let off = y * pitch + x * 4;
                    let a = match (x + y) % 5 {
                        0 => 255,
                        1 => 0,
                        _ => ((x * 17 + y * 31) % 254 + 1) as u8,
                    };
                    src[off..off + 4].copy_from_slice(&[
                        ((x * 7) as u8).min(a.max(5)),
                        ((y * 11) as u8).min(a),
                        ((x ^ y) as u8),
                        a,
                    ]);
                }
            }
            let mut expected = Vec::with_capacity(row * h);
            for y in 0..h {
                expected.extend_from_slice(&src[y * pitch..y * pitch + row]);
            }
            let mapped = MappedRows {
                data: src.as_ptr(),
                pitch,
                row,
                rows: h,
            };
            // SAFETY: `src` is alive for the duration of `copy_rows`.
            let got = unsafe { copy_rows(mapped, &|| false) }.unwrap();
            assert_eq!(got, expected, "w={w} h={h} pad={pad}");
        }
    }
}
