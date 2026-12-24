//! A pin's window content (pin to screen): one picture, held once on the graphics card in
//! a DirectComposition surface, zoomed and faded by the compositor.
//!
//! Zoom and opacity are properties of the picture's visual, so changing them paints
//! nothing and allocates nothing: the window grows or shrinks around the same pixels. A
//! static pin costs nothing per frame (no swap chain, no presents, no timers).
//!
//! The pin's frame (its shadow, and its accent ring and badge, [`crate::PinChrome`]) lives in
//! the chrome's window, left out of captures, but on this device: the layer gives it the
//! same close and entrance as the picture, in the same commit, and its opacity: the shadow
//! gone on a see-through pin, the ring never under [`RING_FLOOR`] ([`frame_opacities`]).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::time::Instant;

use snip_geometry::{Size, design::motion};
use snip_win::WinError;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::D2D1_BRUSH_PROPERTIES;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCOMPOSITION_OPACITY_MODE_MULTIPLY,
    IDCompositionAnimation, IDCompositionDevice, IDCompositionEffect, IDCompositionEffectGroup,
    IDCompositionScaleTransform, IDCompositionVisual, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::Interface;

use crate::easing::{CubicCurve, accelerate_curve, linear_curve, open_curve};
use crate::pin_chrome::decelerate_curve;
use crate::renderer::{
    Renderer, SurfaceLayer, Target, Targets, begin_time, composition_device, is_loss, set_opacity,
    win,
};

/// How far a closing pin shrinks, about its centre, as it fades (board: 1 to 0.96).
const CLOSE_SCALE: f32 = 0.96;

/// The least opacity of a pin's accent ring (and its badge): a pin made see-through still
/// shows clearly that it is pinned.
pub(crate) const RING_FLOOR: f32 = 0.6;

/// The opacity at which a see-through pin's shadow is gone (board: it fades out between
/// 100 % and 60 %, as it would darken what the pin is compared against).
pub(crate) const SHADOW_GONE: f32 = 0.6;

/// The opacities of a pin's frame at the pin's `opacity`: its shadow at
/// `(opacity - 60 %) / 40 %` (whole on an opaque pin, gone at [`SHADOW_GONE`]); its ring
/// and badge follow the picture down to [`RING_FLOOR`] and no further.
pub(crate) fn frame_opacities(opacity: f32) -> (f32, f32) {
    let opacity = opacity.clamp(0.0, 1.0);
    let shadow = ((opacity - SHADOW_GONE) / (1.0 - SHADOW_GONE)).clamp(0.0, 1.0);
    (shadow, opacity.max(RING_FLOOR))
}

/// The frame's visuals in the chrome's window ([`PinLayer::set_frame`]), each with its own
/// opacity effect: the whole (the close and the entrance), the shadow, the ring and badge.
struct Frame {
    root: (IDCompositionVisual, IDCompositionEffectGroup),
    shadow: (IDCompositionVisual, IDCompositionEffectGroup),
    ring: (IDCompositionVisual, IDCompositionEffectGroup),
    /// The chrome's window's target, last ([`Targets`]).
    _targets: Targets,
}

