//! A pin's window content (pin to screen): one picture, held once on the graphics card in
//! a DirectComposition surface, zoomed and faded by the compositor.
//!
//! Zoom and opacity are properties of the picture's visual, so changing them paints
//! nothing and allocates nothing: the window grows or shrinks around the same pixels. A
//! static pin costs nothing per frame (no swap chain, no presents, no timers).

use std::cell::Cell;
use std::ffi::c_void;

use snip_geometry::{Size, design::motion};
use snip_win::WinError;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::D2D1_BRUSH_PROPERTIES;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_OPACITY_MODE_MULTIPLY,
    DCompositionCreateDevice, IDCompositionAnimation, IDCompositionDevice, IDCompositionEffect,
    IDCompositionEffectGroup, IDCompositionScaleTransform, IDCompositionTarget,
    IDCompositionVisual, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::Interface;

use crate::easing::{CubicCurve, accelerate_curve};
use crate::renderer::{Renderer, SurfaceLayer, Target, begin_time, is_loss, set_opacity, win};

/// How far a closing pin shrinks, about its centre, as it fades (board: 1 to 0.96).
const CLOSE_SCALE: f32 = 0.96;

/// The DirectComposition objects of one pin window: a root visual, which fades and shrinks
/// as a whole (opacity, the close), over the picture's visual, whose content is the picture
/// and whose transform is the zoom.
///
/// Made ahead for a spare window ([`Renderer::for_pin_window`]); the picture comes with
/// [`Renderer::pin_picture`]. Changes show from [`PinLayer::commit`].
pub struct PinLayer {
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual,
    picture: IDCompositionVisual,
    effect: IDCompositionEffectGroup,
    /// The close's shrink, made on first use.
    shrink: Cell<Option<IDCompositionScaleTransform>>,
    /// The picture's size in pixels, once it has one.
    size: Cell<Size>,
}

impl Renderer {
    /// The DirectComposition objects of the pin window `hwnd` (with
    /// `WS_EX_NOREDIRECTIONBITMAP` and no other target), with no picture yet: made ahead for
    /// a window kept hidden, so a pin's first frame only needs its picture.
    pub fn for_pin_window(&self, hwnd: isize) -> Result<PinLayer, WinError> {
        self.dev().check()?;
        let hwnd = HWND(hwnd as *mut c_void);
        let dxgi: IDXGIDevice = self.dev().d3d.cast().map_err(win("render: IDXGIDevice"))?;
        // SAFETY: plain calls on live objects of one device, on this thread.
        unsafe {
            let device: IDCompositionDevice =
                DCompositionCreateDevice(&dxgi).map_err(win("render: DCompositionCreateDevice"))?;
            let target = device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(win("render: CreateTargetForHwnd"))?;
            let root = device.CreateVisual().map_err(win("render: CreateVisual"))?;
            let picture = device.CreateVisual().map_err(win("render: CreateVisual"))?;
            let effect = device
                .CreateEffectGroup()
                .map_err(win("render: CreateEffectGroup"))?;
            // Opacity applied as the pixels are composed, without an off-screen surface the
            // size of the picture (Windows 8.1 and later; else the same look, at a cost).
            let _ = root
                .cast::<IDCompositionVisual2>()
                .and_then(|v| v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY));
            root.AddVisual(&picture, false, None::<&IDCompositionVisual>)
                .and_then(|()| target.SetRoot(&root))
                .and_then(|()| device.Commit())
                .map_err(win("render: pin setup"))?;
            Ok(PinLayer {
                device,
                _target: target,
                root,
                picture,
                effect,
                shrink: Cell::new(None),
                size: Cell::new(Size::default()),
            })
        }
    }

    /// A target that paints `layer`'s picture, `size` pixels: a new DirectComposition
    /// surface (one buffer), which replaces the picture the layer had. Paint it once
    /// ([`Target::begin`], [`crate::paint_capture`]); its [`Target::present`] commits the
    /// layer, so the picture shows with the changes made to the layer before it. The target
    /// may be dropped after: the layer keeps the surface.
    pub fn pin_picture(&self, layer: &PinLayer, size: Size) -> Result<Target, WinError> {
        self.dev().check()?;
        let size = Size {
            w: size.w.max(1),
            h: size.h.max(1),
        };
        let ctx = self.context()?;
        // SAFETY: plain calls on live objects of one device, on this thread.
        let surface = unsafe {
            let surface = layer
                .device
                .CreateSurface(
                    size.w,
                    size.h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )
                .map_err(win("render: pin CreateSurface"))?;
            layer
                .picture
                .SetContent(&surface)
                .map_err(win("render: pin SetContent"))?;
            surface
        };
        layer.size.set(size);
        self.surface_target(
            ctx,
            size,
            SurfaceLayer {
                device: layer.device.clone(),
                visual: layer.picture.clone(),
                surface,
                drawing: None,
            },
        )
    }
}

