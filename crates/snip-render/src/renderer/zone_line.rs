//! The zone line's one drawer: the line over the window or zone the pointer lights, on the
//! highlight layer of one overlay window ([`Layers`]), between the dim and the marks.
//!
//! It is eight visuals under that layer, each showing a piece of one small surface painted
//! once at the line's look ([`crate::line_template`]): the four corners as they are, and one
//! row or column of each edge stretched along it ([`crate::line_pieces`]). Placing the line
//! round another window sets the pieces' transforms and clips, which paints nothing, so it
//! can follow the line's flight frame by frame in the same commit as the light it lies on.
//! Its opacity and its scale while it comes in are the layer's, run by the compositor
//! ([`Layers::scale_highlight`], [`Layers::fade_highlight`]). Nothing else draws the line.

use snip_geometry::{Rect, Size};
use snip_win::WinError;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_BRUSH_PROPERTIES;
use windows::Win32::Graphics::DirectComposition::IDCompositionVisual;

use super::{Layers, Painter, Renderer, Target, Targets, win};
use crate::overlay::{LinePiece, LineTemplate, line_pieces, line_template, paint_highlight};

/// The zone line of one overlay window ([`Renderer::zone_line`]).
pub struct ZoneLine {
    /// Its pieces, children of the layers' highlight layer, in [`line_pieces`]' order.
    pieces: [IDCompositionVisual; 8],
    /// The surface the pieces show, once made, and what it holds.
    template: Option<Template<LineTemplate, ZoneLook>>,
    /// Where the pieces show the line now (window pixels); `None`: not placed since the
    /// template was painted.
    placed: Option<Rect>,
    /// The window's targets, last ([`Targets`]).
    _targets: Targets,
}

/// Scale, dim bits and dark theme. The whole zone template must match too.
type ZoneLook = (u32, u32, bool);

pub(super) fn pieces<const N: usize>(
    layers: &Layers,
) -> Result<[IDCompositionVisual; N], WinError> {
    let mut visuals = [const { None }; N];
    for slot in &mut visuals {
        // SAFETY: A plain call on a live device.
        *slot = Some(unsafe { layers.device.CreateVisual() }.map_err(win("render: CreateVisual"))?);
    }
    Ok(visuals.map(|slot| match slot {
        Some(v) => v,
        None => unreachable!(),
    }))
}

pub(super) fn attach_pieces<'a>(
    parent: &IDCompositionVisual,
    visuals: impl IntoIterator<Item = &'a IDCompositionVisual>,
    what: &'static str,
) -> Result<(), WinError> {
    for p in visuals {
        // SAFETY: Each clipped child goes in front of its siblings on the same live device.
        unsafe {
            p.SetClip2(&D2D_RECT_F::default())
                .and_then(|()| parent.AddVisual(p, false, None::<&IDCompositionVisual>))
        }
        .map_err(win(what))?;
    }
    Ok(())
}

pub(super) struct Template<A, K> {
    pub(super) target: Target,
    pub(super) at: A,
    pub(super) look: Option<K>,
}

impl<A, K: PartialEq> Template<A, K> {
    pub(super) fn bind<'a>(
        slot: &'a mut Option<Self>,
        renderer: &Renderer,
        layers: &Layers,
        visuals: &[IDCompositionVisual],
        size: Size,
        at: A,
        invalidate: impl FnOnce(),
    ) -> Result<&'a mut Self, WinError> {
        if slot.as_ref().is_none_or(|s| s.target.size() != size) {
            *slot = None;
            invalidate();
            let (target, _) = renderer.virtual_surface_target(layers, size, visuals)?;
            *slot = Some(Self {
                target,
                at,
                look: None,
            });
        }
        let Some(template) = slot else { unreachable!() };
        Ok(template)
    }

    pub(super) fn paint(
        &mut self,
        at: A,
        key: K,
        draw: impl FnOnce(&mut Painter<'_>),
    ) -> Result<bool, WinError> {
        if self.look.as_ref() == Some(&key) {
            return Ok(false);
        }
        // A failed begin or finish makes even the previous contents unknown.
        self.look = None;
        self.at = at;
        let mut p = self.target.begin()?;
        p.clear([0, 0, 0, 0]);
        draw(&mut p);
        p.finish()?;
        self.look = Some(key);
        Ok(true)
    }
}

pub(super) fn square(at: LineTemplate) -> Size {
    let side = at.size.max(1) as u32;
    Size { w: side, h: side }
}

impl Renderer {
    /// The zone line of the window `layers` belong to: its pieces, on the highlight layer,
    /// with nothing to show until it is painted ([`ZoneLine::paint`]) and placed.
    pub fn zone_line(&self, layers: &Layers) -> Result<ZoneLine, WinError> {
        self.dev().check()?;
        let pieces = pieces(layers)?;
        attach_pieces(&layers.highlight, &pieces, "render: the zone line's pieces")?;
        Ok(ZoneLine {
            pieces,
            template: None,
            placed: None,
            _targets: layers.targets.clone(),
        })
    }
}