/// The DirectComposition objects of one pin window: a root visual, which fades and shrinks
/// as a whole (opacity, the close), over the picture's visual, whose content is the picture
/// and whose transform is the zoom.
///
/// Made ahead for a spare window ([`Renderer::for_pin_window`]); the picture comes with
/// [`Renderer::pin_picture`]. Changes show from [`PinLayer::commit`].
pub struct PinLayer {
    pub(crate) device: IDCompositionDevice,
    root: IDCompositionVisual,
    picture: IDCompositionVisual,
    /// The picture's zoom.
    zoom: IDCompositionScaleTransform,
    effect: IDCompositionEffectGroup,
    /// The close's shrink, made on first use.
    shrink: Cell<Option<IDCompositionScaleTransform>>,
    /// The picture's size in pixels, once it has one.
    size: Cell<Size>,
    /// Where the picture's top-left pixel is in the window ([`PinLayer::set_zoom`]): none
    /// while the window is the whole picture, up and left of the window while it shows only
    /// a part of it. The frame's origin is the picture's, so the close shrinks both about the
    /// window's middle.
    offset: Cell<(f32, f32)>,
    /// The opacity set last ([`PinLayer::set_opacity`]), for a frame that comes later.
    opacity: Cell<f32>,
    /// The fade the compositor plays, while one was sent ([`PinLayer::fade_to`]): the next
    /// starts from what it shows.
    fade: Cell<Option<OpacityFade>>,
    /// The frame's visuals in the chrome's window, in the pin's coordinates
    /// ([`PinLayer::set_frame`]).
    frame: RefCell<Option<Frame>>,
    /// The pin window's target, last ([`Targets`]).
    targets: Targets,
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
            let device = composition_device(&dxgi)?;
            let target = device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(win("render: CreateTargetForHwnd"))?;
            let root = device.CreateVisual().map_err(win("render: CreateVisual"))?;
            let picture = device.CreateVisual().map_err(win("render: CreateVisual"))?;
            let effect = device
                .CreateEffectGroup()
                .map_err(win("render: CreateEffectGroup"))?;
            let zoom = device
                .CreateScaleTransform()
                .map_err(win("render: CreateScaleTransform"))?;
            picture
                .SetTransform(&zoom)
                .map_err(win("render: pin setup"))?;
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
                root,
                picture,
                zoom,
                effect,
                shrink: Cell::new(None),
                size: Cell::new(Size::default()),
                offset: Cell::new((0.0, 0.0)),
                opacity: Cell::new(1.0),
                fade: Cell::new(None),
                frame: RefCell::new(None),
                targets: Targets::new(target),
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
                opaque: false,
                drawing: None,
                area: None,
                origin: None,
                trim: None,
                #[cfg(any(test, feature = "test-support"))]
                commit_tracker: None,
                _targets: layer.targets.clone(),
            },
        )
    }
}

/// Compositor frame statistics from a pin's DirectComposition device
/// (`IDCompositionDevice::GetFrameStatistics`), in `QueryPerformanceCounter` ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinCompositorStats {
    /// Current compositor timestamp (`currentTime`).
    pub current_qpc: i64,
    /// Estimated next compositor frame timestamp (`nextEstimatedFrameTime`).
    pub next_qpc: i64,
    /// Numerator of `currentCompositionRate`.
    pub rate_num: u32,
    /// Denominator of `currentCompositionRate`.
    pub rate_den: u32,
}

impl PinLayer {
    /// Compositor frame statistics from this pin's DirectComposition device, when its
    /// clock frequency matches `qpc_freq`. Used only by opt-in presentation tracing.
    pub fn compositor_frame_stats(&self, qpc_freq: i64) -> Option<PinCompositorStats> {
        // SAFETY: plain query on a live DirectComposition device.
        let stats = unsafe { self.device.GetFrameStatistics() }.ok()?;
        (stats.timeFrequency == qpc_freq && stats.timeFrequency > 0).then_some(PinCompositorStats {
            current_qpc: stats.currentTime,
            next_qpc: stats.nextEstimatedFrameTime,
            rate_num: stats.currentCompositionRate.Numerator,
            rate_den: stats.currentCompositionRate.Denominator,
        })
    }

    /// The picture's size in pixels; zero before [`Renderer::pin_picture`].
    pub fn picture_size(&self) -> Size {
        self.size.get()
    }

