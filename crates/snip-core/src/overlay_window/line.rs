//! The zone line of one window: the line over the window or zone the pointer lights, with
//! one drawer, the compositor's zone line on the window's highlight layer
//! ([`snip_render::ZoneLine`]). The marks layer has no way to draw it, so it cannot show
//! twice, and there is nothing to hand over: every frame tells the drawer what
//! [`snip_render::SelectionAnimations::zone_line`] says the line is ([`Window::put_line`]),
//! and the drawer sets only what changed.
//!
//! Coming in, held, flying from one window to another, fading out where it went, turned
//! back, leaving at the exit: its place is its pieces' transforms (set with each frame of a
//! flight, in the commit of the light it lies on, nothing painted), its closing in and its
//! opacity are the layer's, run by the compositor. Its pixels are painted once a look, round
//! a small template.

use std::time::{Duration, Instant};

use snip_geometry::Rect;
use snip_render::{
    HighlightEntrance, LineOpacity, Renderer, ZoneLineView, appear_curves, appear_out_px,
    line_template,
};
use snip_win::WinError;
use tracing::warn;

use super::Window;

/// One window's zone line and what it shows.
pub(super) struct HighlightLine {
    /// Its drawer, made the first time a line shows.
    pieces: Option<snip_render::ZoneLine>,
    /// What it shows (virtual-desktop pixels), as last set; `None`: nothing.
    shown: Option<ZoneLineView>,
    /// The look of what it shows is unknown (a theme's change, a new picture): painted
    /// again at the next frame, where it is.
    repaint: bool,
    /// The closing in the layer's scale was last set for: when the line came in and the
    /// rectangle (window pixels) it closes in on; `None`: no scale.
    closing: Option<(Instant, Rect)>,
}

/// Whether the layer's scale is set again for a line that needs `want` (when it came in and
/// the rectangle it closes in on, [`HighlightLine::closing`]; `None`: no scale) where `set`
/// is what the scale was last set for and `shown` whether a line shows.
///
/// The scale's curves and its centre are one rectangle's (a thin strip closes in at twice
/// its height about its own middle), so the rectangle counts as well as the moment: two
/// lines can come in at one moment, as frames of one turn set the marks off at the same
/// one ([`super::paint::marks_times`]) and a frame between them may not get to hide the
/// first.
fn sets_scale(shown: bool, set: Option<(Instant, Rect)>, want: Option<(Instant, Rect)>) -> bool {
    !shown || set != want
}

/// How far outside the rectangle it lies round the zone line's pixels can reach, in pixels
/// at `scale_percent`: its template's reach, and where it starts closing in from.
fn line_reach(scale_percent: u32) -> i32 {
    line_template(scale_percent).out + appear_out_px(scale_percent).ceil() as i32 + 1
}

/// What the highlight's layer may show of a line round `local` (window pixels): nothing
/// further out than the line's reach, so a line cannot show as more than its zone
/// whatever the layer's scale does ([`snip_render::Layers::guard_highlight`]).
pub(super) fn line_guard(local: Rect, scale_percent: u32) -> Rect {
    let reach = line_reach(scale_percent);
    Rect {
        left: local.left - reach,
        top: local.top - reach,
        right: local.right + reach,
        bottom: local.bottom + reach,
    }
}

/// How a window's line looks: the bar's scale, the dim and the theme.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LineLook {
    pub(super) scale: u32,
    pub(super) dim: f32,
    pub(super) dark: bool,
}

/// What a [`Window::put_line`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LineDone {
    /// The layer changed: the window commits.
    pub(super) changed: bool,
}

impl HighlightLine {
    pub(super) const fn new() -> HighlightLine {
        HighlightLine {
            pieces: None,
            shown: None,
            repaint: false,
            closing: None,
        }
    }

    /// What the line shows, if anything (shown, or leaving where it went).
    pub(super) fn shown(&self) -> Option<ZoneLineView> {
        self.shown
    }

    /// Where its pieces are (window pixels), if placed.
    #[cfg(test)]
    pub(super) fn placed(&self) -> Option<Rect> {
        self.pieces.as_ref().and_then(snip_render::ZoneLine::placed)
    }

    /// Whether its template is painted and ready to place without drawing.
    #[cfg(test)]
    pub(super) fn prepared(&self) -> bool {
        self.pieces
            .as_ref()
            .is_some_and(snip_render::ZoneLine::is_painted)
    }

    /// Whether what it shows is painted again at the next frame.
    #[cfg(test)]
    pub(super) fn repaints(&self) -> bool {
        self.repaint
    }

    /// The look of what the window shows is unknown: a line shown is painted again in place
    /// at the next frame.
    pub(super) fn forget(&mut self) {
        self.repaint = self.shown.is_some();
        if let Some(p) = &mut self.pieces {
            p.forget();
        }
    }
}

impl Window {
    /// The one way this window's zone line changes: to `want` (virtual-desktop pixels; `None`:
    /// nothing), as [`snip_render::SelectionAnimations::zone_line`] has it at this frame.
    /// Only what differs from what it shows is set: its pieces where it is now, the
    /// compositor's closing in when it comes in, its opacity's curve. A line that does not
    /// reach this window shows nothing here.
    pub(super) fn put_line(
        &mut self,
        renderer: &Renderer,
        want: Option<ZoneLineView>,
        look: LineLook,
    ) -> Result<LineDone, WinError> {
        let origin = self.monitor.bounds;
        let out = line_template(look.scale).out;
        let want = want.filter(|v| {
            let reach = Rect {
                left: v.rect.left - out,
                top: v.rect.top - out,
                right: v.rect.right + out,
                bottom: v.rect.bottom + out,
            };
            reach.intersect(&origin).is_some_and(|r| !r.is_empty())
        });
        let from = self.line.shown;
        if want == from && !self.line.repaint {
            return Ok(LineDone::default());
        }
        let now = Instant::now();
        let Some(v) = want else {
            if from.is_some() {
                self.stack.hide_highlight()?;
                self.line.shown = None;
                return Ok(LineDone { changed: true });
            }
            return Ok(LineDone::default());
        };
        match self.show_line(renderer, from, &v, look, now) {
            Ok(()) => {
                self.line.repaint = false;
                self.line.shown = Some(v);
            }
            Err(e) => {
                // Nothing else draws it: the light shows alone until the next change.
                warn!("overlay: the zone line failed: {e}");
                self.line.repaint = false;
                self.line.shown = None;
                let _ = self.stack.hide_highlight();
            }
        }
        Ok(LineDone { changed: true })
    }

