//! The line over the lit window or zone on one window's compositor highlight layer
//! ([`snip_render::Layers::show_highlight`]): one owner ([`LayerLine`]) and one transition
//! ([`Window::put_line`]) for every way it changes. The marks layer draws the line the rest
//! of the time ([`snip_render::SelectionAnimations`] decides which layer has it); a line
//! that goes on the highlight layer leaves where it lives, and a line taken back by the
//! marks goes from it in the same frame.
//!
//! The layer is one virtual surface holding one line's pixels. Before another line is
//! painted, the pixels of the one before are cleared, not only trimmed: what a trimmed
//! part of a virtual surface shows is not documented, and a line left in a tile the next
//! line keeps would come back with it.

use std::time::{Duration, Instant};

use snip_geometry::{Rect, RectF, Size};
use snip_render::{
    HighlightEntrance, LineLeave, Renderer, appear_curves, appear_out_px, highlight_areas,
    line_leave, paint_highlight,
};
use snip_win::WinError;
use tracing::warn;

use super::Window;
use super::logging::diag_zone;

/// What one window's highlight layer shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LayerLine {
    /// Nothing.
    None,
    /// A line coming in or held: the window or zone (virtual-screen pixels) and when it
    /// began coming in.
    Shown { rect: Rect, came_in: Instant },
    /// A line fading out where it is, gone at `until`.
    Leaving { rect: Rect, until: Instant },
}

/// The highlight layer of one window and the line it holds.
pub(super) struct HighlightLine {
    /// Its target ([`snip_render::Renderer::highlight_target`]), made the first time a line
    /// comes in.
    target: Option<snip_render::Target>,
    state: LayerLine,
    /// Whose pixels the layer holds (window pixels) and at which scale, shown or not:
    /// cleared before another line is painted.
    painted: Option<(Rect, u32)>,
    /// The line shown is painted again at the next frame, as it is (a theme's change, a
    /// new picture): its look is unknown, never where it is.
    repaint: bool,
}

/// Where a window's highlight layer goes ([`Window::put_line`]).
#[derive(Debug, Clone, Copy)]
pub(super) enum LineTo {
    /// The line over `rect` (virtual-screen pixels) that began coming in at `came_in`: kept
    /// as it is when shown already (painted again in place if its look is unknown),
    /// otherwise brought in from where its entrance has got to.
    Show { rect: Rect, came_in: Instant },
    /// The selection's line went with nothing else to show: the layer's line fades out
    /// where it is when it is that one, on the light's clock; another goes at once.
    Leave(LineLeave),
    /// The marks draw the line from this frame: the layer's goes at once, also one that
    /// was leaving here (the marks took it on: a highlight came back while it faded, and
    /// flies on from it; [`snip_render::SelectionAnimations::compositor_leave`] is `None`
    /// from then).
    TakenBack,
    /// The exit's frames: nothing changes but a line whose look is unknown, painted again.
    Keep,
    /// The exit's fade began: the line leaves as marks that go, from where its entrance got
    /// to ([`snip_render::line_leave`]).
    Exit,
    /// The overlay hid: nothing shows and no memory is kept.
    Hidden,
}

/// How a window's line looks: the bar's scale, the dim and the theme.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LineLook {
    pub(super) scale: u32,
    pub(super) dim: f32,
    pub(super) dark: bool,
}

/// For the `diag:` line of a transition: what the pointer lights and the line the marks
/// draw.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LineDiag {
    pub(super) hover: Option<Rect>,
    pub(super) marks: Option<RectF>,
    pub(super) reason: Option<&'static str>,
}

/// What a [`Window::put_line`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LineDone {
    /// The layer changed: the window commits.
    pub(super) changed: bool,
    /// The layer could not be painted: the marks draw the line instead.
    pub(super) failed: bool,
}

impl HighlightLine {
    pub(super) const fn new() -> HighlightLine {
        HighlightLine {
            target: None,
            state: LayerLine::None,
            painted: None,
            repaint: false,
        }
    }

    /// The line shown, coming in or held, and when it began coming in.
    pub(super) fn shown(&self) -> Option<(Rect, Instant)> {
        match self.state {
            LayerLine::Shown { rect, came_in } => Some((rect, came_in)),
            _ => None,
        }
    }