impl ZoneLine {
    /// Paints the template at `scale_percent` over a dim of `dim` (`dark` the theme's),
    /// unless it holds that look already; the surface is made the first time, and again for
    /// another scale. Whether it painted: the pieces are placed again then.
    pub fn paint(
        &mut self,
        renderer: &Renderer,
        layers: &Layers,
        scale_percent: u32,
        dim: f32,
        dark: bool,
    ) -> Result<bool, WinError> {
        let at = line_template(scale_percent);
        // A new zone template needs fresh bindings even if its outer size is unchanged.
        if self.template.as_ref().is_some_and(|t| t.at != at) {
            self.template = None;
        }
        let t = Template::bind(
            &mut self.template,
            renderer,
            layers,
            &self.pieces,
            square(at),
            at,
            || self.placed = None,
        )?;
        let painted = t.paint(at, (scale_percent, dim.to_bits(), dark), |p| {
            paint_highlight(p, at.window, scale_percent, dim, dark)
        })?;
        if painted {
            self.placed = None;
        }
        Ok(painted)
    }

    /// Shows the line round `rect` (window pixels) from the next commit: its pieces moved
    /// and stretched there, nothing painted. Nothing to do where it is already. Paint it
    /// first ([`ZoneLine::paint`]).
    pub fn place(&mut self, rect: Rect) -> Result<bool, WinError> {
        if self.placed == Some(rect) {
            return Ok(false);
        }
        let Some(t) = &self.template else {
            return Ok(false);
        };
        let pieces = line_pieces(&t.at, rect);
        // An edge usually stretches with the very same clip. Derive the
        // old pieces from the last successful placement. If a call fails
        // midway, the next placement must set every property again.
        let previous = self.placed.take().map(|r| line_pieces(&t.at, r));
        set_pieces(&self.pieces, &pieces, previous.as_ref(), |p, i| {
            (&p[i], "render: ZoneLine::place")
        })?;
        self.placed = Some(rect);
        Ok(true)
    }

    /// Where the line is placed (window pixels), if it is.
    pub fn placed(&self) -> Option<Rect> {
        self.placed
    }

    /// Whether the template is currently painted for some look (ready to place without drawing).
    pub fn is_painted(&self) -> bool {
        self.template.as_ref().is_some_and(|t| t.look.is_some())
    }

    /// Clears placement while keeping the small painted template warm across captures until
    /// [`ZoneLine::release`] trims it on idle.
    pub fn hide(&mut self) {
        self.placed = None;
    }

    /// What the template holds is unknown (a theme's change): it is painted again before it
    /// shows next.
    pub fn forget(&mut self) {
        if let Some(t) = &mut self.template {
            t.look = None;
        }
    }

    /// Lets go of the template's memory: painted again before it shows next.
    pub fn release(&mut self) -> Result<(), WinError> {
        self.placed = None;
        if let Some(t) = &mut self.template {
            t.look = None;
            t.target.trim_surface(&[])?;
        }
        Ok(())
    }
}

pub(super) fn set_pieces<const N: usize, P>(
    visuals: &[IDCompositionVisual; N],
    pieces: &P,
    previous: Option<&P>,
    get: impl Fn(&P, usize) -> (&LinePiece, &'static str),
) -> Result<(), WinError> {
    for (i, visual) in visuals.iter().enumerate() {
        let (piece, what) = get(pieces, i);
        set_piece(visual, piece, previous.map(|old| get(old, i).0)).map_err(win(what))?;
    }
    Ok(())
}

/// One piece of the line shows its part of the template where [`LinePiece`] puts it.
fn set_piece(
    visual: &IDCompositionVisual,
    piece: &LinePiece,
    previous: Option<&LinePiece>,
) -> windows::core::Result<()> {
    let c = piece.clip;
    let clip = D2D_RECT_F {
        left: c.left as f32,
        top: c.top as f32,
        right: c.right as f32,
        bottom: c.bottom as f32,
    };
    // The type `windows` takes is reached through a struct that holds one (it does not
    // re-export `windows_numerics`).
    let mut m = D2D1_BRUSH_PROPERTIES::default().transform;
    m.M11 = piece.scale.0 as f32;
    m.M22 = piece.scale.1 as f32;
    m.M31 = piece.offset.0 as f32;
    m.M32 = piece.offset.1 as f32;
    // SAFETY: plain calls on a live visual; the clip is in its content's pixels, and the
    // transform moves both.
    unsafe {
        if previous.is_none_or(|old| old.clip != piece.clip) {
            visual.SetClip2(&clip)?;
        }
        if previous.is_none_or(|old| old.offset != piece.offset || old.scale != piece.scale) {
            visual.SetTransform2(&m)?;
        }
    }
    Ok(())
}