    /// Sets what differs between `from` and `v` on the zone line.
    fn show_line(
        &mut self,
        renderer: &Renderer,
        from: Option<ZoneLineView>,
        v: &ZoneLineView,
        look: LineLook,
        now: Instant,
    ) -> Result<(), WinError> {
        let origin = self.monitor.bounds;
        let local = v.rect.translate(-origin.left, -origin.top);
        if self.line.pieces.is_none() {
            self.line.pieces = Some(renderer.zone_line(&self.stack)?);
        }
        let Some(pieces) = self.line.pieces.as_mut() else {
            return Ok(());
        };
        if self.line.repaint {
            pieces.forget();
        }
        pieces.paint(renderer, &self.stack, look.scale, look.dim, look.dark)?;
        pieces.place(local)?;
        self.stack
            .guard_highlight(Some(line_guard(local, look.scale)))?;
        let shown = from.is_some();
        let closing = v.entrance.map(|came_in| (came_in, local));
        if sets_scale(shown, self.line.closing, closing) {
            // Unknown until it is set: a failure sets it again at the next frame.
            self.line.closing = None;
            match closing {
                Some((came_in, _)) => {
                    let (scale_x, scale_y) = appear_curves(local, appear_out_px(look.scale));
                    self.stack.scale_highlight(Some(&HighlightEntrance {
                        centre: (
                            (local.left + local.right) as f32 / 2.0,
                            (local.top + local.bottom) as f32 / 2.0,
                        ),
                        scale_x,
                        scale_y,
                        elapsed: now.saturating_duration_since(came_in),
                    }))?;
                }
                None => self.stack.scale_highlight(None)?,
            }
            self.line.closing = closing;
        }
        if !shown || from.map(|f| f.opacity) != Some(v.opacity) {
            let elapsed = now.saturating_duration_since(v.opacity.since);
            self.stack.fade_highlight(&v.opacity.curve(), elapsed)?;
        }
        Ok(())
    }

    /// The exit's fade began: the line leaves where it is as marks that go, from the
    /// opacity it has.
    pub(super) fn line_exit(&mut self) -> Result<LineDone, WinError> {
        let Some(mut v) = self.line.shown else {
            return Ok(LineDone::default());
        };
        let now = Instant::now();
        v.opacity = LineOpacity {
            from: v.opacity.at(now),
            to: 0.0,
            since: now,
        };
        self.stack
            .fade_highlight(&v.opacity.curve(), Duration::ZERO)?;
        self.line.shown = Some(v);
        Ok(LineDone { changed: true })
    }

    /// Pre-creates the zone line's visuals and paints its small template off the open
    /// critical path (leaving the highlight layer hidden at opacity 0) so the first zone
    /// light only places transforms and commits.
    pub(super) fn prepare_line(
        &mut self,
        renderer: &Renderer,
        look: LineLook,
    ) -> Result<(), WinError> {
        if self.line.pieces.is_none() {
            self.line.pieces = Some(renderer.zone_line(&self.stack)?);
        }
        if let Some(pieces) = self.line.pieces.as_mut() {
            pieces.paint(renderer, &self.stack, look.scale, look.dim, look.dark)?;
        }
        Ok(())
    }

    /// The overlay hid: the line shows nothing, keeping its small template warm for the next
    /// capture until [`Window::line_release`] trims it on idle.
    pub(super) fn line_hidden(&mut self) -> Result<(), WinError> {
        self.line.shown = None;
        self.line.repaint = false;
        self.line.closing = None;
        self.stack.hide_highlight()?;
        self.stack.scale_highlight(None)?;
        if let Some(p) = &mut self.line.pieces {
            p.hide();
        }
        Ok(())
    }

    /// Releases the zone line template's virtual surface memory when the overlay goes idle.
    pub(super) fn line_release(&mut self) -> Result<(), WinError> {
        if let Some(p) = &mut self.line.pieces {
            p.release()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Start's card on a 4K screen at 150 % and the strip of the window behind that shows
    /// under it, above the taskbar: a line that closes in on the strip is scaled to twice
    /// its height about the strip's middle. Round the card, that scale would draw its sides
    /// up past the top of the screen, so the scale is set again for the card, and set off
    /// when the line no longer closes in.
    #[test]
    fn a_line_closing_in_on_the_strip_under_a_shell_card_closes_in_again_on_the_card() {
        let came_in = Instant::now();
        let strip = rect(0, 2070, 3840, 2088);
        let card = rect(1083, 771, 2334, 2070);
        assert!(sets_scale(
            true,
            Some((came_in, strip)),
            Some((came_in, card))
        ));
        assert!(!sets_scale(
            true,
            Some((came_in, card)),
            Some((came_in, card))
        ));
        assert!(sets_scale(true, Some((came_in, strip)), None));
        assert!(!sets_scale(true, None, None));
        assert!(sets_scale(false, None, None));
    }
}
