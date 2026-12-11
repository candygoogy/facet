//! A dot DirectComposition draws over a window's swap chain at an opacity of its own, held
//! or pulsing by itself ([`Target::show_dot`]): the record bar's recording dot, whose
//! pulse then needs no painting and no present.

use std::time::{Duration, Instant};

use snip_geometry::PointF;
use snip_win::WinError;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_ELLIPSE, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_OPACITY_MODE_MULTIPLY, IDCompositionDevice, IDCompositionEffectGroup,
    IDCompositionSurface, IDCompositionVisual, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::core::Interface;

use super::{DeviceState, Target, d2d_rect, is_loss, props, set_opacity, surface_area, win};
use snip_geometry::Size;

/// A dot over a window's content: a disc in `colour` over a halo disc in `halo_colour`,
/// both at `opacity`, composed as if painted over the content in that order (each disc is
/// a layer of its own, so a faded dot looks as one painted with the faded colours).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dot {
    /// The centre, in the window's pixels.
    pub centre: PointF,
    /// The disc's radius in pixels.
    pub radius: f32,
    /// The disc's colour (`[b, g, r, a]`, straight alpha).
    pub colour: [u8; 4],
    /// The halo's radius in pixels.
    pub halo_radius: f32,
    /// The halo's colour.
    pub halo_colour: [u8; 4],
    /// How opaque both are.
    pub opacity: DotOpacity,
}

/// How opaque a [`Dot`] is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DotOpacity {
    /// Held at this opacity, 0.0 to 1.0.
    Held(f32),
    /// Pulsing on the compositor's clock, easing in and out: 1.0 at `since`, `low` half a
    /// `period` later, 1.0 again a period later, and so on until it is set otherwise.
    Pulse {
        /// When the pulse was at its first 1.0.
        since: Instant,
        /// One whole pulse.
        period: Duration,
        /// Its lowest opacity.
        low: f32,
    },
}

/// The pulse of [`DotOpacity::Pulse`] `t` into it: `1 - (1 - low) * (1 - cos(2 pi t / period)) / 2`.
pub fn pulse_opacity(t: Duration, period: Duration, low: f32) -> f32 {
    let p = period.as_secs_f64();
    if p <= 0.0 {
        return 1.0;
    }
    let turn = (t.as_secs_f64() % p) / p;
    (1.0 - f64::from(1.0 - low) * (0.5 - 0.5 * (turn * std::f64::consts::TAU).cos())) as f32
}

/// The sinusoid DirectComposition draws [`pulse_opacity`] with from `into` seconds into
/// the pulse of `period` seconds: `(bias, amplitude, frequency in Hz, phase in degrees)` of
/// `bias + amplitude * sin(360° * frequency * t + phase)` (`AddSinusoidal`). The pulse
/// `1 - (1 - low) (1 - cos x) / 2` is `(1 + low) / 2 + (1 - low) / 2 * sin(x + 90°)`.
fn wave(into: f64, period: f64, low: f32) -> (f32, f32, f32, f32) {
    let turn = (into % period) / period;
    let phase = (90.0 + 360.0 * turn) % 360.0;
    (
        (1.0 + low) / 2.0,
        (1.0 - low) / 2.0,
        (1.0 / period) as f32,
        phase as f32,
    )
}

/// The visuals of a window's dot ([`Target::show_dot`]).
pub(crate) struct DotLayer {
    ctx: ID2D1DeviceContext,
    halo: Part,
    core: Part,
    /// What the surfaces hold: their size, and the discs in them.
    drawn: Option<Look>,
    /// Where the surfaces' top-left is, in the window's pixels.
    at: Option<(i32, i32)>,
    opacity: Option<DotOpacity>,
    shown: bool,
}

struct Part {
    visual: IDCompositionVisual,
    effect: IDCompositionEffectGroup,
    surface: Option<IDCompositionSurface>,
}

/// The surfaces' content: their size, and each disc's centre (in the surface), radius and
/// colour.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Look {
    size: Size,
    centre: PointF,
    halo: (f32, [u8; 4]),
    core: (f32, [u8; 4]),
}

