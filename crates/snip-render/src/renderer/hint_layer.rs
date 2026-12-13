//! The overlay's hint and zones-breadcrumb drawer on DirectComposition (`Layers::hint`,
//! directly above `Layers::marks`): a sparse `IDCompositionVirtualSurface` painted once at
//! full opacity whenever the hint's text, position, theme, or overlapping acrylic hole
//! changes. Fade-in and fade-out are animated natively by DirectComposition (`Layers::fade_hint`),
//! so hint fades and wheel steps require zero 4K `marks` swap-chain repaints or `Present1`
//! calls and commit atomically with the zone line and dim bands.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use snip_geometry::{Point, Rect, Selection, Size};
use snip_win::WinError;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionSurface, IDCompositionVirtualSurface, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::core::Interface;

use super::{Image, Layers, Renderer, SurfaceLayer, Target, win};
use crate::controls::{SelectionMotion, Tooltip, hint_shadow_reach_px, paint_hint_with};
use crate::overlay::marks_hole;
use crate::painter::{Backdrop, Under};

/// Everything needed to paint a hint or breadcrumb into [`HintLayer`].
pub struct HintView<'a> {
    /// The tooltip or zones breadcrumb to paint.
    pub tooltip: &'a Tooltip,
    /// This window's monitor bounds, in virtual-desktop pixels.
    pub monitor: Rect,
    /// The current selection (used for acrylic's undimmed hole).
    pub selection: &'a Selection,
    /// The selection's marks motion (holds acrylic's hole steady during zone flights).
    pub marks_motion: &'a SelectionMotion,
    /// Whether the overlay is showing the Text extractor.
    pub extractor: bool,
    /// Dark theme (`true`) or light theme (`false`).
    pub dark: bool,
    /// Accent colour, BGRA.
    pub accent: [u8; 4],
    /// Monitor scale in percent.
    pub scale_percent: u32,
    /// Current dim strength, 0.0 to 1.0.
    pub dim: f32,
    /// This window's cached acrylic backdrops and soft shadows.
    pub backdrop: &'a Backdrop,
    /// Whether Windows' "Transparency effects" setting is on.
    pub transparency: bool,
}

/// Key of what is currently painted into [`HintLayer`]'s virtual surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PaintKey {
    tooltip_hash: u64,
    local: Rect,
    dark: bool,
    accent: [u8; 4],
    scale_percent: u32,
    transparency: bool,
    dim_bits: u32,
    hole_hash: u64,
}

/// One overlay window's DirectComposition hint/breadcrumb layer ([`Renderer::hint_layer`]).
pub struct HintLayer {
    visual: IDCompositionVisual,
    target: Target,
    /// Where the hint is placed (window pixels), if currently shown.
    placed: Option<Rect>,
    /// Key of the pixels currently in the virtual surface; `None` when cleared/forgotten.
    painted: Option<PaintKey>,
    /// How many times the hint surface was painted, for tests.
    paints: u32,
}

impl Renderer {
    /// Creates the sparse DirectComposition virtual surface attached to `layers.hint` for
    /// hints and zones breadcrumbs. No pixels are realized until [`HintLayer::paint`].
    pub fn hint_layer(&self, layers: &Layers) -> Result<HintLayer, WinError> {
        self.dev().check()?;
        let size = layers.window_size;
        let w = size.w.max(1);
        let h = size.h.max(1);
        // SAFETY: plain calls on live objects of one device.
        let (virtual_surface, surface) = unsafe {
            let v: IDCompositionVirtualSurface = layers
                .device
                .CreateVirtualSurface(
                    w,
                    h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )
                .map_err(win("render: hint CreateVirtualSurface"))?;
            let s: IDCompositionSurface =
                v.cast().map_err(win("render: hint IDCompositionSurface"))?;
            layers
                .hint
                .SetClip2(&D2D_RECT_F::default())
                .and_then(|()| layers.hint.SetContent(&s))
                .map_err(win("render: hint SetContent"))?;
            (v, s)
        };
        let ctx = self.context()?;
        let target = self.surface_target(
            ctx,
            Size { w, h },
            SurfaceLayer {
                device: layers.device.clone(),
                visual: layers.hint.clone(),
                surface,
                drawing: None,
                area: None,
                origin: None,
                trim: Some(virtual_surface),
            },
        )?;
        Ok(HintLayer {
            visual: layers.hint.clone(),
            target,
            placed: None,
            painted: None,
            paints: 0,
        })
    }
}

