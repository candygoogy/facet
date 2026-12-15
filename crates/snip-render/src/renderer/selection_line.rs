//! The rectangle selection line's one drawer on the selection layer of one overlay window
//! ([`Layers`]), between the highlight layer and the marks swap chain.
//!
//! It keeps six visual groups under [`Layers::selection`] in exact painting order:
//! 1. `base_pieces` (8 visuals): the cutout lift shadow and solid dark outline halo from one
//!    small template surface ([`selection_base_template_for`], [`line_pieces`]).
//! 2. `handle_halo_pieces` (8 visuals): the corner brackets' and side pills' dark halo, below
//!    the white dashes ([`handles_template_for`], [`selection_handle_pieces`]).
//! 3. `dash_pieces` (4 visuals): the top, right, bottom and left dashed white edges, sliced
//!    from one horizontal and one vertical dash strip ([`paint_dash_strip`],
//!    [`selection_dash_pieces`]).
//! 4. `snap_edge_pieces` (6 visuals): luminous magnetic snap edge 3-slices (vertical + horizontal),
//!    above the white dashes and strictly below the single white handle pass.
//! 5. `handle_white_pieces` (8 visuals): the single white pass of corner brackets and side pills.
//! 6. `snap_bracket_piece` (1 visual): the active snapped corner's accent bracket arm(s), above
//!    the white handle pass.
//!
//! Moving, resizing or jumping a rectangle updates only piece clips and transforms in the
//! same [`Layers::commit`] as [`Layers::set_bands`], so the selection outline and the dim
//! bands always change in the exact same compositor frame with zero Direct2D painting.

use snip_geometry::{Rect, RectF, Size};
use snip_win::WinError;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionSurface, IDCompositionVirtualSurface, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::core::Interface;

use super::zone_line::set_piece;
use super::{Layers, Renderer, SurfaceLayer, Target, win};
use crate::overlay::{
    HandlesTemplate, LinePiece, LineTemplate, SelectionDashSpec, SelectionHandlePieces,
    SelectionLineView, SelectionSnapPieces, SelectionSnapTemplate, handles_template_for,
    line_pieces, paint_dash_strip, paint_selection_base, paint_selection_handles,
    paint_selection_snap, selection_base_template_for, selection_dash_pieces, selection_dash_spec,
    selection_handle_pieces, selection_snap_pieces, selection_snap_template,
};

/// The rectangle selection line of one overlay window ([`Renderer::selection_line`]).
pub struct SelectionLine {
    /// Base (cutout shadow + outline dark halo), in [`line_pieces`] order.
    base_pieces: [IDCompositionVisual; 8],
    /// Handle dark halos (4 corners + 4 pills/bridges), below the dashed white line.
    handle_halo_pieces: [IDCompositionVisual; 8],
    /// Dashed white outline (`[top, right, bottom, left]`).
    dash_pieces: [IDCompositionVisual; 4],
    /// Luminous magnetic snap edges (3 vertical + 3 horizontal), below white handles.
    snap_edge_pieces: [IDCompositionVisual; 6],
    /// Handle white strokes/fills (4 corners + 4 pills/bridges), above the snapped edges.
    handle_white_pieces: [IDCompositionVisual; 8],
    /// Active snapped corner's accent bracket arm(s), above the white handles.
    snap_bracket_piece: IDCompositionVisual,
    /// Base template surface and what it holds.
    base: Option<BaseSurface>,
    /// Horizontal and vertical dash strip surfaces and what they hold.
    dashes: Option<DashSurfaces>,
    /// Handles template surface and what it holds (allocated lazily on first `handles: true`).
    handles: Option<HandlesSurface>,
    /// Snap highlight template surface (allocated lazily on first snapped standing resize).
    snap: Option<SnapSurface>,
    /// Last placed rectangle (window pixels), cleared when surfaces repaint or hidden.
    placed: Option<Rect>,
    /// Last applied base piece clips/transforms, to skip unchanged COM calls.
    placed_base: Option<[LinePiece; 8]>,
    /// Last applied dash piece clips/transforms, to skip unchanged COM calls.
    placed_dashes: Option<[LinePiece; 4]>,
    /// Last applied handle piece clips/transforms (`None` when handles are hidden or reset).
    placed_handles: Option<SelectionHandlePieces>,
    /// Last applied snap piece clips/transforms (`None` when unsnapped or reset).
    placed_snap: Option<SelectionSnapPieces>,
    /// Whether any handle visual may currently carry a non-empty clip.
    handles_shown: bool,
    /// Whether any snap visual may currently carry a non-empty clip.
    snap_shown: bool,
}

