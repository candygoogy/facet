//! The overlay's Quick markup drawing and Scan text highlight layer on DirectComposition
//! (`Layers::underlay`, directly above the frozen picture and below `dim_group` and
//! `SelectionLine`): a lazy, sparse `IDCompositionVirtualSurface` created only when a
//! drawing or Scan text highlight actually shows, repainted strictly on dirty rectangles via
//! `BeginDraw(&rect)`, clipped atomically in hardware (`Layers::set_underlay_clip`) in the
//! same `IDCompositionDevice::Commit()` as `dim_bands` and `SelectionLine`, and released
//! completely on idle trim.

use snip_geometry::Size;
use snip_win::WinError;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionSurface, IDCompositionVirtualSurface, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::core::Interface;

use super::{Image, Layers, MarksSet, Renderer, SurfaceLayer, Target, Targets, win};
use crate::overlay::{
    OverlayView, UnderlayFootprint, UnderlayPrep, drawing_content_bounds, paint_underlay_part,
    underlay_footprint, underlay_surface_parts,
};

/// Result of [`UnderlayLayer::update`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnderlayUpdate {
    /// Whether the visual clip, opacity, or virtual surface changed and needs `Layers::commit()`.
    pub changed: bool,
    /// Total pixels repainted into the virtual surface during this update (`0` on clip-only or
    /// unchanged frames).
    pub painted_px: u64,
}

/// One overlay window's DirectComposition underlay layer ([`Renderer::underlay_layer`]).
pub struct UnderlayLayer {
    visual: IDCompositionVisual,
    target: Option<Target>,
    size: Size,
    /// Footprint of what is currently painted into `target`; `None` when cleared or forgotten.
    presented: Option<UnderlayFootprint>,
    /// True when `target` (if created) holds no stale pixels (newly created or trimmed empty).
    blank: bool,
    /// How many update passes painted at least one dirty rect, for tests.
    paints: u32,
    /// The window's targets, last ([`Targets`]).
    _targets: Targets,
}

impl Renderer {
    /// Creates an [`UnderlayLayer`] handle bound to `layers.underlay` without allocating any
    /// virtual surface or Direct2D context yet. The surface is allocated lazily on the first
    /// non-empty [`UnderlayLayer::update`].
    pub fn underlay_layer(&self, layers: &Layers) -> UnderlayLayer {
        let size = layers.window_size;
        UnderlayLayer {
            visual: layers.underlay.clone(),
            target: None,
            size: Size {
                w: size.w.max(1),
                h: size.h.max(1),
            },
            presented: None,
            blank: true,
            paints: 0,
            _targets: layers.targets.clone(),
        }
    }
}