impl HintLayer {
    /// Paints `view` at full opacity into the sparse virtual surface when its pixels or
    /// placement changed, positioning `Layers::hint` at the hint's monitor-local bounds.
    /// Returns `Ok(true)` when the visual or surface changed and needs a commit.
    pub fn paint(&mut self, frozen_part: &Image, view: &HintView<'_>) -> Result<bool, WinError> {
        let reach = hint_shadow_reach_px(view.scale_percent);
        let area = Rect {
            left: view.tooltip.rect.left - reach,
            top: view.tooltip.rect.top - reach,
            right: view.tooltip.rect.right + reach,
            bottom: view.tooltip.rect.bottom + reach,
        };
        let Some(area) = area.intersect(&view.monitor) else {
            return self.hide();
        };
        let local = area.translate(-view.monitor.left, -view.monitor.top);
        let w = local.width();
        let h = local.height();
        if w == 0 || h == 0 {
            return self.hide();
        }
        let (hole, rect_hole) = marks_hole(view.selection, view.marks_motion, view.extractor);
        let key = paint_key(view, local, &hole, rect_hole);
        if self.painted == Some(key) && self.placed == Some(local) {
            return Ok(false);
        }
        // Always paint into `(0, 0..w, h)` of the sparse virtual surface and offset/clip the
        // visual so every wheel step and pointer move reuses the same surface tiles.
        let draw_rect = Rect {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        // Unknown until painting succeeds.
        self.painted = None;
        let under = Under {
            image: frozen_part,
            origin: Point {
                x: view.monitor.left,
                y: view.monitor.top,
            },
            backdrop: view.backdrop,
            dim: view.dim,
            hole: hole.points(),
        };
        let under = view.transparency.then_some(&under);
        let mut p = self.target.begin_area(draw_rect)?;
        p.clear([0, 0, 0, 0]);
        p.translate(-area.left as f32, -area.top as f32, |p| {
            paint_hint_with(
                p,
                view.tooltip,
                view.dark,
                view.accent,
                view.scale_percent,
                1.0,
                view.backdrop,
                under,
            );
        });
        p.finish()?;
        let clip = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: w as f32,
            bottom: h as f32,
        };
        // SAFETY: plain calls on a live visual of this device.
        unsafe {
            self.visual
                .SetOffsetX2(local.left as f32)
                .and_then(|()| self.visual.SetOffsetY2(local.top as f32))
                .and_then(|()| self.visual.SetClip2(&clip))
        }
        .map_err(win("render: HintLayer::place"))?;
        self.placed = Some(local);
        self.painted = Some(key);
        self.paints = self.paints.saturating_add(1);
        Ok(true)
    }

    /// Hides the hint visual by setting an empty clip; returns `Ok(true)` if it was placed.
    pub fn hide(&mut self) -> Result<bool, WinError> {
        if self.placed.is_none() {
            return Ok(false);
        }
        // SAFETY: plain call on a live visual of this device.
        unsafe { self.visual.SetClip2(&D2D_RECT_F::default()) }
            .map_err(win("render: HintLayer::hide"))?;
        self.placed = None;
        Ok(true)
    }

    /// Where the hint is placed (window pixels), if currently shown.
    pub fn placed(&self) -> Option<Rect> {
        self.placed
    }

    /// How many times the hint surface has been painted, for tests.
    pub fn paints(&self) -> u32 {
        self.paints
    }

    /// Marks the painted pixels stale (frozen picture or theme changed).
    pub fn forget(&mut self) {
        self.painted = None;
    }

    /// Releases the virtual surface's backing tiles when the overlay goes idle.
    pub fn release(&mut self) -> Result<(), WinError> {
        let _ = self.hide();
        self.painted = None;
        self.target.trim_surface(&[])
    }
}

fn paint_key(
    view: &HintView<'_>,
    local: Rect,
    hole: &crate::overlay::Hole,
    rect_hole: Option<Rect>,
) -> PaintKey {
    let mut th = DefaultHasher::new();
    view.tooltip.hash(&mut th);
    let mut hh = DefaultHasher::new();
    if view.transparency {
        match rect_hole {
            Some(r) => {
                1u8.hash(&mut hh);
                r.intersect(&view.tooltip.rect).hash(&mut hh);
            }
            None => {
                let pts = hole.points();
                if pts.len() >= 3 {
                    2u8.hash(&mut hh);
                    pts.len().hash(&mut hh);
                    for p in pts {
                        p.x.to_bits().hash(&mut hh);
                        p.y.to_bits().hash(&mut hh);
                    }
                } else {
                    0u8.hash(&mut hh);
                }
            }
        }
    }
    PaintKey {
        tooltip_hash: th.finish(),
        local,
        dark: view.dark,
        accent: view.accent,
        scale_percent: view.scale_percent,
        transparency: view.transparency,
        dim_bits: if view.transparency {
            view.dim.to_bits()
        } else {
            0
        },
        hole_hash: hh.finish(),
    }
}
