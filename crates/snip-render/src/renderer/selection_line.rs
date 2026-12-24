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
use super::{Layers, Renderer, SurfaceLayer, Target, Targets, win};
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
    /// Base template surface for standard (non-tiny) rectangles and what it holds.
    base: Option<BaseSurface>,
    /// Separate base template surface for standing rectangles narrower than the outline width
    /// (e.g. a 4×4 standing selection at >= 250% DPI), kept apart from `base` so it never evicts
    /// the pre-warmed standard base surface.
    base_tiny: Option<BaseSurface>,
    /// Whether `base_pieces` are currently bound to `base_tiny` (`true`) or `base` (`false`).
    base_bound_tiny: bool,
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
    /// How many paint passes repainted at least one template surface, for tests.
    paints: u32,
    /// How many times the standard base template was repainted, for tests.
    base_paints: u32,
    /// How many times the dash strips were repainted, for tests.
    dash_paints: u32,
    /// The window's targets, last ([`Targets`]).
    _targets: Targets,
}

/// Look key for [`BaseSurface`]:
/// `(scale, dim_bits, dark, thin, shadow, outline_opacity_bits, template_window_size)`.
type BaseLook = (u32, u32, bool, bool, bool, u32, Size);

struct BaseSurface {
    target: Target,
    surface: IDCompositionSurface,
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
            base_tiny: None,
            base_bound_tiny: false,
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
            paints: 0,
            base_paints: 0,
            dash_paints: 0,
            _targets: layers.targets.clone(),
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
) -> Result<(Target, IDCompositionSurface), WinError> {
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
    let target = renderer.surface_target(
        ctx,
        size,
        SurfaceLayer {
            device: layers.device.clone(),
            visual: visuals[0].clone(),
            surface: surface.clone(),
            opaque: false,
            drawing: None,
            area: None,
            origin: None,
            trim: Some(virtual_surface),
            #[cfg(any(test, feature = "test-support"))]
            commit_tracker: Some(layers.commit_tracker()),
            _targets: layers.targets.clone(),
        },
    )?;
    Ok((target, surface))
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
        let look = Some((
            scale_percent,
            dim.to_bits(),
            dark,
            view.thin,
            view.shadow,
            view.outline_opacity.to_bits(),
            at.window.size(),
        ));
        let slot = if is_tiny {
            &mut self.base_tiny
        } else {
            &mut self.base
        };
        let mut need_rebind = self.base_bound_tiny != is_tiny;
        let already_painted = slot
            .as_ref()
            .is_some_and(|b| b.at.size == at.size && b.look == look);
        if already_painted {
            if need_rebind && let Some(b) = slot.as_ref() {
                for vis in &self.base_pieces {
                    // SAFETY: plain call on live visual and surface of one device.
                    unsafe { vis.SetContent(&b.surface) }
                        .map_err(win("render: SelectionLine rebind base"))?;
                }
                self.base_bound_tiny = is_tiny;
                self.placed_base = None;
            }
            return Ok(false);
        }
        if slot.as_ref().is_none_or(|b| b.at.size != at.size) {
            *slot = None;
            self.placed = None;
            self.placed_base = None;
            let side = at.size.max(1) as u32;
            let (target, surface) = make_virtual_surface(
                renderer,
                layers,
                Size { w: side, h: side },
                &self.base_pieces,
            )?;
            *slot = Some(BaseSurface {
                target,
                surface,
                at,
                look: None,
            });
            self.base_bound_tiny = is_tiny;
            need_rebind = false;
        }
        let Some(b) = slot.as_mut() else {
            return Ok(false);
        };
        if need_rebind {
            for vis in &self.base_pieces {
                // SAFETY: plain call on live visual and surface of one device.
                unsafe { vis.SetContent(&b.surface) }
                    .map_err(win("render: SelectionLine rebind base"))?;
            }
            self.base_bound_tiny = is_tiny;
            self.placed_base = None;
        }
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
        if !is_tiny {
            self.base_paints = self.base_paints.saturating_add(1);
        }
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
            let (horiz, _) = make_virtual_surface(
                renderer,
                layers,
                horiz_size,
                &[self.dash_pieces[0].clone(), self.dash_pieces[2].clone()],
            )?;
            let (vert, _) = make_virtual_surface(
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
        self.dash_paints = self.dash_paints.saturating_add(1);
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
            let (target, _) = make_virtual_surface(renderer, layers, at.size, &visuals)?;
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
            let (target, _) = make_virtual_surface(renderer, layers, at.size, &visuals)?;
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
        layers: &Layers,
        view: &SelectionLineView,
        local_rect: Rect,
        scale_percent: u32,
        monitor_size: Size,
    ) -> Result<bool, WinError> {
        let active_base = if self.base_bound_tiny {
            self.base_tiny.as_ref()
        } else {
            self.base.as_ref()
        };
        let Some(base) = active_base else {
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

        self.placed = (!local_rect.is_empty()).then_some(local_rect);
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

    /// How many times the standard base template was repainted, for tests.
    pub fn base_paints(&self) -> u32 {
        self.base_paints
    }

    /// How many times the dash strips were repainted, for tests.
    pub fn dash_paints(&self) -> u32 {
        self.dash_paints
    }

    /// Whether any template surface/target is currently allocated, for tests.
    pub fn has_surfaces(&self) -> bool {
        self.base.is_some()
            || self.base_tiny.is_some()
            || self.dashes.is_some()
            || self.handles.is_some()
            || self.snap.is_some()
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

    /// Whether the standard base and dash surfaces are currently painted for `thin`.
    pub fn is_painted_for(&self, thin: bool) -> bool {
        self.base
            .as_ref()
            .is_some_and(|b| b.look.is_some_and(|l| l.3 == thin))
            && self.dashes.as_ref().is_some_and(|d| d.look.is_some())
    }

    /// Clears cached placement while keeping painted template surfaces warm across captures
    /// until [`SelectionLine::release`] drops them on idle.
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
            s.painted = false;
        }
        self.hide();
    }

    /// Releases every virtual surface, Direct2D target/context, scratch buffer, and child
    /// visual binding on idle. Returns `Ok(true)` so callers commit the visual tree update.
    pub fn release(&mut self, layers: &Layers) -> Result<bool, WinError> {
        self.hide();
        if let Some(mut b) = self.base.take() {
            let _ = b.target.trim_surface(&[]);
            b.target.trim();
        }
        if let Some(mut b) = self.base_tiny.take() {
            let _ = b.target.trim_surface(&[]);
            b.target.trim();
        }
        self.base_bound_tiny = false;
        if let Some(mut d) = self.dashes.take() {
            let _ = d.horiz.trim_surface(&[]);
            d.horiz.trim();
            let _ = d.vert.trim_surface(&[]);
            d.vert.trim();
        }
        if let Some(mut h) = self.handles.take() {
            let _ = h.target.trim_surface(&[]);
            h.target.trim();
        }
        if let Some(mut s) = self.snap.take() {
            let _ = s.target.trim_surface(&[]);
            s.target.trim();
        }
        self.handles_shown = false;
        self.snap_shown = false;
        for visual in self
            .base_pieces
            .iter()
            .chain(&self.handle_halo_pieces)
            .chain(&self.dash_pieces)
            .chain(&self.snap_edge_pieces)
            .chain(&self.handle_white_pieces)
            .chain(std::iter::once(&self.snap_bracket_piece))
        {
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

/// Replay the handle template cache off screen, isolating its paints from changes
/// to the dash strips. Check the proposed one-paint scale at the corner joint,
/// the most favourable pivot because it keeps the arms on the outline.
#[test]
#[ignore = "measurement of handle paints and a rejected compositor transform"]
fn handle_grow_paints_and_corner_coverage() -> Result<(), WinError> {
    use crate::{Backend, MARKS_FADE, MARKS_GROW, decelerate};

    let renderer = Renderer::new(Backend::Software)?;
    let size = Size { w: 440, h: 320 };
    let full = handles_template_for(100, false, 1.0, size);
    let mut reference = renderer.offscreen(full.size)?;
    let mut cached = renderer.offscreen(full.size)?;
    let mut scaled = renderer.offscreen(full.size)?;
    let paint = |target: &mut Target, at: &HandlesTemplate, opacity, count: &mut u32| {
        let mut p = target.begin()?;
        p.clear([0; 4]);
        paint_selection_handles(&mut p, at, opacity);
        p.finish()?;
        *count += 1;
        Ok::<(), WinError>(())
    };
    let (mut before, mut after) = (0, 0);
    paint(&mut cached, &full, 1.0, &mut after)?;
    let image = renderer.image(&cached.read_back()?)?;
    let mut previous: Option<HandlesLook> = None;
    for frame in 1u32..=40 {
        let elapsed = MARKS_GROW * frame / 40;
        let grow = decelerate(elapsed.as_secs_f32() / MARKS_GROW.as_secs_f32());
        let opacity = (elapsed.as_secs_f32() / MARKS_FADE.as_secs_f32()).min(1.0);
        let at = handles_template_for(100, false, grow, size);
        let look = (
            100,
            false,
            grow.to_bits(),
            opacity.to_bits(),
            at.window.size(),
        );
        if previous.replace(look) != Some(look) {
            paint(&mut reference, &at, opacity, &mut before)?;
        }
        // At one eighth of the duration the arms have grown halfway. Compare
        // the white pass alone, with a second sample at rest as a control.
        if frame != 5 && frame != 40 {
            continue;
        }
        let clip = selection_handle_pieces(&full, full.window).white[0].clip;
        // At 100% the 2 px outline puts the joint one pixel inside each edge.
        let x = full.corner_box + full.window.left + 1;
        let y = full.window.top + 1;
        let map = |v: i32, pivot: i32| pivot as f32 + (v - pivot) as f32 * grow;
        let dest = RectF {
            left: map(clip.left, x),
            top: map(clip.top, y),
            right: map(clip.right, x),
            bottom: map(clip.bottom, y),
        };
        let mut p = scaled.begin()?;
        p.clear([0; 4]);
        p.opacity(opacity, |p| p.bitmap_quick(&image, clip, dest));
        p.finish()?;
        // The outermost row of the horizontal arm, clear of the joint and cap.
        let alpha = |t: &Target| -> Result<u8, WinError> {
            t.read_back()?
                .pixel((x + 4) as u32, (y - 2) as u32)
                .map(|px| px[3])
                .ok_or(WinError::new("test: sample outside handle template", -1))
        };
        let (direct, transformed) = (alpha(&reference)?, alpha(&scaled)?);
        println!("frame {frame}, alpha {direct} vs {transformed}");
        assert!(direct.abs_diff((opacity * 255.0).round() as u8) <= 2);
        assert_eq!(direct.abs_diff(transformed) <= 2, frame == 40);
    }
    println!("handle template paints {before} vs {after}");
    assert_eq!((before, after), (40, 1));
    Ok(())
}
