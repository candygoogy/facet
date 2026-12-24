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
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionVisual};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::core::Interface;

use super::{Layers, Renderer, SurfaceLayer, Target, Targets, win};
use crate::overlay::{LinePiece, LineTemplate, line_pieces, line_template, paint_highlight};

/// The zone line of one overlay window ([`Renderer::zone_line`]).
pub struct ZoneLine {
    /// Its pieces, children of the layers' highlight layer, in [`line_pieces`]' order.
    pieces: [IDCompositionVisual; 8],
    /// The surface the pieces show, once made, and what it holds.
    template: Option<Template>,
    /// Where the pieces show the line now (window pixels); `None`: not placed since the
    /// template was painted.
    placed: Option<Rect>,
    /// The window's targets, last ([`Targets`]).
    _targets: Targets,
}

struct Template {
    target: Target,
    at: LineTemplate,
    /// The look painted (scale, dim's bits, dark theme); `None`: nothing painted, or
    /// forgotten.
    look: Option<(u32, u32, bool)>,
}

impl Renderer {
    /// The zone line of the window `layers` belong to: its pieces, on the highlight layer,
    /// with nothing to show until it is painted ([`ZoneLine::paint`]) and placed.
    pub fn zone_line(&self, layers: &Layers) -> Result<ZoneLine, WinError> {
        self.dev().check()?;
        let visual = || {
            // SAFETY: a plain call on a live device.
            unsafe { layers.device.CreateVisual() }.map_err(win("render: CreateVisual"))
        };
        let pieces = [
            visual()?,
            visual()?,
            visual()?,
            visual()?,
            visual()?,
            visual()?,
            visual()?,
            visual()?,
        ];
        for p in &pieces {
            // SAFETY: plain calls on live objects of one device. A child goes in front of
            // the siblings added before it; the pieces never overlap.
            unsafe {
                p.SetClip2(&D2D_RECT_F::default()).and_then(|()| {
                    layers
                        .highlight
                        .AddVisual(p, false, None::<&IDCompositionVisual>)
                })
            }
            .map_err(win("render: the zone line's pieces"))?;
        }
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
        let look = Some((scale_percent, dim.to_bits(), dark));
        if self
            .template
            .as_ref()
            .is_some_and(|t| t.at == at && t.look == look)
        {
            return Ok(false);
        }
        if self.template.as_ref().is_none_or(|t| t.at != at) {
            self.template = None;
            self.placed = None;
            let side = at.size.max(1) as u32;
            // SAFETY: plain calls on live objects of one device.
            let (virtual_surface, surface) = unsafe {
                let v = layers
                    .device
                    .CreateVirtualSurface(
                        side,
                        side,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_ALPHA_MODE_PREMULTIPLIED,
                    )
                    .map_err(win("render: CreateVirtualSurface"))?;
                let s: IDCompositionSurface =
                    v.cast().map_err(win("render: IDCompositionSurface"))?;
                for p in &self.pieces {
                    p.SetContent(&s)
                        .map_err(win("render: IDCompositionVisual::SetContent"))?;
                }
                (v, s)
            };
            let ctx = renderer.context()?;
            let target = renderer.surface_target(
                ctx,
                Size { w: side, h: side },
                SurfaceLayer {
                    device: layers.device.clone(),
                    visual: self.pieces[0].clone(),
                    surface,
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
            self.template = Some(Template {
                target,
                at,
                look: None,
            });
        }
        let Some(t) = self.template.as_mut() else {
            return Ok(false);
        };
        // Whatever fails from here, what it holds is unknown.
        t.look = None;
        let mut p = t.target.begin()?;
        p.clear([0, 0, 0, 0]);
        paint_highlight(&mut p, at.window, scale_percent, dim, dark);
        p.finish()?;
        t.look = look;
        self.placed = None;
        Ok(true)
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
        for (i, (visual, piece)) in self.pieces.iter().zip(&pieces).enumerate() {
            set_piece(visual, piece, previous.as_ref().map(|old| &old[i]))
                .map_err(win("render: ZoneLine::place"))?;
        }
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

/// One piece of the line shows its part of the template where [`LinePiece`] puts it.
pub(super) fn set_piece(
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