    /// Shows the picture at `zoom` (1.0: one picture pixel per screen pixel), its top-left
    /// pixel at `offset` in the window (the window's top-left corner while the window is the
    /// whole picture; up and left of it while the window shows only a part,
    /// [`snip_geometry::pin_windows`]): each pixel a crisp block above 100 %, smoothed below.
    /// The same few properties whatever the zoom: nothing is painted.
    pub fn set_zoom(&self, zoom: f32, offset: snip_geometry::Point) -> Result<(), WinError> {
        let (x, y) = (offset.x as f32, offset.y as f32);
        self.offset.set((x, y));
        let mode = if zoom > 1.0 {
            DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        } else {
            DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR
        };
        // SAFETY: plain values into live objects.
        unsafe {
            self.zoom
                .SetScaleX2(zoom)
                .and_then(|()| self.zoom.SetScaleY2(zoom))
                .and_then(|()| self.picture.SetOffsetX2(x))
                .and_then(|()| self.picture.SetOffsetY2(y))
                .and_then(|()| self.picture.SetBitmapInterpolationMode(mode))
        }
        .map_err(win("render: PinLayer::set_zoom"))
    }

    /// The whole pin shows at `opacity` (0.0 to 1.0), its frame with it: its shadow fading
    /// out on a see-through pin, its ring at no less than [`RING_FLOOR`] ([`frame_opacities`]).
    pub fn set_opacity(&self, opacity: f32) -> Result<(), WinError> {
        self.opacity.set(opacity);
        self.fade.set(None);
        set_opacity(&self.root, &self.effect, opacity)
            .and_then(|()| match self.frame.borrow().as_ref() {
                Some(frame) => frame_set_opacity(frame, opacity),
                None => Ok(()),
            })
            .map_err(win("render: PinLayer::set_opacity"))
    }

    /// Windows' "Animation effects" turned off while an opacity fade plays: the pin is at
    /// the opacity chosen from the next commit.
    pub fn settle(&self) -> Result<(), WinError> {
        if self.fade.get().is_some() {
            self.set_opacity(self.opacity.get())?;
        }
        Ok(())
    }

    /// The whole pin goes to `to` opacity over [`motion::FASTER_MS`] on decelerate, its
    /// frame with it ([`PinLayer::set_opacity`]), played by the compositor from the next
    /// commit: from what it shows, so a step taken while the last one fades goes on from
    /// there instead of jumping to that step's end first.
    pub fn fade_to(&self, to: f32) -> Result<(), WinError> {
        let fade = OpacityFade::from_shown(self.fade.get(), self.opacity.get(), to, Instant::now());
        self.opacity.set(to);
        self.fade.set(Some(fade));
        let (from, (sa, ra)) = (fade.from, fade.frame_from);
        let unit = fade_curve();
        let play = |visual: &IDCompositionVisual,
                    effect: &IDCompositionEffectGroup,
                    a: f32,
                    b: f32|
         -> windows::core::Result<()> {
            let animation = lerp_animation(&self.device, unit, a, b)?;
            // SAFETY: plain calls on live objects of one device; the animation is copied.
            unsafe {
                effect.SetOpacity(&animation)?;
                visual.SetEffect(effect)
            }
        };
        let run = || -> windows::core::Result<()> {
            play(&self.root, &self.effect, from, to)?;
            if let Some(frame) = self.frame.borrow().as_ref() {
                let (sb, rb) = frame_opacities(to);
                play(&frame.shadow.0, &frame.shadow.1, sa, sb)?;
                play(&frame.ring.0, &frame.ring.1, ra, rb)?;
            }
            Ok(())
        };
        run().map_err(win("render: PinLayer::fade_to"))
    }

