//! The rectangle selection line's one drawer on the selection layer of one overlay window
//! ([`Layers`]), between the highlight layer and the marks swap chain.
//!
//! [`visual_order`] lists the six visual groups under [`Layers::selection`]
//! in painting order, from the base to the snapped corner bracket.
//!
//! Moving, resizing or jumping a rectangle updates only piece clips and transforms in the
//! same [`Layers::commit`] as [`Layers::set_bands`], so the selection outline and the dim
//! bands always change in the exact same compositor frame with zero Direct2D painting.

use snip_geometry::{Rect, RectF, Size};
use snip_win::WinError;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectComposition::IDCompositionVisual;

use super::zone_line::{Template, attach_pieces, pieces, set_pieces, square};
use super::{Layers, Renderer, Target, Targets, win};
use crate::overlay::{
    HandlesTemplate, LinePiece, LineTemplate, SelectionDashSpec, SelectionHandlePieces,
    SelectionLineView, SelectionSnapPieces, SelectionSnapTemplate, handles_template_for,
    line_pieces, paint_dash_strip, paint_selection_base, paint_selection_handles,
    paint_selection_snap, selection_base_template, selection_base_template_for,
    selection_dash_pieces, selection_dash_spec, selection_handle_pieces, selection_snap_pieces,
    selection_snap_template,
};

/// The rectangle selection line of one overlay window ([`Renderer::selection_line`]).
pub struct SelectionLine {
    base_pieces: Group<8>,
    dash_pieces: Group<4>,
    handle_pieces: Group<16, SelectionHandlePieces>,
    snap_pieces: Group<7, SelectionSnapPieces>,
    // A tiny standing selection at high DPI must never evict the warmed standard base.
    base: Option<Template<LineTemplate, BaseLook>>,
    base_tiny: Option<Template<LineTemplate, BaseLook>>,
    base_bound_tiny: Option<bool>,
    dashes: Option<DashSurfaces>,
    handles: Option<Template<HandlesTemplate, HandlesLook>>,
    snap: Option<Template<SelectionSnapTemplate, ()>>,
    placed: Option<Rect>,
    /// How many paint passes repainted at least one template surface, for tests.
    paints: u32,
    /// The window's targets, last ([`Targets`]).
    _targets: Targets,
}

/// Base look:
/// `(scale, dim_bits, dark, thin, shadow, outline_opacity_bits, template_window_size)`.
type BaseLook = (u32, u32, bool, bool, bool, u32, Size);

/// Look key for [`DashSurfaces`]: `(width, dash, gap, alpha, monitor_size)`.
type DashLook = (u32, u32, u32, u8, Size);

struct DashSurfaces {
    horiz: Target,
    vert: Target,
    look: Option<DashLook>,
}

/// Handle look:
/// `(scale, thin, grow_bits, opacity_bits, template_window_size)`.
type HandlesLook = (u32, bool, u32, u32, Size);

struct Group<const N: usize, P = [LinePiece; N]> {
    visuals: [IDCompositionVisual; N],
    placed: Option<P>,
    // Hiding the parent resets placement but a child can still have a nonempty clip.
    shown: bool,
}

impl<const N: usize, P: PartialEq> Group<N, P> {
    fn new(layers: &Layers) -> Result<Self, WinError> {
        Ok(Self {
            visuals: pieces(layers)?,
            placed: None,
            shown: false,
        })
    }

