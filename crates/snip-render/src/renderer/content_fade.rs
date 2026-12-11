//! The opacity DirectComposition plays on everything a transparent window shows
//! ([`Target::fade_content`]): the recording border's change between half and full, which
//! then needs no painting and no present of ours while it plays.

use std::rc::Rc;
use std::time::Instant;

use snip_win::WinError;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_OPACITY_MODE_MULTIPLY, IDCompositionEffectGroup, IDCompositionVisual2,
};
use windows::core::Interface;

use super::{Target, is_loss, set_opacity, win};
use crate::easing::CubicCurve;
use crate::pin_chrome::decelerate_curve;
use crate::pin_layer::compositor_animation;

/// The opacity played on a window's root visual: where it was sent and when, so a change
/// turned back halfway starts from where it got to.
pub(super) struct ContentFade {
    effect: IDCompositionEffectGroup,
    /// The curve playing and when it began; `None`: held at `target`.
    curve: Option<(CubicCurve, Instant)>,
    /// Where it is held, or where the curve ends.
    target: f32,
}

impl ContentFade {
    /// Its opacity at `now`.
    fn at(&self, now: Instant) -> f32 {
        match &self.curve {
            Some((c, start)) => c.at(now.saturating_duration_since(*start).as_secs_f64()),
            None => self.target,
        }
    }
}

impl Target {
    /// Takes the opacity of all this window shows (its swap chain and what is over it) to
    /// `to` from `now`, on the compositor: from where it is on Fluent's decelerate curve
    /// over `ms`, or at once with `ms` 0. It commits; nothing is painted or presented, and
    /// a paint after it keeps the opacity. Each part is multiplied by it as it is composed,
    /// which is a group's opacity only where they do not overlap: for a window whose
    /// content does not cover itself (the recording border). False when this target cannot
    /// (not a transparent window's): the caller paints the opacity in instead.
    pub fn fade_content(&mut self, to: f32, ms: u64, now: Instant) -> Result<bool, WinError> {
        self.dev.check()?;
        let dev = Rc::clone(&self.dev);
        let Some(c) = self.window.as_mut().and_then(|w| w.composition.as_mut()) else {
            return Ok(false);
        };
        let to = to.clamp(0.0, 1.0);
        let fade = match &mut c.fade {
            Some(f) => f,
            None => {
                // SAFETY: plain calls on a live device and visual.
                let effect = unsafe { c.device.CreateEffectGroup() }
                    .map_err(win("render: Target::fade_content"))?;
                // Multiplied in as it is composed, without the off-screen surface a group's
                // opacity otherwise takes (Windows 8.1 and later; without it the result is
                // the same, at a higher cost).
                if let Ok(v) = c.visual.cast::<IDCompositionVisual2>() {
                    // SAFETY: a plain call on a live visual.
                    let _ = unsafe { v.SetOpacityMode(DCOMPOSITION_OPACITY_MODE_MULTIPLY) };
                }
                c.fade.insert(ContentFade {
                    effect,
                    curve: None,
                    target: 1.0,
                })
            }
        };
        if fade.target == to {
            return Ok(true);
        }
        let from = fade.at(now);
        let set = if ms == 0 || (from - to).abs() < 1e-3 {
            fade.curve = None;
            set_opacity(&c.visual, &fade.effect, to)
        } else {
            let curve = decelerate_curve(ms as f64 / 1000.0).lerp(from, to);
            let played = compositor_animation(&c.device, &curve).and_then(|a| {
                // SAFETY: plain calls on live objects of one device; the animation is copied.
                unsafe {
                    fade.effect
                        .SetOpacity(&a)
                        .and_then(|()| c.visual.SetEffect(&fade.effect))
                }
            });
            fade.curve = Some((curve, now));
            played
        };
        fade.target = to;
        // SAFETY: a plain call on a live device.
        let committed = set.and_then(|()| unsafe { c.device.Commit() });
        if let Err(e) = &committed
            && is_loss(e.code().0)
        {
            dev.mark_lost();
        }
        committed
            .map(|()| true)
            .map_err(win("render: Target::fade_content"))
    }

    /// The opacity [`Target::fade_content`] has all this window shows at at `now`; `None`
    /// when it never set one.
    pub fn content_opacity(&self, now: Instant) -> Option<f32> {
        let c = self.window.as_ref()?.composition.as_ref()?;
        c.fade.as_ref().map(|f| f.at(now))
    }
}