/// Look key for [`BaseSurface`]:
/// `(scale, dim_bits, dark, thin, shadow, outline_opacity_bits, template_window_size)`.
type BaseLook = (u32, u32, bool, bool, bool, u32, Size);

struct BaseSurface {
    target: Target,
    at: LineTemplate,
    look: Option<BaseLook>,
}

/// Look key for [`DashSurfaces`]: `(width, dash, gap, alpha, monitor_size)`.
type DashLook = (u32, u32, u32, u8, Size);

struct DashSurfaces {
    horiz: Target,
    vert: Target,
    horiz_size: Size,
    vert_size: Size,
    look: Option<DashLook>,
}

/// Look key for [`HandlesSurface`]:
/// `(scale, thin, grow_bits, opacity_bits, template_window_size)`.
type HandlesLook = (u32, bool, u32, u32, Size);

struct HandlesSurface {
    target: Target,
    at: HandlesTemplate,
    look: Option<HandlesLook>,
}

struct SnapSurface {
    target: Target,
    at: SelectionSnapTemplate,
    painted: bool,
}

const EMPTY_PIECE: LinePiece = LinePiece {
    clip: Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    },
    scale: (1, 1),
    offset: (0, 0),
};

impl Renderer {
    /// The rectangle selection line of the window `layers` belong to: its pieces on the
    /// selection layer, clipped empty until painted ([`SelectionLine::paint`]) and placed
    /// ([`SelectionLine::place`]).
    pub fn selection_line(&self, layers: &Layers) -> Result<SelectionLine, WinError> {
        self.dev().check()?;
        let visual = || {
            // SAFETY: a plain call on a live device.
            unsafe { layers.device.CreateVisual() }.map_err(win("render: CreateVisual"))
        };
        let make8 = || -> Result<[IDCompositionVisual; 8], WinError> {
            Ok([
                visual()?,
                visual()?,
                visual()?,
                visual()?,
                visual()?,
                visual()?,
                visual()?,
                visual()?,
            ])
        };
        let base_pieces = make8()?;
        let handle_halo_pieces = make8()?;
        let dash_pieces = [visual()?, visual()?, visual()?, visual()?];
        let snap_edge_pieces = [
            visual()?,
            visual()?,
            visual()?,
            visual()?,
            visual()?,
            visual()?,
        ];
        let handle_white_pieces = make8()?;
        let snap_bracket_piece = visual()?;
        for p in base_pieces
            .iter()
            .chain(&handle_halo_pieces)
            .chain(&dash_pieces)
            .chain(&snap_edge_pieces)
            .chain(&handle_white_pieces)
            .chain(std::iter::once(&snap_bracket_piece))
        {
            // SAFETY: plain calls on live objects of one device. Children added in z-order:
            // base (shadow + outline halo) -> handle halo -> white dashes -> snap edges ->
            // handle white (single pass) -> snap accent bracket.
            unsafe {
                p.SetClip2(&D2D_RECT_F::default()).and_then(|()| {
                    layers
                        .selection
                        .AddVisual(p, false, None::<&IDCompositionVisual>)
                })
            }
            .map_err(win("render: the selection line's pieces"))?;
        }
        Ok(SelectionLine {
            base_pieces,
            handle_halo_pieces,
            dash_pieces,
            snap_edge_pieces,
            handle_white_pieces,
            snap_bracket_piece,
            base: None,
            dashes: None,
            handles: None,
            snap: None,
            placed: None,
            placed_base: None,
            placed_dashes: None,
            placed_handles: None,
            placed_snap: None,
            handles_shown: false,
            snap_shown: false,
        })
    }
}

