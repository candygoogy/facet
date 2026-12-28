//! One overlay window's hint and zones-breadcrumb layer on DirectComposition
//! ([`snip_render::HintLayer`]): painted once at full opacity into a sparse virtual surface
//! whenever its text, position, theme, or overlapping acrylic hole changes, while fade-in,
//! fade-out, and overlay exit fade are driven natively by DirectComposition without touching
//! the 4K `marks` swap chain.

use std::time::{Duration, Instant};

use snip_geometry::{Rect, Selection};
use snip_render::{
    CubicCurve, HintLayer, HintOpacity, HintView, Renderer, SelectionMotion, Tooltip,
};
use snip_win::WinError;
use tracing::warn;

use super::Window;

/// A zones breadcrumb gliding with the zone line's flight: where the line flies to, the
/// breadcrumb's offset from the line's top-left corner when that flight began, and how far
/// the line had to go then. The offset blends into the landing spot's as the line closes in,
/// so a switch between "above the corner" and "inside it" (the size label's rule) spreads
/// over the flight instead of jumping on one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CrumbGlide {
    target: Rect,
    from: (i32, i32),
    dist: i32,
    /// The offset shown at the last frame: a flight to a new target starts from it.
    last: (i32, i32),
}

/// How far the zone line at `line` still has to go to `target`: its farthest edge, in pixels.
fn line_distance(line: Rect, target: Rect) -> i32 {
    (line.left - target.left)
        .abs()
        .max((line.top - target.top).abs())
        .max((line.right - target.right).abs())
        .max((line.bottom - target.bottom).abs())
}