    /// Has the frame (`root`, on this device, its origin on the picture's top-left pixel,
    /// over `shadow`, its shadow, and `ring`, its accent ring and badge) show and leave with
    /// the picture: its close and entrance, and its opacity ([`frame_opacities`]), from now
    /// on.
    pub(crate) fn set_frame(
        &self,
        root: &IDCompositionVisual,
        shadow: &IDCompositionVisual,
        ring: &IDCompositionVisual,
        targets: &Targets,
    ) -> Result<(), WinError> {
        // SAFETY: plain calls on a live device.
        let effect = || unsafe { self.device.CreateEffectGroup() };
        let made = (|| Ok::<_, windows::core::Error>((effect()?, effect()?, effect()?)))()
            .map_err(win("render: PinLayer::set_frame"))?;
        // The frame keeps the layer opacity mode, not the picture's multiply: its parts
        // overlap (the ring over the badge's depth, the glow and lift round it, the shadows
        // under), and multiply would let what lies under show through a see-through pin's
        // ring and through the whole frame as it fades.
        let frame = Frame {
            root: (root.clone(), made.0),
            shadow: (shadow.clone(), made.1),
            ring: (ring.clone(), made.2),
            _targets: targets.clone(),
        };
        set_opacity(&frame.root.0, &frame.root.1, 1.0)
            .and_then(|()| frame_set_opacity(&frame, self.opacity.get()))
            .map_err(win("render: PinLayer::set_frame"))?;
        self.frame.replace(Some(frame));
        Ok(())
    }

    /// The close: from `opacity` to nothing and from its size to [`CLOSE_SCALE`] about the
    /// centre of a window of `window` pixels ([`close_curves`]: the opacity evenly over
    /// [`motion::MOVING_FADE_MS`], the shrink over [`motion::FAST_MS`]), played by the compositor from the next
    /// commit. Nothing needs painting meanwhile. A pin hidden with the others leaves the same
    /// way.
    pub fn fade_out(&self, window: Size, opacity: f32) -> Result<(), WinError> {
        let (fade, shrink) = close_curves();
        self.play_whole(
            window,
            (&fade, &shrink),
            (opacity.clamp(0.0, 1.0), 0.0),
            (1.0, CLOSE_SCALE),
        )
        .map_err(win("render: PinLayer::fade_out"))
    }

    /// A hidden pin coming back: [`PinLayer::fade_out`] backwards, from nothing to
    /// `opacity`, evenly over [`motion::MOVING_FADE_MS`], and from [`CLOSE_SCALE`] to its
    /// size over [`motion::FAST_MS`] on decelerate (the appear curve), from the next commit.
    pub fn fade_in(&self, window: Size, opacity: f32) -> Result<(), WinError> {
        let fade = linear_curve(motion::MOVING_FADE_MS as f64 / 1000.0);
        let grow = decelerate_curve(motion::FAST_MS as f64 / 1000.0);
        self.play_whole(
            window,
            (&fade, &grow),
            (0.0, opacity.clamp(0.0, 1.0)),
            (CLOSE_SCALE, 1.0),
        )
        .map_err(win("render: PinLayer::fade_in"))
    }

    /// A hidden pin back at once, at `opacity`, its whole and its frame's at full size
    /// (animations off).
    pub fn unfade(&self, opacity: f32) -> Result<(), WinError> {
        let run = || -> windows::core::Result<()> {
            // SAFETY: plain calls on live objects of one device.
            unsafe {
                if let Some(scale) = self.shrink.take() {
                    scale.SetScaleX2(1.0)?;
                    scale.SetScaleY2(1.0)?;
                    self.shrink.set(Some(scale));
                }
                if let Some(Frame {
                    root: (visual, effect),
                    ..
                }) = self.frame.borrow().as_ref()
                {
                    let identity = self.device.CreateScaleTransform()?;
                    visual.SetTransform(&identity)?;
                    effect.SetOpacity2(1.0)?;
                    visual.SetEffect(effect)?;
                }
            }
            Ok(())
        };
        run().map_err(win("render: PinLayer::unfade"))?;
        self.set_opacity(opacity)
    }