    fn place(
        &mut self,
        next: P,
        get: impl Fn(&P, usize) -> (&LinePiece, &'static str),
    ) -> Result<bool, WinError> {
        if self.placed.as_ref() == Some(&next) {
            return Ok(false);
        }
        // After a partial update every property must be set on the next placement.
        let previous = self.placed.take();
        self.shown = true;
        set_pieces(&self.visuals, &next, previous.as_ref(), get)?;
        self.placed = Some(next);
        Ok(true)
    }

    fn clear(&mut self, what: &'static str) -> Result<bool, WinError> {
        if !self.shown {
            return Ok(false);
        }
        self.placed = None;
        for v in &self.visuals {
            // SAFETY: An empty clip hides a live child without discarding its binding.
            unsafe { v.SetClip2(&D2D_RECT_F::default()) }.map_err(win(what))?;
        }
        self.shown = false;
        Ok(true)
    }
}

impl Renderer {
    /// The rectangle selection line of the window `layers` belong to: its pieces on the
    /// selection layer, clipped empty until painted ([`SelectionLine::paint`]) and placed
    /// ([`SelectionLine::place`]).
    pub fn selection_line(&self, layers: &Layers) -> Result<SelectionLine, WinError> {
        self.dev().check()?;
        let line = SelectionLine {
            base_pieces: Group::new(layers)?,
            dash_pieces: Group::new(layers)?,
            handle_pieces: Group::new(layers)?,
            snap_pieces: Group::new(layers)?,
            base: None,
            base_tiny: None,
            base_bound_tiny: None,
            dashes: None,
            handles: None,
            snap: None,
            placed: None,
            paints: 0,
            _targets: layers.targets.clone(),
        };
        attach_pieces(
            &layers.selection,
            line.visuals(),
            "render: the selection line's pieces",
        )?;
        Ok(line)
    }
}

impl SelectionLine {
    fn visuals(&self) -> impl Iterator<Item = &IDCompositionVisual> {
        visual_order(
            &self.base_pieces.visuals,
            &self.handle_pieces.visuals,
            &self.dash_pieces.visuals,
            &self.snap_pieces.visuals,
        )
    }

