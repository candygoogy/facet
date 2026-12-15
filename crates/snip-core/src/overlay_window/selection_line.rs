//! The rectangle selection line of one window: the cutout shadow, outline dark halo, dashed
//! white border, corner brackets and side handles of a rectangular selection, owned by one
//! drawer on the window's selection layer ([`snip_render::SelectionLine`]).
//!
//! Updating the selection rectangle updates only DirectComposition piece clips and transforms
//! in the same [`snip_render::Layers::commit`] as [`snip_render::Layers::set_bands`], so the
//! selection outline and the dim bands always change in the exact same compositor frame with
//! zero Direct2D painting on drag, resize or jump frames.

use snip_geometry::Rect;
use snip_render::{CubicCurve, MarksSet, Renderer, SelectionLineView, selection_base_template};
use snip_win::WinError;
use tracing::warn;

use super::Window;
use super::line::{LineDone, LineLook};

/// One window's rectangle selection line and what it shows.
pub(super) struct SelectionOutline {
    /// Its drawer, made on first use or during post-show warm-up.
    pieces: Option<snip_render::SelectionLine>,
    /// What it shows (virtual-desktop pixels), as last set; `None`: hidden.
    shown: Option<SelectionLineView>,
    /// Look key `(scale, dim_bits, dark)` last applied to `shown`.
    look: Option<(u32, u32, bool)>,
    /// The look of what it shows is unknown (e.g. theme change): repainted on the next frame.
    repaint: bool,
}

impl SelectionOutline {
    pub(super) const fn new() -> SelectionOutline {
        SelectionOutline {
            pieces: None,
            shown: None,
            look: None,
            repaint: false,
        }
    }

    /// What the selection line currently shows (virtual-desktop pixels), if anything.
    #[cfg(test)]
    pub(super) fn shown(&self) -> Option<SelectionLineView> {
        self.shown
    }

    /// Where its pieces are placed (window pixels), if placed.
    #[cfg(test)]
    pub(super) fn placed(&self) -> Option<Rect> {
        self.pieces
            .as_ref()
            .and_then(snip_render::SelectionLine::placed)
    }

    /// Whether its base and dash templates are painted and ready to place without drawing.
    #[cfg(test)]
    pub(super) fn prepared(&self) -> bool {
        self.pieces
            .as_ref()
            .is_some_and(snip_render::SelectionLine::is_painted)
    }

    /// Marks the templates unknown (e.g. live theme flip): a shown line repaints in place on
    /// the next frame.
    pub(super) fn forget(&mut self) {
        self.repaint = self.shown.is_some();
        self.look = None;
        if let Some(p) = &mut self.pieces {
            p.forget();
        }
    }
}

impl Window {
    /// Updates this window's rectangle selection line to `want` (virtual-desktop pixels;
    /// `None`: hidden) at `look`. Unchanged states cost nothing; a selection whose padded
    /// bounds do not reach this window shows nothing here.
    pub(super) fn put_selection_line(
        &mut self,
        renderer: &Renderer,
        want: Option<SelectionLineView>,
        look: LineLook,
    ) -> Result<LineDone, WinError> {
        let origin = self.monitor.bounds;
        let want = want.filter(|v| {
            if v.rect.is_empty() {
                return false;
            }
            let out = selection_base_template(look.scale, v.thin).out;
            let reach = Rect {
                left: v.rect.left - out,
                top: v.rect.top - out,
                right: v.rect.right + out,
                bottom: v.rect.bottom + out,
            };
            reach.intersect(&origin).is_some_and(|r| !r.is_empty())
        });
        let want_look = want.map(|_| (look.scale, look.dim.to_bits(), look.dark));
        let from = self.selection_line.shown;
        if want == from && self.selection_line.look == want_look && !self.selection_line.repaint {
            return Ok(LineDone::default());
        }
        let Some(v) = want else {
            self.selection_line.repaint = false;
            if from.is_some() {
                self.stack.hide_selection()?;
                self.selection_line.shown = None;
                self.selection_line.look = None;
                return Ok(LineDone { changed: true });
            }
            return Ok(LineDone::default());
        };
        match self.show_selection_line(renderer, from.is_some(), &v, look) {
            Ok(()) => {
                self.selection_line.repaint = false;
                self.selection_line.shown = Some(v);
                self.selection_line.look = want_look;
            }
            Err(e) => {
                warn!("overlay: the selection line failed: {e}");
                self.selection_line.repaint = false;
                self.selection_line.shown = None;
                self.selection_line.look = None;
                let _ = self.stack.hide_selection();
            }
        }
        Ok(LineDone { changed: true })
    }