/// The breadcrumb's rect for the zone line now at `line`, flying to `target`, where the
/// breadcrumb lands at `landing` (the size label's rule at `target`). `start` is the rule's
/// place at `line` (and gives the breadcrumb's size): a glide with no flight before it starts
/// from its offset; `glide` carries the flight and starts anew when `target` changes, from
/// the offset last shown. Clamped to `bounds`, the monitor of the line's corner. At rest
/// (`line == target`) it is `landing`.
pub(super) fn glide_crumb(
    glide: &mut Option<CrumbGlide>,
    start: Rect,
    line: Rect,
    target: Rect,
    landing: Rect,
    bounds: Rect,
) -> Rect {
    let dist = line_distance(line, target);
    if glide.is_none_or(|g| g.target != target) {
        let from = glide.map_or((start.left - line.left, start.top - line.top), |g| g.last);
        *glide = Some(CrumbGlide {
            target,
            from,
            dist,
            last: from,
        });
    }
    let Some(g) = glide.as_mut() else {
        return landing;
    };
    let t = if g.dist > 0 {
        (dist as f32 / g.dist as f32).min(1.0)
    } else {
        0.0
    };
    let to = (landing.left - target.left, landing.top - target.top);
    let mix = |from: i32, to: i32| to + ((from - to) as f32 * t).round() as i32;
    g.last = (mix(g.from.0, to.0), mix(g.from.1, to.1));
    let (w, h) = (start.right - start.left, start.bottom - start.top);
    let x = (line.left + g.last.0).clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let y = (line.top + g.last.1).clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    Rect {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// One window's DirectComposition hint/breadcrumb layer and what it currently shows.
pub(super) struct OverlayHint {
    layer: Option<HintLayer>,
    /// The opacity currently applied to `Layers::hint`; `None` when hidden.
    opacity: Option<HintOpacity>,
    /// Whether this window currently displays a hint (for feedback logging and tests).
    shown: bool,
    /// Content invalidated (theme or picture changed): repaint on the next pass.
    repaint: bool,
}

/// What [`Window::put_hint`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct HintDone {
    /// The DirectComposition layer changed: the window commits.
    pub(super) changed: bool,
    /// A hint is now visible on this window.
    pub(super) shown: bool,
}

/// Shared pass parameters for [`Window::put_hint`].
pub(super) struct HintPass<'a> {
    pub(super) want: Option<(&'a Tooltip, HintOpacity)>,
    /// `(landing_rect, target_zone)` when a zones breadcrumb is pinned to the zone line.
    pub(super) glide_target: Option<(Rect, Rect)>,
    /// True while a zones breadcrumb is fading out after `end_hint(true)`: reuse its
    /// already-painted surface without repainting if the underlying zone finishes leaving
    /// first. Other hints fading out repaint as before.
    pub(super) leaving: bool,
    pub(super) selection: &'a Selection,
    pub(super) marks_motion: &'a SelectionMotion,
    pub(super) extractor: bool,
    pub(super) dark: bool,
    pub(super) accent: [u8; 4],
    pub(super) scale_percent: u32,
    pub(super) dim: f32,
    pub(super) transparency: bool,
    pub(super) now: Instant,
}

impl OverlayHint {
    pub(super) const fn new() -> OverlayHint {
        OverlayHint {
            layer: None,
            opacity: None,
            shown: false,
            repaint: false,
        }
    }

    /// Whether a hint is currently shown on this window's DirectComposition layer.
    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn shown(&self) -> bool {
        self.shown
    }

    /// DirectComposition can finish the fade without another overlay frame.
    #[cfg(feature = "test-hooks")]
    pub(super) fn faded(&self, now: Instant) -> bool {
        !self.shown || self.opacity.is_some_and(|o| o.to == 0.0 && o.done(now))
    }

    /// How much longer a DirectComposition opacity fade on this hint layer has to run at `now`.
    pub(super) fn opacity_remaining(&self, now: Instant) -> Duration {
        if !self.shown {
            return Duration::ZERO;
        }
        let Some(o) = self.opacity.filter(|o| !o.done(now)) else {
            return Duration::ZERO;
        };
        let dur = Duration::from_secs_f64(o.curve().duration.max(0.0));
        (o.since + dur).saturating_duration_since(now)
    }

    /// How many times this window's hint surface was painted, for tests.
    #[cfg(test)]
    pub(super) fn paints(&self) -> u32 {
        self.layer.as_ref().map_or(0, HintLayer::paints)
    }

    /// Where this window's hint panel is placed (window pixels), if shown, for tests.
    #[cfg(test)]
    pub(super) fn panel(&self) -> Option<Rect> {
        self.layer.as_ref().and_then(HintLayer::panel)
    }

    /// Marks the hint surface stale so the next frame repaints it (picture or theme change).
    pub(super) fn forget(&mut self) {
        self.repaint = self.shown;
        if let Some(l) = &mut self.layer {
            l.forget();
        }
    }
}

impl Window {
    /// Pre-creates the sparse virtual surface for hints off the open critical path (hidden at
    /// opacity 0, zero tiles realized) so the first breadcrumb never creates COM objects.
    pub(super) fn prepare_hint_layer(&mut self, renderer: &Renderer) -> Result<(), WinError> {
        if self.hint.layer.is_none() {
            self.hint.layer = Some(renderer.hint_layer(&self.stack)?);
        }
        Ok(())
    }

    /// Updates this window's DirectComposition hint layer to match `pass.want`, painting only
    /// when the hint's pixels or placement changed and updating `Layers::fade_hint` only when
    /// its opacity curve changed.
    pub(super) fn put_hint(
        &mut self,
        renderer: &Renderer,
        pass: &HintPass<'_>,
    ) -> Result<HintDone, WinError> {
        let Some((tooltip, opacity)) = pass.want else {
            if !self.hint.shown && self.hint.opacity.is_none() {
                return Ok(HintDone::default());
            }
            let mut changed = false;
            if let Some(layer) = &mut self.hint.layer {
                changed |= layer.hide()?;
            }
            if self.hint.opacity.take().is_some() || self.hint.shown {
                self.stack.hide_hint()?;
                changed = true;
            }
            self.hint.shown = false;
            self.hint.repaint = false;
            return Ok(HintDone {
                changed,
                shown: false,
            });
        };
        let Some(image) = self.image.as_ref() else {
            return Ok(HintDone::default());
        };

        if self.hint.layer.is_none() {
            match renderer.hint_layer(&self.stack) {
                Ok(layer) => self.hint.layer = Some(layer),
                Err(e) => {
                    warn!("overlay: hint layer failed: {e}");
                    return Ok(HintDone::default());
                }
            }
        }
        let Some(layer) = self.hint.layer.as_mut() else {
            return Ok(HintDone::default());
        };
        let mut changed = if pass.leaving && layer.placed().is_some() && !self.hint.repaint {
            false
        } else {
            if self.hint.repaint {
                layer.forget();
                self.hint.repaint = false;
            }
            let view = HintView {
                tooltip,
                glide_target: pass.glide_target,
                monitor: self.monitor.bounds,
                selection: pass.selection,
                marks_motion: pass.marks_motion,
                extractor: pass.extractor,
                dark: pass.dark,
                accent: pass.accent,
                scale_percent: pass.scale_percent,
                dim: pass.dim,
                backdrop: &self.backdrop,
                transparency: pass.transparency,
            };
            match layer.paint(image, &view) {
                Ok(c) => c,
                Err(e) => {
                    warn!("overlay: hint layer paint failed: {e}");
                    let _ = layer.hide();
                    let _ = self.stack.hide_hint();
                    self.hint.shown = false;
                    self.hint.opacity = None;
                    return Ok(HintDone {
                        changed: true,
                        shown: false,
                    });
                }
            }
        };
        if layer.placed().is_none() {
            if self.hint.opacity.take().is_some() || self.hint.shown {
                self.stack.hide_hint()?;
                changed = true;
            }
            self.hint.shown = false;
            return Ok(HintDone {
                changed,
                shown: false,
            });
        }
        if !self.hint.shown || self.hint.opacity != Some(opacity) {
            let elapsed = pass.now.saturating_duration_since(opacity.since);
            self.stack.fade_hint(&opacity.curve(), elapsed)?;
            self.hint.opacity = Some(opacity);
            changed = true;
        }
        self.hint.shown = true;
        Ok(HintDone {
            changed,
            shown: true,
        })
    }

    /// Starts fading the hint layer out when the overlay exits, matching `fade_marks`.
    pub(super) fn hint_exit(&mut self, curve: &CubicCurve) -> Result<HintDone, WinError> {
        if !self.hint.shown {
            return Ok(HintDone::default());
        }
        let now = Instant::now();
        let current = self.hint.opacity.map_or(1.0, |o| o.at(now));
        let exit_curve = if current >= 1.0 {
            curve.clone()
        } else {
            curve.scaled(current)
        };
        self.stack.fade_hint(&exit_curve, Duration::ZERO)?;
        self.hint.opacity = None;
        Ok(HintDone {
            changed: true,
            shown: true,
        })
    }

    /// The overlay hid: hide the hint layer and clear its painted state, keeping the virtual
    /// surface object ready until [`Window::hint_release`] trims tiles on idle.
    pub(super) fn hint_hidden(&mut self) -> Result<(), WinError> {
        self.hint.shown = false;
        self.hint.opacity = None;
        self.hint.repaint = false;
        self.stack.hide_hint()?;
        if let Some(layer) = &mut self.hint.layer {
            let _ = layer.hide();
            layer.forget();
        }
        Ok(())
    }

    /// Releases the hint layer's virtual surface tiles when the overlay goes idle.
    pub(super) fn hint_release(&mut self) -> Result<bool, WinError> {
        self.hint.shown = false;
        self.hint.opacity = None;
        self.hint.repaint = false;
        if let Some(layer) = &mut self.hint.layer {
            layer.release()?;
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::{CrumbGlide, glide_crumb};
    use crate::fixtures::rect;
    use snip_geometry::Rect;

    /// The line `k` tenths of the way from `a` to `b`.
    fn between(a: Rect, b: Rect, k: i32) -> Rect {
        let mix = |x: i32, y: i32| x + (y - x) * k / 10;
        rect(
            mix(a.left, b.left),
            mix(a.top, b.top),
            mix(a.right, b.right),
            mix(a.bottom, b.bottom),
        )
    }

    const MONITOR: Rect = rect(0, 0, 1280, 720);

    #[test]
    fn a_flip_from_above_to_inside_spreads_over_the_flight() {
        let (from, to) = (rect(300, 200, 600, 400), rect(100, 0, 900, 600));
        // Above the first zone; inside the second, which leaves no room above.
        let shown = rect(300, 162, 420, 192);
        let landing = rect(100, 8, 220, 38);
        let mut glide: Option<CrumbGlide> = None;
        let mut last = (shown.left - from.left, shown.top - from.top);
        for k in 0..=10 {
            let line = between(from, to, k);
            let r = glide_crumb(&mut glide, shown, line, to, landing, MONITOR);
            let off = (r.left - line.left, r.top - line.top);
            assert!(
                (off.1 - last.1).abs() <= 5,
                "step {k}: the offset moved {} px at once",
                off.1 - last.1
            );
            last = off;
            if k == 0 {
                assert_eq!(r, shown, "it starts where it showed");
            }
        }
        assert_eq!(
            glide_crumb(&mut glide, shown, to, to, landing, MONITOR),
            landing,
            "it lands on the size label's place"
        );
    }

    #[test]
    fn a_new_target_mid_flight_starts_from_the_offset_shown() {
        let (a, b, c) = (
            rect(300, 200, 600, 400),
            rect(100, 0, 900, 600),
            rect(0, 0, 1280, 720),
        );
        let shown = rect(300, 162, 420, 192);
        let mut glide: Option<CrumbGlide> = None;
        let mid = between(a, b, 5);
        let at_mid = glide_crumb(&mut glide, shown, mid, b, rect(100, 8, 220, 38), MONITOR);
        // The wheel picks a larger zone: its breadcrumb is placed afresh by the rule, but the
        // glide goes on from where it showed.
        let fresh = rect(mid.left, mid.top - 38, mid.left + 140, mid.top - 8);
        let next = glide_crumb(&mut glide, fresh, mid, c, rect(0, 8, 140, 38), MONITOR);
        assert_eq!(
            (next.left - mid.left, next.top - mid.top),
            (at_mid.left - mid.left, at_mid.top - mid.top)
        );
        assert_eq!(next.width(), 140, "with the new text's size");
    }

    #[test]
    fn at_rest_the_breadcrumb_is_on_its_landing_spot() {
        let zone = rect(300, 200, 600, 400);
        let landing = rect(300, 162, 420, 192);
        let mut glide = None;
        let elsewhere = rect(40, 40, 160, 70);
        assert_eq!(
            glide_crumb(&mut glide, elsewhere, zone, zone, landing, MONITOR),
            landing
        );
    }
}