impl PinLayer {
    /// The picture's size in pixels; zero before [`Renderer::pin_picture`].
    pub fn picture_size(&self) -> Size {
        self.size.get()
    }

    /// Shows the picture at `zoom` (1.0: one picture pixel per screen pixel), from the
    /// window's top-left corner: each pixel a crisp block above 100 %, smoothed below.
    pub fn set_zoom(&self, zoom: f32) -> Result<(), WinError> {
        let mode = if zoom > 1.0 {
            DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else {
            DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR
        };
        // The type `windows` takes is reached through a struct that holds one (it does not
        // re-export `windows_numerics`).
        let mut m = D2D1_BRUSH_PROPERTIES::default().transform;
        m.M11 = zoom;
        m.M22 = zoom;
        // SAFETY: plain values into live visuals.
        unsafe {
            self.picture
                .SetTransform2(&m)
                .and_then(|()| self.picture.SetBitmapInterpolationMode(mode))
        }
        .map_err(win("render: PinLayer::set_zoom"))
    }

    /// The whole pin shows at `opacity` (0.0 to 1.0).
    pub fn set_opacity(&self, opacity: f32) -> Result<(), WinError> {
        set_opacity(&self.root, &self.effect, opacity).map_err(win("render: PinLayer::set_opacity"))
    }

    /// The close: from `opacity` to nothing and from its size to [`CLOSE_SCALE`] about the
    /// centre of a window of `window` pixels, over [`motion::FAST_MS`] on accelerate, played
    /// by the compositor from the next commit. Nothing needs painting meanwhile.
    pub fn fade_out(&self, window: Size, opacity: f32) -> Result<(), WinError> {
        let seconds = motion::FAST_MS as f64 / 1000.0;
        let unit = accelerate_curve(seconds);
        let fade = unit.lerp(opacity.clamp(0.0, 1.0), 0.0);
        let shrink = unit.lerp(1.0, CLOSE_SCALE);
        let run = || -> windows::core::Result<()> {
            let scale = match self.shrink.take() {
                Some(s) => s,
                // SAFETY: a plain call on a live device.
                None => unsafe { self.device.CreateScaleTransform()? },
            };
            let fade_anim = self.animation(&fade)?;
            let shrink_anim = self.animation(&shrink)?;
            // SAFETY: plain calls on live objects of one device; the animations are copied
            // by the calls that take them.
            unsafe {
                scale.SetCenterX2(window.w as f32 / 2.0)?;
                scale.SetCenterY2(window.h as f32 / 2.0)?;
                scale.SetScaleX(&shrink_anim)?;
                scale.SetScaleY(&shrink_anim)?;
                self.root.SetTransform(&scale)?;
                self.effect.SetOpacity(&fade_anim)?;
                self.root.SetEffect(&self.effect)?;
            }
            self.shrink.set(Some(scale));
            Ok(())
        };
        run().map_err(win("render: PinLayer::fade_out"))
    }

    /// `curve` as a DirectComposition animation starting at the compositor's current time.
    fn animation(&self, curve: &CubicCurve) -> windows::core::Result<IDCompositionAnimation> {
        // SAFETY: plain calls on a live device and the animation it makes.
        unsafe {
            let animation = self.device.CreateAnimation()?;
            if let Ok(stats) = self.device.GetFrameStatistics() {
                let rate = stats.currentCompositionRate;
                let begin = begin_time(
                    stats.currentTime,
                    stats.timeFrequency,
                    (rate.Numerator, rate.Denominator),
                    0,
                );
                let _ = animation.SetAbsoluteBeginTime(begin);
            }
            for p in &curve.pieces {
                animation.AddCubic(p.begin, p.constant, p.linear, p.quadratic, p.cubic)?;
            }
            animation.End(curve.duration, curve.end)?;
            Ok(animation)
        }
    }

    /// Shows every change since the last commit, together, in one compositor frame.
    pub fn commit(&self) -> Result<(), WinError> {
        // SAFETY: a plain call on a live device.
        unsafe { self.device.Commit() }.map_err(|e| {
            if is_loss(e.code().0) {
                WinError::new("render: graphics device lost", e.code().0)
            } else {
                win("render: PinLayer::commit")(e)
            }
        })
    }

    /// Takes the picture away (the window shows nothing from the next commit), giving its
    /// memory back once the compositor lets go of it: for a window kept for reuse.
    pub fn clear(&self) -> Result<(), WinError> {
        self.size.set(Size::default());
        let mut identity = D2D1_BRUSH_PROPERTIES::default().transform;
        identity.M11 = 1.0;
        identity.M22 = 1.0;
        // SAFETY: plain calls on live visuals.
        unsafe {
            self.picture
                .SetContent(None::<&windows::core::IUnknown>)
                .and_then(|()| self.root.SetTransform2(&identity))
                .and_then(|()| self.root.SetEffect(None::<&IDCompositionEffect>))
        }
        .map_err(win("render: PinLayer::clear"))
    }
}