/// Creates a premultiplied-BGRA virtual surface of `size` on `layers.device`, binds it as
/// the content of every visual in `visuals`, and wraps it in a [`Target`].
fn make_virtual_surface(
    renderer: &Renderer,
    layers: &Layers,
    size: Size,
    visuals: &[IDCompositionVisual],
) -> Result<Target, WinError> {
    let size = Size {
        w: size.w.max(1),
        h: size.h.max(1),
    };
    // SAFETY: plain calls on live objects of one device.
    let (virtual_surface, surface): (IDCompositionVirtualSurface, IDCompositionSurface) = unsafe {
        let v = layers
            .device
            .CreateVirtualSurface(
                size.w,
                size.h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )
            .map_err(win("render: CreateVirtualSurface"))?;
        let s: IDCompositionSurface = v.cast().map_err(win("render: IDCompositionSurface"))?;
        for vis in visuals {
            vis.SetContent(&s)
                .map_err(win("render: IDCompositionVisual::SetContent"))?;
        }
        (v, s)
    };
    let ctx = renderer.context()?;
    renderer.surface_target(
        ctx,
        size,
        SurfaceLayer {
            device: layers.device.clone(),
            visual: visuals[0].clone(),
            surface,
            opaque: false,
            drawing: None,
            area: None,
            origin: None,
            trim: Some(virtual_surface),
        },
    )
}