impl DotLayer {
    fn new(dev: &DeviceState, device: &IDCompositionDevice) -> Result<DotLayer, WinError> {
        // SAFETY: plain calls on live objects of this thread.
        unsafe {
            let ctx = dev
                .d2d
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(win("render: dot CreateDeviceContext"))?;
            ctx.SetDpi(96.0, 96.0);
            let part = || -> Result<Part, WinError> {
                let visual = device
                    .CreateVisual()
                    .map_err(win("render: dot CreateVisual"))?;
                // The opacity is applied as the pixels are composed, without an off-screen
                // surface (Windows 8.1 and later; otherwise the same, at a higher cost).
                let _ = visual
                    .cast::<IDCompositionVisual2>()
                    .and_then(|v| v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY));
                let effect = device
                    .CreateEffectGroup()
                    .map_err(win("render: dot CreateEffectGroup"))?;
                Ok(Part {
                    visual,
                    effect,
                    surface: None,
                })
            };
            Ok(DotLayer {
                ctx,
                halo: part()?,
                core: part()?,
                drawn: None,
                at: None,
                opacity: None,
                shown: false,
            })
        }
    }

    /// Brings the visuals to `dot` (hidden for `None`) under `root`; whether anything
    /// changed, which then needs a commit.
    fn set(
        &mut self,
        dev: &DeviceState,
        device: &IDCompositionDevice,
        root: &IDCompositionVisual,
        dot: Option<&Dot>,
    ) -> windows::core::Result<bool> {
        let Some(dot) = dot else {
            if !self.shown {
                return Ok(false);
            }
            // SAFETY: both are children of `root`, added by the branch below.
            unsafe {
                root.RemoveVisual(&self.core.visual)?;
                root.RemoveVisual(&self.halo.visual)?;
            }
            self.shown = false;
            return Ok(true);
        };
        let mut changed = false;
        let reach = dot.halo_radius.max(dot.radius);
        let left = (dot.centre.x - reach).floor() as i32 - 1;
        let top = (dot.centre.y - reach).floor() as i32 - 1;
        let right = (dot.centre.x + reach).ceil() as i32 + 1;
        let bottom = (dot.centre.y + reach).ceil() as i32 + 1;
        let look = Look {
            size: Size {
                w: (right - left).max(1) as u32,
                h: (bottom - top).max(1) as u32,
            },
            centre: PointF {
                x: dot.centre.x - left as f32,
                y: dot.centre.y - top as f32,
            },
            halo: (dot.halo_radius, dot.halo_colour),
            core: (dot.radius, dot.colour),
        };
        if self.drawn != Some(look) {
            self.drawn = None;
            for (part, disc) in [(&mut self.halo, look.halo), (&mut self.core, look.core)] {
                let surface = disc_surface(&self.ctx, device, look.size, look.centre, disc)
                    .inspect_err(|e| {
                        if is_loss(e.code().0) {
                            dev.mark_lost();
                        }
                    })?;
                // SAFETY: a live visual and surface of one device.
                unsafe { part.visual.SetContent(&surface)? };
                part.surface = Some(surface);
            }
            self.drawn = Some(look);
            changed = true;
        }
        if self.at != Some((left, top)) {
            for part in [&self.halo, &self.core] {
                // SAFETY: plain calls on a live visual.
                unsafe {
                    part.visual.SetOffsetX2(left as f32)?;
                    part.visual.SetOffsetY2(top as f32)?;
                }
            }
            self.at = Some((left, top));
            changed = true;
        }
        if self.opacity != Some(dot.opacity) {
            match dot.opacity {
                DotOpacity::Held(a) => {
                    for part in [&self.halo, &self.core] {
                        set_opacity(&part.visual, &part.effect, a)?;
                    }
                }
                DotOpacity::Pulse { since, period, low } => {
                    self.pulse(device, since, period, low)?;
                }
            }
            self.opacity = Some(dot.opacity);
            changed = true;
        }
        if !self.shown {
            // SAFETY: live visuals of one device. A child goes in front of its parent's
            // content (the swap chain); added with `insertAbove` false and no reference, in
            // front of the siblings added before: the disc over its halo.
            unsafe {
                root.AddVisual(&self.halo.visual, false, None::<&IDCompositionVisual>)?;
                root.AddVisual(&self.core.visual, false, None::<&IDCompositionVisual>)?;
            }
            self.shown = true;
            changed = true;
        }
        Ok(changed)
    }

    /// Both visuals' opacity follows the pulse begun at `since`, on the compositor's clock.
    fn pulse(
        &self,
        device: &IDCompositionDevice,
        since: Instant,
        period: Duration,
        low: f32,
    ) -> windows::core::Result<()> {
        let secs = period.as_secs_f64().max(0.001);
        let (bias, amplitude, frequency, phase) = wave(since.elapsed().as_secs_f64(), secs, low);
        // SAFETY: plain calls on live objects of one device; the animation is copied by
        // SetOpacity, so it may go after.
        unsafe {
            let animation = device.CreateAnimation()?;
            // From the compositor's current time, at the phase `since` has reached by now.
            if let Ok(stats) = device.GetFrameStatistics() {
                let _ = animation.SetAbsoluteBeginTime(stats.currentTime);
            }
            animation.AddSinusoidal(0.0, bias, amplitude, frequency, phase)?;
            for part in [&self.halo, &self.core] {
                part.effect.SetOpacity(&animation)?;
                part.visual.SetEffect(&part.effect)?;
            }
        }
        Ok(())
    }
}