    /// The whole pin (the picture's root and the frame's) from `opacity.0` to `opacity.1`
    /// (the frame's whole from nothing or to nothing alongside, its parts keeping their own
    /// opacities under it) along `units.0` (0 to 1), and from `scale.0` to `scale.1` about
    /// the centre of a window of `window` pixels along `units.1`.
    fn play_whole(
        &self,
        window: Size,
        units: (&CubicCurve, &CubicCurve),
        opacity: (f32, f32),
        scale: (f32, f32),
    ) -> windows::core::Result<()> {
        // This fade takes the place of a step's ([`PinLayer::fade_to`]): [`PinLayer::settle`]
        // must not bring a pin that goes back at that step's end.
        self.fade.set(None);
        let (unit, scale_unit) = units;
        let fade = unit.lerp(opacity.0, opacity.1);
        // The frame's whole goes from or to 1: its parts keep their own opacities under it.
        let frame_fade = if opacity.1 >= opacity.0 {
            unit.lerp(0.0, 1.0)
        } else {
            unit.lerp(1.0, 0.0)
        };
        let shrink = scale_unit.lerp(scale.0, scale.1);
        let transform = match self.shrink.take() {
            Some(s) => s,
            // SAFETY: a plain call on a live device.
            None => unsafe { self.device.CreateScaleTransform()? },
        };
        let fade_anim = compositor_animation(&self.device, &fade)?;
        let frame_fade_anim = compositor_animation(&self.device, &frame_fade)?;
        let shrink_anim = compositor_animation(&self.device, &shrink)?;
        // SAFETY: plain calls on live objects of one device; the animations are copied by
        // the calls that take them.
        unsafe {
            transform.SetCenterX2(window.w as f32 / 2.0)?;
            transform.SetCenterY2(window.h as f32 / 2.0)?;
            transform.SetScaleX(&shrink_anim)?;
            transform.SetScaleY(&shrink_anim)?;
            self.root.SetTransform(&transform)?;
            self.effect.SetOpacity(&fade_anim)?;
            self.root.SetEffect(&self.effect)?;
            // The frame: the same curves about the same centre (its origin is the
            // picture's, the window's own less the picture's offset), on a transform of its
            // own.
            if let Some(Frame {
                root: (visual, effect),
                ..
            }) = self.frame.borrow().as_ref()
            {
                let (dx, dy) = self.offset.get();
                let frame = self.device.CreateScaleTransform()?;
                frame.SetCenterX2(window.w as f32 / 2.0 - dx)?;
                frame.SetCenterY2(window.h as f32 / 2.0 - dy)?;
                frame.SetScaleX(&shrink_anim)?;
                frame.SetScaleY(&shrink_anim)?;
                visual.SetTransform(&frame)?;
                effect.SetOpacity(&frame_fade_anim)?;
                visual.SetEffect(effect)?;
            }
        }
        self.shrink.set(Some(transform));
        Ok(())
    }

