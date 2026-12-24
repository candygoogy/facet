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

use super::{Image, Layers, Renderer, SurfaceLayer, Target, Targets, win};
use crate::controls::{SelectionMotion, Tooltip, hint_shadow_reach_px, paint_hint_at};
use crate::overlay::{Hole, marks_hole};
use crate::painter::{Backdrop, Under};

/// Everything needed to paint a hint or breadcrumb into [`HintLayer`].
pub struct HintView<'a> {
    /// The tooltip or zones breadcrumb to paint.
    pub tooltip: &'a Tooltip,
    /// When a zones breadcrumb is gliding to a target zone, `(landing_rect, target_zone)` in
    /// virtual-desktop pixels: the breadcrumb's pixels (including acrylic backdrop) are painted
    /// once for `landing_rect` over `target_zone`, and every frame of the glide only moves the
    /// DirectComposition visual's offset and clip to `tooltip.rect` with zero D2D repaints.
    pub glide_target: Option<(Rect, Rect)>,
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
    /// Hash of text, breadcrumb runs, and panel size (independent of screen position).
    content_hash: u64,
    /// Virtual-desktop rect whose pixels were painted (relevant when `transparency` is on).
    paint_rect: Rect,
    /// `None` when the full shadow box fits in the virtual surface (surface pixels sit at
    /// `(reach, reach)` and move by visual offset/clip); `Some(local)` on the tiny-surface
    /// fallback clipped to `local`.
    clipped_local: Option<Rect>,
    dark: bool,
    accent: [u8; 4],
    scale_percent: u32,
    transparency: bool,
    dim_bits: u32,
    hole_hash: u64,
}

/// Where [`HintLayer`]'s visual is currently placed and clipped (window-local pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Placement {
    /// Visible shadow-inclusive bounds in monitor-local pixels.
    visible_local: Rect,
    /// Panel rect in monitor-local pixels, for tests.
    panel_local: Rect,
    /// Visual `SetOffsetX2` / `SetOffsetY2` in monitor-local pixels.
    offset: (i32, i32),
    /// Visual `SetClip2` in visual-local pixels.
    clip: Rect,
}

/// One overlay window's DirectComposition hint/breadcrumb layer ([`Renderer::hint_layer`]).
pub struct HintLayer {
    visual: IDCompositionVisual,
    target: Target,
    /// Virtual surface dimensions, in physical pixels.
    size: Size,
    /// Where the hint visual is currently placed, if shown.
    placed: Option<Placement>,
    /// Key of the pixels currently in the virtual surface; `None` when cleared/forgotten.
    painted: Option<PaintKey>,
    /// How many times the hint surface was painted, for tests.
    paints: u32,
    /// The window's targets, last ([`Targets`]).
    _targets: Targets,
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
        let surf_size = Size { w, h };
        let target = self.surface_target(
            ctx,
            surf_size,
            SurfaceLayer {
                device: layers.device.clone(),
                visual: layers.hint.clone(),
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
        Ok(HintLayer {
            visual: layers.hint.clone(),
            target,
            size: surf_size,
            placed: None,
            painted: None,
            paints: 0,
            _targets: layers.targets.clone(),
        })
    }
}

impl HintLayer {
    /// Paints `view` at full opacity into the sparse virtual surface when its pixels changed,
    /// positioning `Layers::hint` at the hint's monitor-local bounds. During a breadcrumb
    /// glide (`view.glide_target.is_some()`), only the visual's offset and clip are updated
    /// on frames after the first paint, with zero D2D work.
    /// Returns `Ok(true)` when the visual or surface changed and needs a commit.
    pub fn paint(&mut self, frozen_part: &Image, view: &HintView<'_>) -> Result<bool, WinError> {
        let reach = hint_shadow_reach_px(view.scale_percent);
        let full = Rect {
            left: view.tooltip.rect.left - reach,
            top: view.tooltip.rect.top - reach,
            right: view.tooltip.rect.right + reach,
            bottom: view.tooltip.rect.bottom + reach,
        };
        let Some(visible) = full.intersect(&view.monitor) else {
            return self.hide();
        };
        let local = visible.translate(-view.monitor.left, -view.monitor.top);
        if local.is_empty() {
            return self.hide();
        }
        let panel_local = view
            .tooltip
            .rect
            .translate(-view.monitor.left, -view.monitor.top);
        let full_fits = full.width() <= self.size.w && full.height() <= self.size.h;
        let (paint_rect, placement, draw_rect, origin_vd) = if full_fits {
            let paint_rect = match view.glide_target {
                Some((target_rect, _)) => clamp_rect_to(target_rect, view.monitor),
                None => view.tooltip.rect,
            };
            let placement = Placement {
                visible_local: local,
                panel_local,
                offset: (full.left - view.monitor.left, full.top - view.monitor.top),
                clip: Rect {
                    left: visible.left - full.left,
                    top: visible.top - full.top,
                    right: visible.right - full.left,
                    bottom: visible.bottom - full.top,
                },
            };
            // Always paint the panel + full shadow into `(0, 0..full_w, full_h)` so moving
            // anywhere on the monitor (including right against its edges) only moves the
            // visual's offset and clip without repainting the virtual surface.
            let draw_rect = Rect {
                left: 0,
                top: 0,
                right: full.width() as i32,
                bottom: full.height() as i32,
            };
            (
                paint_rect,
                placement,
                draw_rect,
                (paint_rect.left - reach, paint_rect.top - reach),
            )
        } else {
            let placement = Placement {
                visible_local: local,
                panel_local,
                offset: (local.left, local.top),
                clip: Rect {
                    left: 0,
                    top: 0,
                    right: local.width() as i32,
                    bottom: local.height() as i32,
                },
            };
            let draw_rect = Rect {
                left: 0,
                top: 0,
                right: local.width() as i32,
                bottom: local.height() as i32,
            };
            (
                view.tooltip.rect,
                placement,
                draw_rect,
                (visible.left, visible.top),
            )
        };
        let (hole, rect_hole) = match view.glide_target {
            Some((_, target_zone)) if full_fits => (Hole::rect(target_zone), Some(target_zone)),
            _ => marks_hole(view.selection, view.marks_motion, view.extractor),
        };
        let key = paint_key(
            view,
            paint_rect,
            (!full_fits).then_some(local),
            &hole,
            rect_hole,
        );
        if self.painted == Some(key) {
            if self.placed == Some(placement) {
                return Ok(false);
            }
            self.place_visual(placement)?;
            self.placed = Some(placement);
            return Ok(true);
        }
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
        p.translate(-origin_vd.0 as f32, -origin_vd.1 as f32, |p| {
            paint_hint_at(
                p,
                view.tooltip,
                paint_rect,
                view.dark,
                view.accent,
                view.scale_percent,
                1.0,
                view.backdrop,
                under,
            );
        });
        p.finish()?;
        self.place_visual(placement)?;
        self.placed = Some(placement);
        self.painted = Some(key);
        self.paints = self.paints.saturating_add(1);
        Ok(true)
    }