    /// Paints any of the selection line's template surfaces whose look changed for `view` at
    /// `scale_percent`, `dim`, `dark` and `monitor_size`. Unchanged surfaces do nothing (so
    /// dragging, resizing or jumping paints zero pixels). Returns `true` if any surface was
    /// painted.
    #[allow(
        clippy::too_many_arguments,
        reason = "selection look parameters mirror overlay painting"
    )]
    pub fn paint(
        &mut self,
        renderer: &Renderer,
        layers: &Layers,
        view: &SelectionLineView,
        scale_percent: u32,
        dim: f32,
        dark: bool,
        monitor_size: Size,
    ) -> Result<bool, WinError> {
        let mut painted = false;
        painted |= self.paint_base(renderer, layers, view, scale_percent, dim, dark)?;
        let spec = selection_dash_spec(
            scale_percent,
            view.thin,
            view.gap,
            view.step,
            view.outline_opacity,
        );
        painted |= self.paint_dashes(renderer, layers, &spec, monitor_size)?;
        if view.handles && view.handle_opacity > 0.0 {
            painted |= self.paint_handles(renderer, layers, view, scale_percent)?;
        }
        if view.handles && view.snap.is_some() {
            painted |= self.paint_snap(renderer, layers, view, scale_percent)?;
        }
        if painted {
            self.paints = self.paints.saturating_add(1);
        }
        Ok(painted)
    }

    fn paint_base(
        &mut self,
        renderer: &Renderer,
        layers: &Layers,
        view: &SelectionLineView,
        scale_percent: u32,
        dim: f32,
        dark: bool,
    ) -> Result<bool, WinError> {
        let standard = selection_base_template(scale_percent, view.thin);
        // On a dragging press (`!view.handles`), a transient 1×1..3×3 rect disappears on the
        // first mouse move; reuse the pre-warmed standard base directly so the press path
        // allocates and paints zero extra surfaces.
        let at = if view.handles {
            selection_base_template_for(scale_percent, view.thin, view.rect.size())
        } else {
            standard
        };
        let is_tiny = at.window != standard.window;
        let look = (
            scale_percent,
            dim.to_bits(),
            dark,
            view.thin,
            view.shadow,
            view.outline_opacity.to_bits(),
            at.window.size(),
        );
        let slot = if is_tiny {
            &mut self.base_tiny
        } else {
            &mut self.base
        };
        let size = square(at);
        let rebind = self.base_bound_tiny != Some(is_tiny)
            && slot.as_ref().is_some_and(|s| s.target.size() == size);
        let b = Template::bind(
            slot,
            renderer,
            layers,
            &self.base_pieces.visuals,
            size,
            at,
            || {
                self.placed = None;
                self.base_pieces.placed = None;
                self.base_bound_tiny = None;
            },
        )?;
        if rebind {
            // A cached surface can be ready but no longer bound. A partial rebind leaves
            // neither base trustworthy, even if the next frame switches back.
            self.base_bound_tiny = None;
            self.base_pieces.placed = None;
            let Some(layer) = &b.target.surface else {
                unreachable!()
            };
            let surface = &layer.surface;
            for vis in &self.base_pieces.visuals {
                // SAFETY: Live visual and cached virtual surface of the same device.
                unsafe { vis.SetContent(surface) }
                    .map_err(win("render: SelectionLine rebind base"))?;
            }
        }
        self.base_bound_tiny = Some(is_tiny);
        b.paint(at, look, |p| {
            paint_selection_base(
                p,
                at.window,
                scale_percent,
                dim,
                dark,
                view.thin,
                view.shadow,
                view.outline_opacity,
            )
        })
    }

    fn paint_dashes(
        &mut self,
        renderer: &Renderer,
        layers: &Layers,
        spec: &SelectionDashSpec,
        monitor_size: Size,
    ) -> Result<bool, WinError> {
        let horiz_size = Size {
            w: monitor_size.w.saturating_add(spec.period).max(1),
            h: spec.width.max(1),
        };
        let vert_size = Size {
            w: spec.width.max(1),
            h: monitor_size.h.saturating_add(spec.period).max(1),
        };
        let look = (spec.width, spec.dash, spec.gap, spec.alpha, monitor_size);
        let d = match &mut self.dashes {
            Some(d) if d.horiz.size() == horiz_size && d.vert.size() == vert_size => d,
            slot => {
                *slot = None;
                self.placed = None;
                self.dash_pieces.placed = None;
                let [top, right, bottom, left] = &self.dash_pieces.visuals;
                let (horiz, _) = renderer.virtual_surface_target(
                    layers,
                    horiz_size,
                    &[top.clone(), bottom.clone()],
                )?;
                let (vert, _) = renderer.virtual_surface_target(
                    layers,
                    vert_size,
                    &[right.clone(), left.clone()],
                )?;
                slot.insert(DashSurfaces {
                    horiz,
                    vert,
                    look: None,
                })
            }
        };
        if d.look == Some(look) {
            return Ok(false);
        }
        upload_dashes(&mut d.look, look, |horizontal| {
            let target = if horizontal {
                &mut d.horiz
            } else {
                &mut d.vert
            };
            let size = target.size();
            let len = if horizontal { size.w } else { size.h };
            let img = renderer.image(&paint_dash_strip(horizontal, spec, len))?;
            let full = Rect {
                right: size.w as i32,
                bottom: size.h as i32,
                ..Rect::default()
            };
            let mut p = target.begin()?;
            p.clear([0, 0, 0, 0]);
            p.bitmap_nearest(&img, full, RectF::from(full));
            p.finish()
        })?;
        Ok(true)
    }

    fn paint_handles(
        &mut self,
        renderer: &Renderer,
        layers: &Layers,
        view: &SelectionLineView,
        scale_percent: u32,
    ) -> Result<bool, WinError> {
        let at = handles_template_for(scale_percent, view.thin, view.handle_grow, view.rect.size());
        let look = (
            scale_percent,
            view.thin,
            view.handle_grow.to_bits(),
            view.handle_opacity.to_bits(),
            at.window.size(),
        );
        let h = Template::bind(
            &mut self.handles,
            renderer,
            layers,
            &self.handle_pieces.visuals,
            at.size,
            at,
            || {
                self.placed = None;
                self.handle_pieces.placed = None;
            },
        )?;
        h.paint(at, look, |p| {
            paint_selection_handles(p, &at, view.handle_opacity)
        })
    }

    fn paint_snap(
        &mut self,
        renderer: &Renderer,
        layers: &Layers,
        view: &SelectionLineView,
        scale_percent: u32,
    ) -> Result<bool, WinError> {
        let Some(at) = selection_snap_template(scale_percent, view) else {
            return Ok(false);
        };
        let s = Template::bind(
            &mut self.snap,
            renderer,
            layers,
            &self.snap_pieces.visuals,
            at.size,
            at,
            || {
                self.placed = None;
                self.snap_pieces.placed = None;
            },
        )?;
        if s.at.look_key() != at.look_key() {
            s.look = None;
        }
        s.paint(at, (), |p| paint_selection_snap(p, &at))
    }

    /// Places the selection line round `local_rect` (window pixels) for `view` from the next
    /// [`Layers::commit`], painting nothing. Paint first ([`SelectionLine::paint`]).
    /// Returns `true` when any visual property changed.
    pub fn place(
        &mut self,
        layers: &Layers,
        view: &SelectionLineView,
        local_rect: Rect,
        scale_percent: u32,
        monitor_size: Size,
    ) -> Result<bool, WinError> {
        let base = match self.base_bound_tiny {
            Some(true) => &self.base_tiny,
            Some(false) => &self.base,
            None => return Ok(false),
        };
        let Some(base) = base else { return Ok(false) };
        let visible = !local_rect.is_empty();
        let base = if visible {
            line_pieces(&base.at, local_rect)
        } else {
            [LinePiece::empty(); 8]
        };
        let mut changed = self
            .base_pieces
            .place(base, |p, i| (&p[i], "render: SelectionLine::place (base)"))?;
        let spec = selection_dash_spec(
            scale_percent,
            view.thin,
            view.gap,
            view.step,
            view.outline_opacity,
        );
        changed |= self.dash_pieces.place(
            selection_dash_pieces(&spec, local_rect, monitor_size),
            |p, i| (&p[i], "render: SelectionLine::place (dashes)"),
        )?;
        if visible && view.handles && view.handle_opacity > 0.0 {
            if let Some(h) = &self.handles {
                changed |= self.handle_pieces.place(
                    selection_handle_pieces(&h.at, local_rect),
                    |p, i| {
                        if i < 8 {
                            (&p.halo[i], "render: SelectionLine::place (handle halo)")
                        } else {
                            (
                                &p.white[i - 8],
                                "render: SelectionLine::place (handle white)",
                            )
                        }
                    },
                )?;
            }
        } else {
            changed |= self
                .handle_pieces
                .clear("render: SelectionLine::place (clear handles)")?;
        }
        if visible
            && view.handles
            && view.snap.is_some()
            && let Some(s) = self.snap.as_ref().filter(|s| s.look.is_some())
        {
            changed |=
                self.snap_pieces
                    .place(selection_snap_pieces(&s.at, local_rect), |p, i| {
                        if i < 6 {
                            (&p.edges[i], "render: SelectionLine::place (snap edges)")
                        } else {
                            (&p.bracket, "render: SelectionLine::place (snap bracket)")
                        }
                    })?;
        } else {
            changed |= self
                .snap_pieces
                .clear("render: SelectionLine::place (clear snap)")?;
        }
        self.placed = visible.then_some(local_rect);
        #[cfg(any(test, feature = "test-support"))]
        layers.note_selection_placed(self.placed);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = layers;
        Ok(changed)
    }

    /// How many paint passes repainted at least one template surface, for tests.
    pub fn paints(&self) -> u32 {
        self.paints
    }

    /// Where the selection line is placed (window pixels), if it is.
    pub fn placed(&self) -> Option<Rect> {
        self.placed
    }

    /// Whether the base and dash surfaces are currently painted (ready to place without
    /// drawing).
    pub fn is_painted(&self) -> bool {
        self.base.as_ref().is_some_and(|b| b.look.is_some())
            && self.dashes.as_ref().is_some_and(|d| d.look.is_some())
    }

    /// Clears cached placement while keeping painted template surfaces warm across captures
    /// until [`SelectionLine::release`] drops them on idle.
    pub fn hide(&mut self) {
        self.placed = None;
        self.base_pieces.placed = None;
        self.dash_pieces.placed = None;
        self.handle_pieces.placed = None;
        self.snap_pieces.placed = None;
    }

    /// Marks every template surface as unknown (e.g. theme or DPI change) so it repaints
    /// before showing next.
    pub fn forget(&mut self) {
        if let Some(b) = &mut self.base {
            b.look = None;
        }
        if let Some(b) = &mut self.base_tiny {
            b.look = None;
        }
        if let Some(d) = &mut self.dashes {
            d.look = None;
        }
        if let Some(h) = &mut self.handles {
            h.look = None;
        }
        if let Some(s) = &mut self.snap {
            s.look = None;
        }
        self.hide();
    }

    /// Releases every virtual surface, Direct2D target/context, scratch buffer, and child
    /// visual binding on idle. Returns `Ok(true)` so callers commit the visual tree update.
    pub fn release(&mut self, layers: &Layers) -> Result<bool, WinError> {
        self.hide();
        self.base_bound_tiny = None;
        let dashes = self.dashes.take();
        for target in [
            self.base.take().as_ref().map(|b| &b.target),
            self.base_tiny.take().as_ref().map(|b| &b.target),
            dashes.as_ref().map(|d| &d.horiz),
            dashes.as_ref().map(|d| &d.vert),
            self.handles.take().as_ref().map(|h| &h.target),
            self.snap.take().as_ref().map(|s| &s.target),
        ]
        .into_iter()
        .flatten()
        {
            let _ = target.trim_surface(&[]);
        }
        self.handle_pieces.shown = false;
        self.snap_pieces.shown = false;
        for visual in self.visuals() {
            // SAFETY: plain calls on live visuals of this device.
            unsafe {
                let _ = visual.SetContent(None::<&windows::core::IUnknown>);
                let _ = visual.SetClip2(&D2D_RECT_F::default());
            }
        }
        // SAFETY: plain call on a live visual of this device; detaches all 35 piece visuals
        // so dropping `SelectionLine` frees them completely.
        unsafe {
            let _ = layers.selection.RemoveAllVisuals();
        }
        layers.hide_selection()?;
        Ok(true)
    }
}

