//! One overlay window's DirectComposition underlay layer ([`snip_render::UnderlayLayer`]):
//! Quick markup drawings and Scan text highlights, strictly below the dim bands and
//! `SelectionLine`, clipped atomically in hardware in the same `Layers::commit()`.

use snip_render::{
    CubicCurve, Image, MarksSet, OverlayView, Renderer, UnderlayLayer, UnderlayUpdate,
};
use snip_win::WinError;

use super::Window;

/// One window's Quick markup / Scan text underlay layer.
pub(super) struct OverlayUnderlay {
    layer: Option<UnderlayLayer>,
}

impl OverlayUnderlay {
    pub(super) const fn new() -> OverlayUnderlay {
        OverlayUnderlay { layer: None }
    }

    /// Marks the painted pixels stale (frozen picture or accent changed).
    pub(super) fn forget(&mut self) {
        if let Some(l) = &mut self.layer {
            l.forget();
        }
    }

    /// Updates the underlay layer to match `view`, lazily binding `UnderlayLayer` only when
    /// needed (zero surface allocation until a drawing or Scan text highlight actually shows).
    pub(super) fn update(
        &mut self,
        renderer: &Renderer,
        layers: &snip_render::Layers,
        frozen_part: &Image,
        view: &OverlayView<'_>,
    ) -> Result<UnderlayUpdate, WinError> {
        let layer = self
            .layer
            .get_or_insert_with(|| renderer.underlay_layer(layers));
        layer.update(renderer, layers, frozen_part, view)
    }

    /// How many paint passes wrote dirty pixels into this window's underlay surface, for tests.
    #[cfg(test)]
    pub(super) fn paints(&self) -> u32 {
        self.layer.as_ref().map_or(0, UnderlayLayer::paints)
    }

    /// Whether this window's underlay currently holds a virtual surface, for tests.
    #[cfg(test)]
    pub(super) fn has_surface(&self) -> bool {
        self.layer.as_ref().is_some_and(UnderlayLayer::has_surface)
    }
}

impl Window {
    /// Starts the compositor exit fade on the underlay layer when shown, matching `marks` and
    /// `SelectionLine`.
    pub(super) fn underlay_exit(&mut self, curve: &CubicCurve) -> Result<bool, WinError> {
        if self.stack.underlay_set() == MarksSet::Held(0.0) && self.stack.underlay_clip().is_none()
        {
            return Ok(false);
        }
        self.stack.fade_underlay(curve)?;
        Ok(true)
    }

    /// The overlay hid: hides the underlay layer and trims its realized tiles and scratch
    /// memory.
    pub(super) fn underlay_hidden(&mut self) -> Result<bool, WinError> {
        if let Some(l) = &mut self.underlay.layer {
            l.hide(&self.stack)
        } else if self.stack.underlay_set() != MarksSet::Held(0.0)
            || self.stack.underlay_clip().is_some()
        {
            self.stack.hide_underlay()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Releases the underlay layer's virtual surface, Direct2D target/context, and visual
    /// binding completely when the overlay goes idle.
    pub(super) fn underlay_release(&mut self) -> Result<bool, WinError> {
        if let Some(mut l) = self.underlay.layer.take() {
            l.release(&self.stack)
        } else {
            Ok(false)
        }
    }
}