    fn show_selection_line(
        &mut self,
        renderer: &Renderer,
        was_shown: bool,
        v: &SelectionLineView,
        look: LineLook,
    ) -> Result<(), WinError> {
        let origin = self.monitor.bounds;
        let local = v.rect.translate(-origin.left, -origin.top);
        let monitor_size = origin.size();
        if self.selection_line.pieces.is_none() {
            self.selection_line.pieces = Some(renderer.selection_line(&self.stack)?);
        }
        let Some(pieces) = self.selection_line.pieces.as_mut() else {
            return Ok(());
        };
        if self.selection_line.repaint {
            pieces.forget();
        }
        pieces.paint(
            renderer,
            &self.stack,
            v,
            look.scale,
            look.dim,
            look.dark,
            monitor_size,
        )?;
        pieces.place(v, local, look.scale, monitor_size)?;
        if !was_shown || self.stack.selection_set() != MarksSet::Held(1.0) {
            self.stack.set_selection(1.0)?;
        }
        Ok(())
    }

    /// Starts the compositor exit fade on the selection line, matching the marks layer's
    /// exit curve (`marks_leave()`).
    pub(super) fn selection_line_exit(&mut self, curve: &CubicCurve) -> Result<LineDone, WinError> {
        if self.selection_line.shown.is_none() {
            return Ok(LineDone::default());
        }
        self.stack.fade_selection(curve)?;
        Ok(LineDone { changed: true })
    }

    /// Pre-creates the selection line's visuals and paints its default dragging base and dash
    /// strips off the open critical path (leaving the layer hidden at opacity 0) so the first
    /// drag frame only updates clips/transforms and commits.
    pub(super) fn prepare_selection_line(
        &mut self,
        renderer: &Renderer,
        look: LineLook,
    ) -> Result<(), WinError> {
        if self.selection_line.pieces.is_none() {
            self.selection_line.pieces = Some(renderer.selection_line(&self.stack)?);
        }
        let Some(pieces) = self.selection_line.pieces.as_mut() else {
            return Ok(());
        };
        let warm = SelectionLineView {
            rect: Rect::default(),
            handles: false,
            thin: false,
            shadow: true,
            gap: 1.0,
            step: 0.0,
            outline_opacity: 1.0,
            handle_grow: 0.0,
            handle_opacity: 0.0,
            snap: None,
        };
        pieces.paint(
            renderer,
            &self.stack,
            &warm,
            look.scale,
            look.dim,
            look.dark,
            self.monitor.bounds.size(),
        )?;
        Ok(())
    }

    /// The overlay hid: hides the selection layer while keeping its small virtual surfaces
    /// warm across captures until [`Window::selection_line_release`] trims them on idle.
    pub(super) fn selection_line_hidden(&mut self) -> Result<(), WinError> {
        self.selection_line.shown = None;
        self.selection_line.look = None;
        self.selection_line.repaint = false;
        self.stack.hide_selection()?;
        if let Some(p) = &mut self.selection_line.pieces {
            p.hide();
        }
        Ok(())
    }

    /// Releases the selection line's virtual surfaces when the overlay goes idle.
    pub(super) fn selection_line_release(&mut self) -> Result<(), WinError> {
        if let Some(p) = &mut self.selection_line.pieces {
            p.release()?;
        }
        Ok(())
    }
}