    /// The line on the layer at `now`, shown or still leaving.
    #[cfg(test)]
    pub(super) fn on_screen(&self, now: Instant) -> Option<Rect> {
        match self.state {
            LayerLine::Shown { rect, .. } => Some(rect),
            LayerLine::Leaving { rect, until } if now < until => Some(rect),
            _ => None,
        }
    }

    /// What the layer shows.
    #[cfg(test)]
    pub(super) fn state(&self) -> LayerLine {
        self.state
    }

    /// Whose pixels the layer holds (window pixels).
    #[cfg(test)]
    pub(super) fn painted(&self) -> Option<Rect> {
        self.painted.map(|(r, _)| r)
    }

    /// Whether the line shown is painted again at the next frame.
    pub(super) fn repaints(&self) -> bool {
        self.repaint
    }

    /// The look of what the window shows is unknown: a line shown is painted again in place
    /// at the next frame; whatever comes next takes it away as it always does.
    pub(super) fn forget(&mut self) {
        self.repaint = matches!(self.state, LayerLine::Shown { .. });
    }
}

impl Window {
    /// The one way this window's highlight layer changes: the line it holds is retired
    /// first (left to leave on the layer when that is where it goes, gone at once when the
    /// marks take it back or another comes in, its pixels cleared before another's are
    /// painted), then the new one is shown. One `diag:` line for each change.
    pub(super) fn put_line(
        &mut self,
        renderer: &Renderer,
        to: LineTo,
        look: LineLook,
        diag: LineDiag,
    ) -> Result<LineDone, WinError> {
        let now = Instant::now();
        // A leave that ended is nothing.
        if let LayerLine::Leaving { until, .. } = self.line.state
            && now >= until
        {
            self.line.state = LayerLine::None;
        }
        let from = self.line.state;
        let from_rect = match from {
            LayerLine::Shown { rect, .. } | LayerLine::Leaving { rect, .. } => Some(rect),
            LayerLine::None => None,
        };
        let origin = self.monitor.bounds;
        let log = |event: &str, reason: &str, to: Option<Rect>| {
            diag_zone(
                event,
                diag.reason.unwrap_or(reason),
                "highlight",
                Some(origin),
                from_rect,
                to,
                diag.hover,
                diag.marks,
            );
        };
        let mut done = LineDone::default();
        match to {
            LineTo::Show { rect, came_in } => {
                if from == (LayerLine::Shown { rect, came_in }) {
                    if std::mem::take(&mut self.line.repaint) {
                        log("repaint", "forgotten", Some(rect));
                        done.changed = true;
                        done.failed = self.paint_line(renderer, rect, look).is_err();
                    }
                } else {
                    log(
                        if matches!(from, LayerLine::Shown { .. }) {
                            "move"
                        } else {
                            "show"
                        },
                        "hover",
                        Some(rect),
                    );
                    done.changed = true;
                    self.line.repaint = false;
                    if self.paint_line(renderer, rect, look).is_ok() {
                        let local = rect.translate(-origin.left, -origin.top);
                        let (opacity, scale_x, scale_y) =
                            appear_curves(local, appear_out_px(look.scale));
                        let entrance = HighlightEntrance {
                            centre: (
                                (local.left + local.right) as f32 / 2.0,
                                (local.top + local.bottom) as f32 / 2.0,
                            ),
                            opacity,
                            scale_x,
                            scale_y,
                            elapsed: now.saturating_duration_since(came_in),
                        };
                        self.stack.show_highlight(Some(&entrance))?;
                        self.line.state = LayerLine::Shown { rect, came_in };
                    } else {
                        done.failed = true;
                    }
                }
            }
            LineTo::Leave(l) => match from {
                LayerLine::Shown { rect, came_in } if (rect, came_in) == (l.rect, l.came_in) => {
                    log("fade_out", "leave", None);
                    let curve = l.curve();
                    let elapsed = l.since.elapsed();
                    self.stack.fade_highlight(&curve, elapsed)?;
                    let left = Duration::from_secs_f64(curve.duration).saturating_sub(elapsed);
                    self.line.state = LayerLine::Leaving {
                        rect,
                        until: now + left,
                    };
                    done.changed = true;
                }
                LayerLine::Shown { .. } => {
                    log("hide", "taken_back", None);
                    self.stack.hide_highlight()?;
                    self.line.state = LayerLine::None;
                    done.changed = true;
                }
                LayerLine::Leaving { .. } | LayerLine::None => {}
            },
            LineTo::TakenBack => {
                let reason = match from {
                    LayerLine::Shown { .. } => Some("taken_back"),
                    LayerLine::Leaving { .. } => Some("flown_on"),
                    LayerLine::None => None,
                };
                if let Some(reason) = reason {
                    log("hide", reason, None);
                    self.stack.hide_highlight()?;
                    self.line.state = LayerLine::None;
                    done.changed = true;
                }
            }
            LineTo::Keep => {
                if let LayerLine::Shown { rect, .. } = from
                    && std::mem::take(&mut self.line.repaint)
                {
                    log("repaint", "exit", Some(rect));
                    done.changed = true;
                    done.failed = self.paint_line(renderer, rect, look).is_err();
                }
            }
            LineTo::Exit => {
                if let LayerLine::Shown { rect, came_in } = from {
                    log("exit", "marks_leave", None);
                    let curve = line_leave(came_in, now);
                    self.stack.fade_highlight(&curve, Duration::ZERO)?;
                    self.line.state = LayerLine::Leaving {
                        rect,
                        until: now + Duration::from_secs_f64(curve.duration),
                    };
                    done.changed = true;
                }
            }
            LineTo::Hidden => {
                if from != LayerLine::None || self.line.painted.is_some() {
                    log("hidden", "overlay_hide", None);
                }
                self.stack.hide_highlight()?;
                self.line.state = LayerLine::None;
                self.line.repaint = false;
                // Cleared, then no memory kept.
                let _ = self.clear_line();
                if let Some(t) = &self.line.target {
                    t.trim_surface(&[])?;
                }
                done.changed = true;
            }
        }
        if done.failed {
            // The marks draw the line instead, from the next frame.
            log("failed", "paint", None);
            self.stack.hide_highlight()?;
            self.line.state = LayerLine::None;
            self.line.repaint = false;
        }
        Ok(done)
    }