// The handle halos sit below the dashes. White handles cover the luminous edges,
// but the accent bracket must still be visible on top of them.
fn visual_order<'a, V>(
    base: &'a [V; 8],
    handles: &'a [V; 16],
    dashes: &'a [V; 4],
    snap: &'a [V; 7],
) -> impl Iterator<Item = &'a V> {
    let (halo, white) = handles.split_at(8);
    let (edges, bracket) = snap.split_at(6);
    base.iter()
        .chain(halo)
        .chain(dashes)
        .chain(edges)
        .chain(white)
        .chain(bracket)
}

fn upload_dashes<K, E>(
    look: &mut Option<K>,
    next: K,
    mut upload: impl FnMut(bool) -> Result<(), E>,
) -> Result<(), E> {
    *look = None;
    upload(true)?;
    upload(false)?;
    *look = Some(next);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_dash_failure_leaves_neither_strip_ready() {
        let mut look = Some(1);
        let mut calls = Vec::new();
        let result = upload_dashes(&mut look, 2, |horizontal| {
            calls.push(horizontal);
            horizontal.then_some(()).ok_or("vertical failed")
        });
        assert_eq!(result, Err("vertical failed"));
        assert_eq!(calls, [true, false]);
        assert_eq!(look, None);
        let retry = upload_dashes(&mut look, 2, |horizontal| {
            calls.push(horizontal);
            Ok::<_, ()>(())
        });
        assert_eq!(retry, Ok(()));
        assert_eq!(calls, [true, false, true, false]);
        assert_eq!(look, Some(2));
    }

    #[test]
    fn snap_edges_go_under_white_handles_and_bracket_above() {
        let order: Vec<_> = visual_order(b"bbbbbbbb", b"hhhhhhhhwwwwwwww", b"dddd", b"eeeeeea")
            .copied()
            .collect();
        assert_eq!(order, b"bbbbbbbbhhhhhhhhddddeeeeeewwwwwwwwa".as_slice());
    }
}