    /// The entrance of a pin made from a picture shown elsewhere (the editor's): from
    /// `from` (in the window's pixels) to the whole window of `window` pixels, over
    /// [`motion::NORMAL_MS`] on the open curve, fading in over the first
    /// [`motion::FASTER_MS`]; played by the compositor from the next commit.
    pub fn grow_from(&self, from: snip_geometry::Rect, window: Size) -> Result<(), WinError> {
        let seconds = motion::NORMAL_MS as f64 / 1000.0;
        let unit = open_curve(seconds);
        let sx = (from.width() as f32 / window.w.max(1) as f32).max(0.01);
        let sy = (from.height() as f32 / window.h.max(1) as f32).max(0.01);
        let fade_s = motion::FASTER_MS as f64 / 1000.0;
        let fade = CubicCurve {
            pieces: vec![crate::easing::CubicPiece {
                begin: 0.0,
                constant: 0.0,
                linear: (1.0 / fade_s) as f32,
                quadratic: 0.0,
                cubic: 0.0,
            }],
            duration: fade_s,
            end: 1.0,
        };
        let run = || -> windows::core::Result<()> {
            let x = compositor_animation(&self.device, &unit.lerp(from.left as f32, 0.0))?;
            let y = compositor_animation(&self.device, &unit.lerp(from.top as f32, 0.0))?;
            let scale_x = compositor_animation(&self.device, &unit.lerp(sx, 1.0))?;
            let scale_y = compositor_animation(&self.device, &unit.lerp(sy, 1.0))?;
            let fade = compositor_animation(&self.device, &fade)?;
            // SAFETY: plain calls on live objects of one device; the animations are copied
            // by the calls that take them.
            unsafe {
                let frame = self.frame.borrow();
                let frame = frame.as_ref();
                let wholes = std::iter::once((&self.root, &self.effect))
                    .chain(frame.map(|f| (&f.root.0, &f.root.1)));
                for (visual, effect) in wholes {
                    let scale = self.device.CreateScaleTransform()?;
                    scale.SetScaleX(&scale_x)?;
                    scale.SetScaleY(&scale_y)?;
                    visual.SetTransform(&scale)?;
                    visual.SetOffsetX(&x)?;
                    visual.SetOffsetY(&y)?;
                    effect.SetOpacity(&fade)?;
                    visual.SetEffect(effect)?;
                }
            }
            Ok(())
        };
        run().map_err(win("render: PinLayer::grow_from"))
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
        self.offset.set((0.0, 0.0));
        self.opacity.set(1.0);
        let mut identity = D2D1_BRUSH_PROPERTIES::default().transform;
        identity.M11 = 1.0;
        identity.M22 = 1.0;
        let frame = self.frame.borrow();
        let reset = |visual: &IDCompositionVisual| {
            // SAFETY: plain calls on a live visual.
            unsafe {
                visual
                    .SetTransform2(&identity)
                    .and_then(|()| visual.SetOffsetX2(0.0))
                    .and_then(|()| visual.SetOffsetY2(0.0))
                    .and_then(|()| visual.SetEffect(None::<&IDCompositionEffect>))
            }
        };
        // SAFETY: a plain call on a live visual.
        unsafe { self.picture.SetContent(None::<&windows::core::IUnknown>) }
            .and_then(|()| reset(&self.root))
            .and_then(|()| frame.as_ref().map_or(Ok(()), |f| reset(&f.root.0)))
            .map_err(win("render: PinLayer::clear"))
    }
}

/// The frame's shadow and its ring at the pin's `opacity` ([`frame_opacities`]).
fn frame_set_opacity(frame: &Frame, opacity: f32) -> windows::core::Result<()> {
    let (shadow, ring) = frame_opacities(opacity);
    set_opacity(&frame.shadow.0, &frame.shadow.1, shadow)
        .and_then(|()| set_opacity(&frame.ring.0, &frame.ring.1, ring))
}

/// One opacity fade of the whole pin ([`PinLayer::fade_to`]): from the pin's and its
/// frame's opacities to `to`, from `since`, on [`fade_curve`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct OpacityFade {
    from: f32,
    /// The frame's shadow and ring opacities at the start ([`frame_opacities`] of where
    /// the fade before had taken them, which `from`'s own may differ from).
    frame_from: (f32, f32),
    to: f32,
    since: Instant,
}

impl OpacityFade {
    /// A fade to `to` at `now`, from what `last` (if one was sent) shows then, else from
    /// `rest`, the opacity the pin is held at.
    pub(crate) fn from_shown(
        last: Option<OpacityFade>,
        rest: f32,
        to: f32,
        now: Instant,
    ) -> OpacityFade {
        let (from, frame_from) = match last {
            Some(f) => (f.at(now), f.frame_at(now)),
            None => (rest, frame_opacities(rest)),
        };
        OpacityFade {
            from,
            frame_from,
            to,
            since: now,
        }
    }

    fn progress(&self, now: Instant) -> f32 {
        let curve = fade_curve();
        let t = now.saturating_duration_since(self.since).as_secs_f64();
        if t >= curve.duration {
            1.0
        } else {
            curve.at(t)
        }
    }