impl UnderlayLayer {
    fn ensure_surface(&mut self, renderer: &Renderer, layers: &Layers) -> Result<(), WinError> {
        if self.target.is_none() {
            renderer.dev().check()?;
            let Size { w, h } = self.size;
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
                    .map_err(win("render: underlay CreateVirtualSurface"))?;
                let s: IDCompositionSurface = v
                    .cast()
                    .map_err(win("render: underlay IDCompositionSurface"))?;
                self.visual
                    .SetContent(&s)
                    .map_err(win("render: underlay SetContent"))?;
                (v, s)
            };
            let ctx = renderer.context()?;
            let target = renderer.surface_target(
                ctx,
                self.size,
                SurfaceLayer {
                    device: layers.device.clone(),
                    visual: self.visual.clone(),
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
            self.target = Some(target);
            self.blank = true;
        }
        Ok(())
    }

    /// Updates this window's underlay layer to match `view`, repainting only changed parts
    /// inside `view.monitor` and setting `Layers::underlay`'s hardware clip and opacity so
    /// drawings and Scan text highlights commit atomically with `dim_bands` and `SelectionLine`.
    pub fn update(
        &mut self,
        renderer: &Renderer,
        layers: &Layers,
        frozen_part: &Image,
        view: &OverlayView<'_>,
    ) -> Result<UnderlayUpdate, WinError> {
        let now = underlay_footprint(view);
        let Some(clip_vd) = now.clip_on_monitor() else {
            let changed = self.hide(layers)?;
            return Ok(UnderlayUpdate {
                changed,
                painted_px: 0,
            });
        };
        let origin = view.monitor;
        let clip_local = clip_vd.translate(-origin.left, -origin.top);
        let mut changed = false;
        if self
            .presented
            .as_ref()
            .is_some_and(|p| p.same_content(&now))
        {
            changed |= layers.set_underlay_clip(Some(clip_local))?;
            if layers.underlay_set() != MarksSet::Held(1.0) {
                layers.set_underlay(1.0)?;
                changed = true;
            }
            return Ok(UnderlayUpdate {
                changed,
                painted_px: 0,
            });
        }

        // Guarantee a blank canvas before painting if the previous content was forgotten.
        let before_empty = now.empty_like();
        let needs_initial_bounds =
            self.presented.as_ref().is_none_or(|p| !p.has_drawing()) && now.has_drawing();
        let initial_bounds = if needs_initial_bounds {
            view.markup
                .drawing
                .as_ref()
                .and_then(drawing_content_bounds)
        } else {
            None
        };

        self.ensure_surface(renderer, layers)?;
        if self.presented.is_none()
            && !self.blank
            && let Some(target) = self.target.as_ref()
        {
            target.trim_surface(&[])?;
            self.blank = true;
        }
        let before = self
            .presented
            .as_ref()
            .or(self.blank.then_some(&before_empty));
        let parts = underlay_surface_parts(before, &now, initial_bounds);

        let mut painted_px = 0u64;
        if !parts.is_empty() {
            // Unknown until every dirty part succeeds.
            self.presented = None;
            let prep = UnderlayPrep::new(view, Some(&parts));
            if let Some(target) = self.target.as_mut() {
                for part in &parts {
                    let local = part.translate(-origin.left, -origin.top);
                    if local.is_empty() {
                        continue;
                    }
                    let mut p = target.begin_area(local)?;
                    p.translate(-origin.left as f32, -origin.top as f32, |p| {
                        paint_underlay_part(p, frozen_part, view, *part, &prep);
                    });
                    p.finish()?;
                    painted_px += u64::from(local.width()) * u64::from(local.height());
                }
            }
            if painted_px > 0 {
                self.blank = false;
                self.paints = self.paints.saturating_add(1);
                changed = true;
            }
        }
        changed |= layers.set_underlay_clip(Some(clip_local))?;
        if layers.underlay_set() != MarksSet::Held(1.0) {
            layers.set_underlay(1.0)?;
            changed = true;
        }
        self.presented = Some(now);
        Ok(UnderlayUpdate {
            changed,
            painted_px,
        })
    }

    /// Marks the painted pixels stale (e.g. frozen picture or accent change).
    pub fn forget(&mut self) {
        self.presented = None;
    }

    /// Hides the underlay visual and releases realized sparse tiles and blur scratch memory;
    /// returns `Ok(true)` if the visual's clip or opacity changed and needs a commit.
    pub fn hide(&mut self, layers: &Layers) -> Result<bool, WinError> {
        if let Some(target) = self.target.as_mut() {
            if !self.blank {
                let _ = target.trim_surface(&[]);
                self.blank = true;
            }
            target.trim();
        }
        self.presented = None;
        if layers.underlay_set() != MarksSet::Held(0.0) || layers.underlay_clip().is_some() {
            layers.hide_underlay()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Releases the virtual surface, Direct2D target/context, and visual binding completely
    /// when the overlay goes idle. Returns `Ok(true)` if visual state changed and needs commit.
    pub fn release(&mut self, layers: &Layers) -> Result<bool, WinError> {
        let mut changed = false;
        if let Some(mut target) = self.target.take() {
            let _ = target.trim_surface(&[]);
            target.trim();
            // SAFETY: plain call on a live visual of this device.
            unsafe {
                let _ = self.visual.SetContent(None::<&windows::core::IUnknown>);
            }
            changed = true;
        }
        self.presented = None;
        self.blank = true;
        if layers.underlay_set() != MarksSet::Held(0.0) || layers.underlay_clip().is_some() {
            layers.hide_underlay()?;
            changed = true;
        }
        Ok(changed)
    }

    /// How many paint passes wrote dirty pixels into the virtual surface, for tests.
    pub fn paints(&self) -> u32 {
        self.paints
    }

    /// Whether a virtual surface and Direct2D target are currently allocated, for tests.
    pub fn has_surface(&self) -> bool {
        self.target.is_some()
    }
}