impl SelectionLine {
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
        let at = selection_base_template_for(scale_percent, view.thin, view.rect.size());
        let look = Some((
            scale_percent,
            dim.to_bits(),
            dark,
            view.thin,
            view.shadow,
            view.outline_opacity.to_bits(),
            at.window.size(),
        ));
        if self
            .base
            .as_ref()
            .is_some_and(|b| b.at.size == at.size && b.look == look)
        {
            return Ok(false);
        }
        if self.base.as_ref().is_none_or(|b| b.at.size != at.size) {
            self.base = None;
            self.placed = None;
            self.placed_base = None;
            let side = at.size.max(1) as u32;
            let target = make_virtual_surface(
                renderer,
                layers,
                Size { w: side, h: side },
                &self.base_pieces,
            )?;
            self.base = Some(BaseSurface {
                target,
                at,
                look: None,
            });
        }
        let Some(b) = self.base.as_mut() else {
            return Ok(false);
        };
        b.look = None;
        b.at = at;
        let mut p = b.target.begin()?;
        p.clear([0, 0, 0, 0]);
        paint_selection_base(
            &mut p,
            at.window,
            scale_percent,
            dim,
            dark,
            view.thin,
            view.shadow,
            view.outline_opacity,
        );
        p.finish()?;
        b.look = look;
        Ok(true)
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
        let look = Some((spec.width, spec.dash, spec.gap, spec.alpha, monitor_size));
        if self.dashes.as_ref().is_some_and(|d| {
            d.horiz_size == horiz_size && d.vert_size == vert_size && d.look == look
        }) {
            return Ok(false);
        }
        if self
            .dashes
            .as_ref()
            .is_none_or(|d| d.horiz_size != horiz_size || d.vert_size != vert_size)
        {
            self.dashes = None;
            self.placed = None;
            self.placed_dashes = None;
            let horiz = make_virtual_surface(
                renderer,
                layers,
                horiz_size,
                &[self.dash_pieces[0].clone(), self.dash_pieces[2].clone()],
            )?;
            let vert = make_virtual_surface(
                renderer,
                layers,
                vert_size,
                &[self.dash_pieces[1].clone(), self.dash_pieces[3].clone()],
            )?;
            self.dashes = Some(DashSurfaces {
                horiz,
                vert,
                horiz_size,
                vert_size,
                look: None,
            });
        }
        let Some(d) = self.dashes.as_mut() else {
            return Ok(false);
        };
        d.look = None;
        let upload = |target: &mut Target, horizontal: bool, size: Size| -> Result<(), WinError> {
            let len = if horizontal { size.w } else { size.h };
            let bmp = paint_dash_strip(horizontal, spec, len);
            let img = renderer.image(&bmp)?;
            let full = Rect {
                left: 0,
                top: 0,
                right: size.w as i32,
                bottom: size.h as i32,
            };
            let mut p = target.begin()?;
            p.clear([0, 0, 0, 0]);
            p.bitmap_nearest(&img, full, RectF::from(full));
            p.finish()
        };
        upload(&mut d.horiz, true, horiz_size)?;
        upload(&mut d.vert, false, vert_size)?;
        d.look = look;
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
        let look = Some((
            scale_percent,
            view.thin,
            view.handle_grow.to_bits(),
            view.handle_opacity.to_bits(),
            at.window.size(),
        ));
        if self
            .handles
            .as_ref()
            .is_some_and(|h| h.at.size == at.size && h.look == look)
        {
            return Ok(false);
        }
        if self.handles.as_ref().is_none_or(|h| h.at.size != at.size) {
            self.handles = None;
            self.placed = None;
            self.placed_handles = None;
            let mut visuals = Vec::with_capacity(16);
            visuals.extend(self.handle_halo_pieces.iter().cloned());
            visuals.extend(self.handle_white_pieces.iter().cloned());
            let target = make_virtual_surface(renderer, layers, at.size, &visuals)?;
            self.handles = Some(HandlesSurface {
                target,
                at,
                look: None,
            });
        }
        let Some(h) = self.handles.as_mut() else {
            return Ok(false);
        };
        h.look = None;
        h.at = at;
        let mut p = h.target.begin()?;
        p.clear([0, 0, 0, 0]);
        paint_selection_handles(&mut p, &at, view.handle_opacity);
        p.finish()?;
        h.look = look;
        Ok(true)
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
        if self
            .snap
            .as_ref()
            .is_some_and(|s| s.painted && s.at.size == at.size && s.at.look_key() == at.look_key())
        {
            return Ok(false);
        }
        if self.snap.as_ref().is_none_or(|s| s.at.size != at.size) {
            self.snap = None;
            self.placed = None;
            self.placed_snap = None;
            let mut visuals = Vec::with_capacity(7);
            visuals.extend(self.snap_edge_pieces.iter().cloned());
            visuals.push(self.snap_bracket_piece.clone());
            let target = make_virtual_surface(renderer, layers, at.size, &visuals)?;
            self.snap = Some(SnapSurface {
                target,
                at,
                painted: false,
            });
        }
        let Some(s) = self.snap.as_mut() else {
            return Ok(false);
        };
        s.painted = false;
        s.at = at;
        let mut p = s.target.begin()?;
        p.clear([0, 0, 0, 0]);
        paint_selection_snap(&mut p, &at);
        p.finish()?;
        s.painted = true;
        Ok(true)
    }

    /// Places the selection line round `local_rect` (window pixels) for `view` from the next
    /// [`Layers::commit`], painting nothing. Paint first ([`SelectionLine::paint`]).
    /// Returns `true` when any visual property changed.
    pub fn place(
        &mut self,
        view: &SelectionLineView,
        local_rect: Rect,
        scale_percent: u32,
        monitor_size: Size,
    ) -> Result<bool, WinError> {
        let Some(base) = &self.base else {
            return Ok(false);
        };
        let mut changed = false;

        let base_pieces = if local_rect.is_empty() {
            [EMPTY_PIECE; 8]
        } else {
            line_pieces(&base.at, local_rect)
        };
        if self.placed_base.as_ref() != Some(&base_pieces) {
            let prev = self.placed_base.take();
            for (i, (visual, piece)) in self.base_pieces.iter().zip(&base_pieces).enumerate() {
                set_piece(visual, piece, prev.as_ref().map(|old| &old[i]))
                    .map_err(win("render: SelectionLine::place (base)"))?;
            }
            self.placed_base = Some(base_pieces);
            changed = true;
        }

        let spec = selection_dash_spec(
            scale_percent,
            view.thin,
            view.gap,
            view.step,
            view.outline_opacity,
        );
        let dash_pieces = selection_dash_pieces(&spec, local_rect, monitor_size);
        if self.placed_dashes.as_ref() != Some(&dash_pieces) {
            let prev = self.placed_dashes.take();
            for (i, (visual, piece)) in self.dash_pieces.iter().zip(&dash_pieces).enumerate() {
                set_piece(visual, piece, prev.as_ref().map(|old| &old[i]))
                    .map_err(win("render: SelectionLine::place (dashes)"))?;
            }
            self.placed_dashes = Some(dash_pieces);
            changed = true;
        }

        if view.handles && view.handle_opacity > 0.0 && !local_rect.is_empty() {
            if let Some(h) = &self.handles {
                let handle_pieces = selection_handle_pieces(&h.at, local_rect);
                if self.placed_handles.as_ref() != Some(&handle_pieces) {
                    let prev = self.placed_handles.take();
                    self.handles_shown = true;
                    for (i, (visual, piece)) in self
                        .handle_halo_pieces
                        .iter()
                        .zip(&handle_pieces.halo)
                        .enumerate()
                    {
                        set_piece(visual, piece, prev.as_ref().map(|old| &old.halo[i]))
                            .map_err(win("render: SelectionLine::place (handle halo)"))?;
                    }
                    for (i, (visual, piece)) in self
                        .handle_white_pieces
                        .iter()
                        .zip(&handle_pieces.white)
                        .enumerate()
                    {
                        set_piece(visual, piece, prev.as_ref().map(|old| &old.white[i]))
                            .map_err(win("render: SelectionLine::place (handle white)"))?;
                    }
                    self.placed_handles = Some(handle_pieces);
                    changed = true;
                }
            }
        } else if self.handles_shown {
            self.placed_handles = None;
            for visual in self
                .handle_halo_pieces
                .iter()
                .chain(&self.handle_white_pieces)
            {
                // SAFETY: plain call on a live visual; empty clip hides the handle piece.
                unsafe { visual.SetClip2(&D2D_RECT_F::default()) }
                    .map_err(win("render: SelectionLine::place (clear handles)"))?;
            }
            self.handles_shown = false;
            changed = true;
        }

        if view.handles
            && view.snap.is_some()
            && !local_rect.is_empty()
            && let Some(s) = self.snap.as_ref().filter(|s| s.painted)
        {
            let snap_pieces = selection_snap_pieces(&s.at, local_rect);
            if self.placed_snap.as_ref() != Some(&snap_pieces) {
                let prev = self.placed_snap.take();
                self.snap_shown = true;
                for (i, (visual, piece)) in self
                    .snap_edge_pieces
                    .iter()
                    .zip(&snap_pieces.edges)
                    .enumerate()
                {
                    set_piece(visual, piece, prev.as_ref().map(|old| &old.edges[i]))
                        .map_err(win("render: SelectionLine::place (snap edges)"))?;
                }
                set_piece(
                    &self.snap_bracket_piece,
                    &snap_pieces.bracket,
                    prev.as_ref().map(|old| &old.bracket),
                )
                .map_err(win("render: SelectionLine::place (snap bracket)"))?;
                self.placed_snap = Some(snap_pieces);
                changed = true;
            }
        } else if self.snap_shown {
            self.placed_snap = None;
            for visual in self
                .snap_edge_pieces
                .iter()
                .chain(std::iter::once(&self.snap_bracket_piece))
            {
                // SAFETY: plain call on a live visual; empty clip hides the snap piece.
                unsafe { visual.SetClip2(&D2D_RECT_F::default()) }
                    .map_err(win("render: SelectionLine::place (clear snap)"))?;
            }
            self.snap_shown = false;
            changed = true;
        }

        self.placed = Some(local_rect);
        Ok(changed)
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
    /// until [`SelectionLine::release`] trims them on idle.
    pub fn hide(&mut self) {
        self.placed = None;
        self.placed_base = None;
        self.placed_dashes = None;
        self.placed_handles = None;
        self.placed_snap = None;
    }

    /// Marks every template surface as unknown (e.g. theme or DPI change) so it repaints
    /// before showing next.
    pub fn forget(&mut self) {
        if let Some(b) = &mut self.base {
            b.look = None;
        }
        if let Some(d) = &mut self.dashes {
            d.look = None;
        }
        if let Some(h) = &mut self.handles {
            h.look = None;
        }
        if let Some(s) = &mut self.snap {
            s.painted = false;
        }
        self.hide();
    }

    /// Trims every virtual surface to release its GPU memory on idle; repaints before showing
    /// next.
    pub fn release(&mut self) -> Result<(), WinError> {
        self.hide();
        if let Some(b) = &mut self.base {
            b.look = None;
            b.target.trim_surface(&[])?;
        }
        if let Some(d) = &mut self.dashes {
            d.look = None;
            d.horiz.trim_surface(&[])?;
            d.vert.trim_surface(&[])?;
        }
        if let Some(h) = &mut self.handles {
            h.look = None;
            h.target.trim_surface(&[])?;
        }
        if let Some(s) = &mut self.snap {
            s.painted = false;
            s.target.trim_surface(&[])?;
        }
        Ok(())
    }
}