    /// The pin's opacity at `now`.
    pub(crate) fn at(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * self.progress(now)
    }

    /// The frame's shadow and ring opacities at `now`.
    pub(crate) fn frame_at(&self, now: Instant) -> (f32, f32) {
        let k = self.progress(now);
        let (sb, rb) = frame_opacities(self.to);
        let (sa, ra) = self.frame_from;
        (sa + (sb - sa) * k, ra + (rb - ra) * k)
    }
}

/// The unit curve every opacity fade plays ([`motion::FASTER_MS`] on decelerate), made once.
fn fade_curve() -> &'static CubicCurve {
    static CURVE: std::sync::OnceLock<CubicCurve> = std::sync::OnceLock::new();
    CURVE.get_or_init(|| decelerate_curve(motion::FASTER_MS as f64 / 1000.0))
}

/// The close's curves, each 0 to 1: the opacity evenly over [`motion::MOVING_FADE_MS`], the
/// shrink on accelerate over [`motion::FAST_MS`] (the rule of `controls/motion.rs`: an
/// opacity leaves evenly, only what moves or shrinks leaves on accelerate).
fn close_curves() -> (CubicCurve, CubicCurve) {
    let fade = motion::MOVING_FADE_MS as f64 / 1000.0;
    let shrink = motion::FAST_MS as f64 / 1000.0;
    (linear_curve(fade), accelerate_curve(shrink))
}

/// `unit` (0 to 1) mapped onto `from` to `to` ([`CubicCurve::lerp`]) as a DirectComposition
/// animation of `device` starting at the compositor's current time, without making the
/// mapped curve.
pub(crate) fn lerp_animation(
    device: &IDCompositionDevice,
    unit: &CubicCurve,
    from: f32,
    to: f32,
) -> windows::core::Result<IDCompositionAnimation> {
    let delta = to - from;
    // SAFETY: plain calls on a live device and the animation it makes.
    unsafe {
        let animation = device.CreateAnimation()?;
        if let Ok(stats) = device.GetFrameStatistics() {
            let rate = stats.currentCompositionRate;
            let begin = begin_time(
                stats.currentTime,
                stats.timeFrequency,
                (rate.Numerator, rate.Denominator),
                0,
            );
            let _ = animation.SetAbsoluteBeginTime(begin);
        }
        for p in &unit.pieces {
            animation.AddCubic(
                p.begin,
                from + delta * p.constant,
                delta * p.linear,
                delta * p.quadratic,
                delta * p.cubic,
            )?;
        }
        // A unit curve ends at `to` exactly, as [`CubicCurve::lerp`] has it.
        let end = if unit.end == 1.0 {
            to
        } else {
            from + delta * unit.end
        };
        animation.End(unit.duration, end)?;
        Ok(animation)
    }
}