/// A surface of `size` on `device` holding one disc `(radius, colour)` at `centre`, the rest
/// transparent.
fn disc_surface(
    ctx: &ID2D1DeviceContext,
    device: &IDCompositionDevice,
    size: Size,
    centre: PointF,
    (radius, colour): (f32, [u8; 4]),
) -> windows::core::Result<IDCompositionSurface> {
    let [b, g, r, a] = colour.map(|c| f32::from(c) / 255.0);
    // SAFETY: the surface is drawn between its BeginDraw and EndDraw, the context between its
    // own; the context's target is let go before the surface's EndDraw.
    unsafe {
        let surface = device.CreateSurface(
            size.w,
            size.h,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )?;
        let mut at = POINT::default();
        let dxgi: IDXGISurface = surface.BeginDraw(None, &mut at)?;
        let drawn = (|| {
            let props = props(
                D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                windows::Win32::Graphics::Direct2D::Common::D2D1_ALPHA_MODE_PREMULTIPLIED,
            );
            let bitmap = ctx.CreateBitmapFromDxgiSurface(&dxgi, Some(&props))?;
            let brush = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None)?;
            ctx.SetTarget(&bitmap);
            ctx.BeginDraw();
            // The surface may be a part of a larger one: only its pixels, from `at`.
            let area = surface_area(at, size);
            ctx.PushAxisAlignedClip(&d2d_rect(area), D2D1_ANTIALIAS_MODE_ALIASED);
            ctx.Clear(Some(&D2D1_COLOR_F::default()));
            // The point's type is reached through the ellipse (`windows` does not re-export
            // `windows_numerics`).
            let mut ellipse = D2D1_ELLIPSE {
                radiusX: radius,
                radiusY: radius,
                ..Default::default()
            };
            ellipse.point.X = area.left + centre.x;
            ellipse.point.Y = area.top + centre.y;
            ctx.FillEllipse(&ellipse, &brush);
            ctx.PopAxisAlignedClip();
            let ended = ctx.EndDraw(None, None);
            ctx.SetTarget(None);
            ended
        })();
        let ended = surface.EndDraw();
        drawn.and(ended)?;
        Ok(surface)
    }
}

impl Target {
    /// Shows `dot` over this window's content, drawn and pulsed by DirectComposition by
    /// itself (no painting, no present for it), or hides it (`None`); from a commit made
    /// here when anything changed, which may land a compositor frame apart from the next
    /// present. False when this target cannot (not a transparent window's): paint the dot
    /// instead. A pulse is set again only when its `since`, period or low changes.
    pub fn show_dot(&mut self, dot: Option<&Dot>) -> Result<bool, WinError> {
        self.dev.check()?;
        let dev = std::rc::Rc::clone(&self.dev);
        let Some(c) = self.window.as_mut().and_then(|w| w.composition.as_mut()) else {
            return Ok(false);
        };
        if c.dot.is_none() {
            if dot.is_none() {
                return Ok(true);
            }
            c.dot = Some(DotLayer::new(&dev, &c.device)?);
        }
        let Some(layer) = c.dot.as_mut() else {
            return Ok(false);
        };
        let changed = layer
            .set(&dev, &c.device, &c.visual, dot)
            .map_err(win("render: Target::show_dot"))?;
        if changed {
            // SAFETY: a plain call on a live device.
            let hr = unsafe { c.device.Commit() };
            if let Err(e) = &hr
                && is_loss(e.code().0)
            {
                dev.mark_lost();
            }
            hr.map_err(win("render: IDCompositionDevice::Commit"))?;
        }
        Ok(true)
    }

    /// Whether a dot shows ([`Target::show_dot`]), and how opaque, for tests.
    pub fn dot_shown(&self) -> Option<DotOpacity> {
        let c = self.window.as_ref()?.composition.as_ref()?;
        let d = c.dot.as_ref()?;
        d.shown.then_some(d.opacity).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pulse_starts_full_dips_to_low_at_half_a_period_and_comes_back() {
        let period = Duration::from_millis(1_600);
        let at = |ms| pulse_opacity(Duration::from_millis(ms), period, 0.45);
        assert!((at(0) - 1.0).abs() < 1e-6);
        assert!((at(800) - 0.45).abs() < 1e-6);
        assert!((at(1_600) - 1.0).abs() < 1e-6);
        assert!((at(400) - 0.725).abs() < 1e-6);
    }

    #[test]
    fn the_compositors_sinusoid_draws_the_same_pulse_from_any_point_in_it() {
        let (period, low) = (1.6, 0.45);
        for into_ms in [0u64, 250, 800, 1_337, 5_000, 3_600_123] {
            let (bias, amp, hz, phase) = wave(into_ms as f64 / 1e3, period, low);
            for t_ms in [0u64, 16, 400, 799, 1_200, 2_000] {
                let t = t_ms as f64 / 1e3;
                let drawn = f64::from(bias)
                    + f64::from(amp)
                        * (std::f64::consts::TAU * f64::from(hz) * t
                            + f64::from(phase).to_radians())
                        .sin();
                let wanted = pulse_opacity(
                    Duration::from_millis(into_ms + t_ms),
                    Duration::from_secs_f64(period),
                    low,
                );
                assert!(
                    (drawn - f64::from(wanted)).abs() < 1e-4,
                    "{into_ms} ms in, {t_ms} ms on: {drawn} against {wanted}"
                );
            }
        }
    }
}
