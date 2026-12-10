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

use snip_geometry::{Size, design::motion, pin_size};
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

use crate::easing::{CubicCurve, accelerate_curve, open_curve};
use crate::pin_chrome::{PinChrome, decelerate_curve};
use crate::renderer::{Renderer, SurfaceLayer, Target, begin_time, is_loss, set_opacity, win};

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
}

/// The DirectComposition objects of one pin window: a root visual, which fades and shrinks
/// as a whole (opacity, the close), over the picture's visual, whose content is the picture
/// and whose transform is the zoom.
///
/// Made ahead for a spare window ([`Renderer::for_pin_window`]); the picture comes with
/// [`Renderer::pin_picture`]. Changes show from [`PinLayer::commit`].
pub struct PinLayer {
    pub(crate) device: IDCompositionDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual,
    picture: IDCompositionVisual,
    /// The picture's zoom: set in place, or played as the zoom glides.
    zoom: IDCompositionScaleTransform,
    effect: IDCompositionEffectGroup,
    /// The close's shrink, made on first use.
    shrink: Cell<Option<IDCompositionScaleTransform>>,
    /// The picture's size in pixels, once it has one.
    size: Cell<Size>,
    /// The opacity set last ([`PinLayer::set_opacity`]), for a frame that comes later.
    opacity: Cell<f32>,
    /// The frame's visuals in the chrome's window, in the pin's coordinates
    /// ([`PinLayer::set_frame`]).
    frame: RefCell<Option<Frame>>,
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
                _target: target,
                root,
                picture,
                zoom,
                effect,
                shrink: Cell::new(None),
                size: Cell::new(Size::default()),
                opacity: Cell::new(1.0),
                frame: RefCell::new(None),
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
        // SAFETY: plain values into live objects; a static value ends a glide's animation.
        unsafe {
            self.zoom
                .SetScaleX2(zoom)
                .and_then(|()| self.zoom.SetScaleY2(zoom))
                .and_then(|()| self.picture.SetOffsetX2(0.0))
                .and_then(|()| self.picture.SetOffsetY2(0.0))
                .and_then(|()| self.picture.SetBitmapInterpolationMode(mode))
        }
        .map_err(win("render: PinLayer::set_zoom"))
    }

    /// The zoom glides to the one set last ([`PinLayer::set_zoom`], called first, with the
    /// window already placed for the glide): from `from_zoom` with the picture's top-left
    /// pixel at `from_offset` in the window, to its place at `shift` in the window (not 0
    /// while the window is held larger than the pin, so a picture shrinking is never cut),
    /// over [`motion::FASTER_MS`] on decelerate, its frame in `chrome` (laid out for the new
    /// size first, and shifted as the picture) following its edges all the way. Played by
    /// the compositor from the next commit; nothing is painted.
    pub fn glide(
        &self,
        chrome: Option<&PinChrome>,
        from_zoom: f32,
        to_zoom: f32,
        from_offset: (f32, f32),
        shift: (f32, f32),
    ) -> Result<(), WinError> {
        let unit = glide_curve();
        // The frame's origin is the picture's place, `shift` into the chrome's.
        let frame_from = (from_offset.0 - shift.0, from_offset.1 - shift.1);
        let run = || -> windows::core::Result<()> {
            let scale = lerp_animation(&self.device, unit, from_zoom, to_zoom)?;
            let x = lerp_animation(&self.device, unit, from_offset.0, shift.0)?;
            let y = lerp_animation(&self.device, unit, from_offset.1, shift.1)?;
            let fx = lerp_animation(&self.device, unit, frame_from.0, 0.0)?;
            let fy = lerp_animation(&self.device, unit, frame_from.1, 0.0)?;
            // SAFETY: plain calls on live objects of one device; the animations are copied
            // by the calls that take them.
            unsafe {
                self.zoom.SetScaleX(&scale)?;
                self.zoom.SetScaleY(&scale)?;
                self.picture.SetOffsetX(&x)?;
                self.picture.SetOffsetY(&y)?;
                if let Some(frame) = self.frame.borrow().as_ref() {
                    frame.root.0.SetOffsetX(&fx)?;
                    frame.root.0.SetOffsetY(&fy)?;
                }
            }
            Ok(())
        };
        run().map_err(win("render: PinLayer::glide"))?;
        match chrome {
            Some(c) => c
                .set_shift(shift)
                .and_then(|()| c.glide(pin_size(self.size.get(), from_zoom), frame_from, unit)),
            None => Ok(()),
        }
    }

    /// The window is no longer held larger than the pin (it has its own size again): the
    /// picture and its frame, in `chrome`, sit at the window's corner from the next commit.
    pub fn unshift(&self, chrome: Option<&PinChrome>) -> Result<(), WinError> {
        // SAFETY: plain values into live visuals; static values end the glide's offsets.
        unsafe {
            self.picture
                .SetOffsetX2(0.0)
                .and_then(|()| self.picture.SetOffsetY2(0.0))
                .and_then(|()| match self.frame.borrow().as_ref() {
                    Some(frame) => frame
                        .root
                        .0
                        .SetOffsetX2(0.0)
                        .and_then(|()| frame.root.0.SetOffsetY2(0.0)),
                    None => Ok(()),
                })
        }
        .map_err(win("render: PinLayer::unshift"))?;
        match chrome {
            Some(c) => c.set_shift((0.0, 0.0)),
            None => Ok(()),
        }
    }

    /// The whole pin shows at `opacity` (0.0 to 1.0), its frame with it: its shadow fading
    /// out on a see-through pin, its ring at no less than [`RING_FLOOR`] ([`frame_opacities`]).
    pub fn set_opacity(&self, opacity: f32) -> Result<(), WinError> {
        self.opacity.set(opacity);
        set_opacity(&self.root, &self.effect, opacity)
            .and_then(|()| match self.frame.borrow().as_ref() {
                Some(frame) => frame_set_opacity(frame, opacity),
                None => Ok(()),
            })
            .map_err(win("render: PinLayer::set_opacity"))
    }

    /// The whole pin goes from `from` to `to` opacity over [`motion::FASTER_MS`] on
    /// decelerate, its frame with it ([`PinLayer::set_opacity`]), played by the compositor
    /// from the next commit.
    pub fn fade_to(&self, from: f32, to: f32) -> Result<(), WinError> {
        self.opacity.set(to);
        let unit = glide_curve();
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
                let ((sa, ra), (sb, rb)) = (frame_opacities(from), frame_opacities(to));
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
    ) -> Result<(), WinError> {
        // SAFETY: plain calls on a live device.
        let effect = || unsafe { self.device.CreateEffectGroup() };
        let made = (|| Ok::<_, windows::core::Error>((effect()?, effect()?, effect()?)))()
            .map_err(win("render: PinLayer::set_frame"))?;
        // Each opacity multiplies the content under it without an off-screen surface, as
        // the picture's does (the children take the mode).
        let _ = root
            .cast::<IDCompositionVisual2>()
            // SAFETY: a plain call on a live visual.
            .and_then(|v| unsafe { v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY) });
        let frame = Frame {
            root: (root.clone(), made.0),
            shadow: (shadow.clone(), made.1),
            ring: (ring.clone(), made.2),
        };
        set_opacity(&frame.root.0, &frame.root.1, 1.0)
            .and_then(|()| frame_set_opacity(&frame, self.opacity.get()))
            .map_err(win("render: PinLayer::set_frame"))?;
        self.frame.replace(Some(frame));
        Ok(())
    }

    /// The close: from `opacity` to nothing and from its size to [`CLOSE_SCALE`] about the
    /// centre of a window of `window` pixels, over [`motion::FAST_MS`] on accelerate, played
    /// by the compositor from the next commit. Nothing needs painting meanwhile.
    pub fn fade_out(&self, window: Size, opacity: f32) -> Result<(), WinError> {
        let seconds = motion::FAST_MS as f64 / 1000.0;
        let unit = accelerate_curve(seconds);
        let fade = unit.lerp(opacity.clamp(0.0, 1.0), 0.0);
        // The frame's whole goes from 1: its parts keep their own opacities under it.
        let frame_fade = unit.lerp(1.0, 0.0);
        let shrink = unit.lerp(1.0, CLOSE_SCALE);
        let run = || -> windows::core::Result<()> {
            let scale = match self.shrink.take() {
                Some(s) => s,
                // SAFETY: a plain call on a live device.
                None => unsafe { self.device.CreateScaleTransform()? },
            };
            let fade_anim = compositor_animation(&self.device, &fade)?;
            let frame_fade_anim = compositor_animation(&self.device, &frame_fade)?;
            let shrink_anim = compositor_animation(&self.device, &shrink)?;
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
                // The frame: the same curves about the same centre (its origin is the
                // picture's), on a transform of its own.
                if let Some(Frame {
                    root: (visual, effect),
                    ..
                }) = self.frame.borrow().as_ref()
                {
                    let frame = self.device.CreateScaleTransform()?;
                    frame.SetCenterX2(window.w as f32 / 2.0)?;
                    frame.SetCenterY2(window.h as f32 / 2.0)?;
                    frame.SetScaleX(&shrink_anim)?;
                    frame.SetScaleY(&shrink_anim)?;
                    visual.SetTransform(&frame)?;
                    effect.SetOpacity(&frame_fade_anim)?;
                    visual.SetEffect(effect)?;
                }
            }
            self.shrink.set(Some(scale));
            Ok(())
        };
        run().map_err(win("render: PinLayer::fade_out"))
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

/// The unit curve every zoom glide plays ([`motion::FASTER_MS`] on decelerate), made once.
pub(crate) fn glide_curve() -> &'static CubicCurve {
    static CURVE: std::sync::OnceLock<CubicCurve> = std::sync::OnceLock::new();
    CURVE.get_or_init(|| decelerate_curve(motion::FASTER_MS as f64 / 1000.0))
}

/// `unit` (0 to 1) mapped onto `from` to `to` ([`CubicCurve::lerp`]) as a DirectComposition
/// animation of `device` starting at the compositor's current time, without making the
/// mapped curve: a glide makes a few dozen of these per wheel notch.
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
}