/// `curve` as a DirectComposition animation of `device` starting at the compositor's
/// current time.
pub(crate) fn compositor_animation(
    device: &IDCompositionDevice,
    curve: &CubicCurve,
) -> windows::core::Result<IDCompositionAnimation> {
    // SAFETY: plain calls on a live device and the animation it makes.
    unsafe {
        let animation = device.CreateAnimation()?;
        if let Ok(stats) = device.GetFrameStatistics() {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Opacity steps taken faster than they fade go on from what shows, the pin and its
    /// frame alike, frame by frame at 60 and 240 Hz: 100 % to 60 %, then 80 % 20 ms later,
    /// starts from where the first fade had got, not from 60 %; each settles on the value
    /// chosen.
    #[test]
    fn a_pin_s_opacity_steps_go_on_from_what_shows() {
        let t0 = Instant::now();
        for hz in [60u64, 240] {
            let frame = std::time::Duration::from_nanos(1_000_000_000 / hz);
            let first = OpacityFade::from_shown(None, 1.0, 0.6, t0);
            let turn = t0 + std::time::Duration::from_millis(20);
            let shown = first.at(turn);
            let frame_shown = first.frame_at(turn);
            assert!(shown < 1.0 && shown > 0.6, "{shown}");
            let second = OpacityFade::from_shown(Some(first), 0.6, 0.8, turn);
            assert!(
                (second.at(turn) - shown).abs() < 1e-5,
                "{hz} Hz: jumps to {}",
                second.at(turn)
            );
            let f = second.frame_at(turn);
            assert!((f.0 - frame_shown.0).abs() < 1e-5 && (f.1 - frame_shown.1).abs() < 1e-5);
            let mut last = second.at(turn);
            for n in 1..=hz as u32 / 8 {
                let a = second.at(turn + frame * n);
                assert!(
                    (a - last).abs() <= 0.21 && a <= 0.8 + 1e-6,
                    "{hz} Hz {n}: {last} {a}"
                );
                last = a;
            }
            let end = turn + std::time::Duration::from_millis(motion::FASTER_MS);
            assert_eq!(second.at(end), 0.8);
            assert_eq!(second.frame_at(end), frame_opacities(0.8));
        }
    }

    /// A see-through pin keeps its ring clearly shown; its shadow fades out between 100 %
    /// and 60 % (board: `(opacity - 60 %) / 40 %`) and stays gone below.
    #[test]
    fn a_see_through_pin_loses_its_shadow_and_keeps_its_ring() {
        let near = |(a, b): (f32, f32), (x, y): (f32, f32)| {
            assert!((a - x).abs() < 1e-5 && (b - y).abs() < 1e-5, "{a}, {b}");
        };
        near(frame_opacities(1.0), (1.0, 1.0));
        near(frame_opacities(0.9), (0.75, 0.9));
        near(frame_opacities(0.8), (0.5, 0.8));
        near(frame_opacities(0.6), (0.0, 0.6));
        near(frame_opacities(0.2), (0.0, RING_FLOOR));
        near(frame_opacities(0.0), (0.0, RING_FLOOR));
    }

    /// A closing or hidden pin fades evenly over 83 ms (half gone halfway) while it shrinks
    /// on accelerate over 167 (barely begun by then), frame by frame at 60 and 240 Hz.
    #[test]
    fn a_closing_pin_fades_evenly_and_shrinks_on_accelerate() {
        let (fade, shrink) = close_curves();
        assert_eq!((fade.duration, shrink.duration), (0.083, 0.167));
        for hz in [60.0, 240.0] {
            for n in 0..=(0.083 * hz) as u32 {
                let t = f64::from(n) / hz;
                assert!(
                    (f64::from(fade.at(t)) - t / 0.083).abs() < 0.01,
                    "{hz} Hz {n}"
                );
            }
        }
        assert!(shrink.at(0.083) < 0.2, "{}", shrink.at(0.083));
        assert_eq!(
            (fade.at(fade.duration), shrink.at(shrink.duration)),
            (1.0, 1.0)
        );
    }

    /// A pin that closes, is hidden or comes back is not put at the end of an opacity step
    /// taken before when "Animation effects" go off meanwhile ([`PinLayer::settle`]): it
    /// would show again for the rest of its close.
    #[test]
    fn effects_off_leaves_a_closing_pin_to_its_close() {
        let renderer = Renderer::new(crate::Backend::Software).unwrap();
        let hwnd = crate::pin_chrome::tests::hidden_window();
        let layer = renderer.for_pin_window(hwnd).unwrap();
        let size = Size { w: 100, h: 100 };
        for close in [true, false] {
            layer.fade_to(0.5).unwrap();
            assert!(layer.fade.get().is_some(), "the step settles");
            if close {
                layer.fade_out(size, 0.5).unwrap();
            } else {
                layer.fade_in(size, 0.5).unwrap();
            }
            assert!(layer.fade.get().is_none(), "close: {close}");
        }
    }
}