    fn place_visual(&self, placement: Placement) -> Result<(), WinError> {
        let prev_offset = self.placed.map(|p| p.offset);
        let prev_clip = self.placed.map(|p| p.clip);
        // SAFETY: plain calls on a live visual of this device.
        unsafe {
            if prev_offset != Some(placement.offset) {
                self.visual
                    .SetOffsetX2(placement.offset.0 as f32)
                    .and_then(|()| self.visual.SetOffsetY2(placement.offset.1 as f32))
                    .map_err(win("render: HintLayer::place"))?;
            }
            if prev_clip != Some(placement.clip) {
                let clip = D2D_RECT_F {
                    left: placement.clip.left as f32,
                    top: placement.clip.top as f32,
                    right: placement.clip.right as f32,
                    bottom: placement.clip.bottom as f32,
                };
                self.visual
                    .SetClip2(&clip)
                    .map_err(win("render: HintLayer::place"))?;
            }
        }
        Ok(())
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

    /// Visible shadow-inclusive bounds of the hint (window pixels), if currently shown.
    pub fn placed(&self) -> Option<Rect> {
        self.placed.map(|p| p.visible_local)
    }

    /// Where the hint's panel is currently placed (window pixels), if shown, for tests.
    pub fn panel(&self) -> Option<Rect> {
        self.placed.map(|p| p.panel_local)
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

/// Clamps `r` (keeping its size) inside `bounds` so acrylic sampling stays on this monitor
/// even if a gliding breadcrumb's target lies on another monitor.
fn clamp_rect_to(r: Rect, bounds: Rect) -> Rect {
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let left = r
        .left
        .clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let top = r.top.clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

fn paint_key(
    view: &HintView<'_>,
    paint_rect: Rect,
    clipped_local: Option<Rect>,
    hole: &Hole,
    rect_hole: Option<Rect>,
) -> PaintKey {
    let mut th = DefaultHasher::new();
    view.tooltip.text.hash(&mut th);
    view.tooltip.crumb.hash(&mut th);
    (view.tooltip.rect.right - view.tooltip.rect.left).hash(&mut th);
    (view.tooltip.rect.bottom - view.tooltip.rect.top).hash(&mut th);
    let mut hh = DefaultHasher::new();
    if view.transparency {
        match rect_hole {
            Some(r) => {
                1u8.hash(&mut hh);
                r.intersect(&paint_rect).hash(&mut hh);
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
        content_hash: th.finish(),
        paint_rect: if view.transparency {
            paint_rect
        } else {
            Rect {
                left: 0,
                top: 0,
                right: paint_rect.right - paint_rect.left,
                bottom: paint_rect.bottom - paint_rect.top,
            }
        },
        clipped_local,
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
