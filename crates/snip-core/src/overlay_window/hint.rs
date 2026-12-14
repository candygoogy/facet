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
    /// True while a hint is fading out after `end_hint(true)`: reuse its already-painted
    /// surface without repainting if the underlying zone finishes leaving first.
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
    pub(super) fn hint_release(&mut self) -> Result<(), WinError> {
        self.hint.shown = false;
        self.hint.opacity = None;
        self.hint.repaint = false;
        if let Some(layer) = &mut self.hint.layer {
            layer.release()?;
        }
        Ok(())
    }
}