    /// Paints the line over `rect` (virtual-screen pixels) at its final look into the
    /// layer, made the first time, in the parts it covers alone, after clearing the pixels
    /// of any other line the layer holds; the layer keeps no memory for the rest.
    fn paint_line(&mut self, renderer: &Renderer, rect: Rect, look: LineLook) -> Result<(), ()> {
        self.paint_line_into(renderer, rect, look).map_err(|e| {
            warn!("overlay: the highlight layer failed, the marks draw the line: {e}");
        })
    }

    fn paint_line_into(
        &mut self,
        renderer: &Renderer,
        rect: Rect,
        look: LineLook,
    ) -> Result<(), WinError> {
        let size = self.marks.target.size();
        let window = rect.translate(-self.monitor.bounds.left, -self.monitor.bounds.top);
        if self.line.target.is_none() {
            self.line.target = Some(renderer.highlight_target(&self.stack)?);
        }
        if self.line.painted != Some((window, look.scale)) {
            self.clear_line()?;
        }
        // Whatever fails from here, these parts may hold pixels.
        self.line.painted = Some((window, look.scale));
        let Some(target) = self.line.target.as_mut() else {
            return Ok(());
        };
        let areas = line_areas(window, look.scale, size);
        for a in &areas {
            let mut p = target.begin_area(*a)?;
            p.clear([0, 0, 0, 0]);
            paint_highlight(&mut p, window, look.scale, look.dim, look.dark);
            p.finish()?;
        }
        target.trim_surface(&areas)
    }

    /// Clears the pixels of the line the layer holds, if any.
    fn clear_line(&mut self) -> Result<(), WinError> {
        let size = self.marks.target.size();
        let (Some((old, scale)), Some(target)) =
            (self.line.painted.take(), self.line.target.as_mut())
        else {
            return Ok(());
        };
        for a in line_areas(old, scale, size) {
            let mut p = target.begin_area(a)?;
            p.clear([0, 0, 0, 0]);
            p.finish()?;
        }
        Ok(())
    }
}

/// Where the line over `window` (window pixels) paints at `scale`, inside a layer of `size`.
fn line_areas(window: Rect, scale: u32, size: Size) -> Vec<Rect> {
    let bounds = Rect {
        left: 0,
        top: 0,
        right: size.w as i32,
        bottom: size.h as i32,
    };
    highlight_areas(window, scale)
        .into_iter()
        .filter_map(|a| a.intersect(&bounds))
        .filter(|a| !a.is_empty())
        .collect()
}
