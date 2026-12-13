//! Acrylic panels (Fluent's in-app acrylic) and soft shadows, with the pictures they keep
//! between frames.
//!
//! Acrylic is what lies under a panel in snip's own content (the frozen screen on the
//! overlay, the editor's canvas), blurred, then a luminosity layer, a tint layer and a
//! light noise texture. The bars and flyouts use WinUI's recipe ([`Recipe::blend`]): the luminosity
//! colour in a luminosity blend over the blurred backdrop (its hue and saturation, the colour's
//! lightness), then the tint in a colour blend, as WinUI's `AcrylicBrush` builds it
//! (microsoft-ui-xaml, `AcrylicBrush.cpp`), with the values of `AcrylicInAppFillColorDefaultBrush`
//! (in `controls::paint`). The corner card and the toast, whose blur Windows draws, paint the two
//! layers plainly over it ([`Recipe::blend`] off). The blurred backdrop with its luminosity and
//! tint is made once per panel area with Direct2D effects and kept in a [`Backdrop`]; each frame
//! then fills the panel with it (one or two bitmap brushes and the noise), so animation frames stay
//! cheap.

use std::cell::{Cell, RefCell, RefMut};
use std::mem::ManuallyDrop;
use std::rc::Rc;

use snip_geometry::{Point, PointF, Rect, RectF};
use snip_win::WinError;
use windows::Win32::Foundation::{D2DERR_WRONG_RESOURCE_DOMAIN, E_UNEXPECTED};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BORDER_MODE_HARD, D2D1_COLOR_F,
    D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT, D2D1_COMPOSITE_MODE_SOURCE_OVER,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FILL_MODE_ALTERNATE, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BLEND_MODE_COLOR, D2D1_BLEND_MODE_LUMINOSITY,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1Blend, CLSID_D2D1Border, CLSID_D2D1ColorMatrix, CLSID_D2D1Flood,
    CLSID_D2D1GaussianBlur, CLSID_D2D1Scale, CLSID_D2D1Shadow, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_BRUSH_PROPERTIES1, D2D1_BITMAP_OPTIONS,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_BLEND_PROP_MODE, D2D1_BORDER_EDGE_MODE_MIRROR, D2D1_BORDER_PROP_EDGE_MODE_X,
    D2D1_BORDER_PROP_EDGE_MODE_Y, D2D1_BRUSH_PROPERTIES, D2D1_COLORMATRIX_PROP_ALPHA_MODE,
    D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT, D2D1_COLORMATRIX_PROP_COLOR_MATRIX,
    D2D1_COMBINE_MODE_EXCLUDE, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_EXTEND_MODE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_EXTEND_MODE_WRAP, D2D1_FLOOD_PROP_COLOR,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION,
    D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1,
    D2D1_PROPERTY_TYPE, D2D1_PROPERTY_TYPE_BOOL, D2D1_PROPERTY_TYPE_ENUM, D2D1_PROPERTY_TYPE_FLOAT,
    D2D1_PROPERTY_TYPE_MATRIX_5X4, D2D1_PROPERTY_TYPE_VECTOR2, D2D1_PROPERTY_TYPE_VECTOR4,
    D2D1_SCALE_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR, D2D1_SCALE_PROP_BORDER_MODE,
    D2D1_SCALE_PROP_INTERPOLATION_MODE, D2D1_SCALE_PROP_SCALE,
    D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION, D2D1_SHADOW_PROP_COLOR, ID2D1Bitmap1,
    ID2D1BitmapBrush1, ID2D1Brush, ID2D1DeviceContext, ID2D1Effect, ID2D1Geometry, ID2D1Image,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{GUID, Interface};

use super::{Painter, color, rect, rounded};
use crate::backdrop::DIM_RGB;
use crate::renderer::{DeviceState, Image, win};

/// Flattening tolerance of combined geometries (D2D1_DEFAULT_FLATTENING_TOLERANCE).
const FLATTENING: f32 = 0.25;
/// Side of the square noise tile, in pixels.
const NOISE_TILE: u32 = 128;
/// How many panel backdrops a [`Backdrop`] keeps: the capture bar, its two menus, the
/// toolbar, a flyout, and room for where the toolbar was.
const KEEP: usize = 8;
/// How many off-screen backdrop targets `(bitmap, brush)` a [`Backdrop`] recycles across
/// [`Backdrop::clear`] so warm captures reuse the capture bar's GPU surface without fresh
/// `CreateBitmap` / `CreateBitmapBrush` allocations; released on [`Backdrop::trim_idle`].
const POOL_KEEP: usize = 4;
/// How many shadows a [`Backdrop`] keeps: the bars, menus and toolbars made ahead
/// ([`crate::prepare_overlay`], about ten), and room for the tooltips and flyouts used
/// lately. At 4K, 150 %, the largest is about 0.5 MB.
const KEEP_SHADOWS: usize = 16;
/// Marks the geometries of [`Painter::fill_round_band`] among those a target keeps.
const BAND_GEOMETRY: u32 = 0x6261_6e64;
/// Minimum Gaussian blur standard deviation (px) to use the 0.25x downscaled blur pass.
const DOWNSCALE_MIN_SIGMA: f32 = 12.0;
/// Minimum backdrop area (px^2) to use the 0.25x downscaled blur pass: keeps normal
/// standing bars/flyouts bit-identical while cutting large 4K morph envelopes by 16x pixels
/// and ~64x blur shader work.
const DOWNSCALE_MIN_PIXELS: u64 = 131_072;
/// Integer downscale factor for large high-sigma acrylic blurs.
const DOWNSCALE_STEP: i32 = 4;

/// How an acrylic panel looks: Fluent's acrylic recipe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Recipe {
    /// Standard deviation of the blur, in DIPs.
    pub(crate) blur_dip: f32,
    /// Saturation of the blurred backdrop: 1.0 unchanged, more is more colourful.
    pub(crate) saturation: f32,
    /// The luminosity layer's colour, with straight alpha (the layer's opacity).
    pub(crate) luminosity: [u8; 4],
    /// The tint layer's colour, with straight alpha.
    pub(crate) tint: [u8; 4],
    /// Opacity of the grey noise texture, 0.0 to 1.0.
    pub(crate) noise: f32,
    /// WinUI's recipe: the luminosity colour in a luminosity blend, the tint in a colour
    /// blend. Off: both laid over as plain layers.
    pub(crate) blend: bool,
}

/// One layer of a soft shadow, in physical pixels, as a CSS `box-shadow` with no spread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ShadowLayer {
    /// How far down the shadow is moved.
    pub(crate) dy: f32,
    /// Standard deviation of its blur (half the CSS blur radius).
    pub(crate) sigma: f32,
    /// Its colour, with straight alpha.
    pub(crate) color: [u8; 4],
}

/// What is under an acrylic panel: the frozen picture of the panel's monitor, its dim, and
/// the undimmed hole of the selection.
pub(crate) struct Under<'s> {
    /// The frozen picture.
    pub(crate) image: &'s Image,
    /// Where the picture's top-left pixel is, in the painter's coordinates at rest.
    pub(crate) origin: Point,
    /// Where the blurred backdrops are kept.
    pub(crate) backdrop: &'s Backdrop,
    /// How dark the dim is now, 0.0 to 1.0.
    pub(crate) dim: f32,
    /// The undimmed area, a polygon in the painter's coordinates at rest; fewer than three
    /// points for none.
    pub(crate) hole: &'s [PointF],
}

/// The pictures acrylic panels and soft shadows keep between frames: each panel area's
/// blurred backdrop (plain and dimmed), each panel size's shadow, and the noise tile.
///
/// Keep one per window, and [`Backdrop::clear`] it when the frozen picture changes: the
/// backdrops go, the shadows and the noise (which do not depend on the picture) stay. It
/// follows the device by itself: after a graphics reset it starts again.
pub struct Backdrop {
    dim: Cell<f32>,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    dev: Option<Rc<DeviceState>>,
    /// A device context of its own, to make pictures while a painter draws.
    ctx: Option<ID2D1DeviceContext>,
    /// Reusable Direct2D effects and brush for building acrylic backdrops; kept
    /// across [`Backdrop::clear`] so each capture skips recreating the effect graph.
    effects: Option<AcrylicEffects>,
    /// Reusable shadow effects and white solid brush for cold shadow builds.
    shadow_effects: Vec<ID2D1Effect>,
    shadow_brush: Option<ID2D1SolidColorBrush>,
    /// The frozen picture the backdrops were made from.
    source: Option<ID2D1Bitmap1>,
    surfaces: Vec<Surface>,
    /// Recycled `(size, bitmap, brush)` targets kept across [`Backdrop::clear`] until
    /// [`Backdrop::trim_idle`] so warm opens skip per-capture GPU texture allocation.
    pool: Vec<CachedTarget>,
    shadows: Vec<Shadow>,
    /// Monotonic access counter for zero-shift LRU tracking in `surfaces` and `shadows`.
    tick: u64,
    /// The brush repeating the noise tile.
    noise: Option<ID2D1BitmapBrush1>,
    /// How many blurred backdrops were made since the last [`Backdrop::clear`].
    made: usize,
    /// How many shadow pictures were made.
    shadows_made: usize,
}

#[derive(Clone)]
struct AcrylicEffects {
    scale_down: ID2D1Effect,
    scaled_down: ID2D1Image,
    matrix: ID2D1Effect,
    blur: ID2D1Effect,
    blurred: ID2D1Image,
    lum_flood: ID2D1Effect,
    lum_blend: ID2D1Effect,
    tint_flood: ID2D1Effect,
    tint_blend: ID2D1Effect,
    solid_brush: ID2D1SolidColorBrush,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SurfaceKey {
    /// The area, in the frozen picture's pixels.
    area: Rect,
    recipe: Recipe,
    sigma: f32,
}

/// A cached target bitmap paired with its clamped bitmap brush, reusable across captures
/// when the panel size matches.
#[derive(Clone)]
struct CachedTarget {
    size: D2D_SIZE_U,
    bitmap: ID2D1Bitmap1,
    brush: ID2D1BitmapBrush1,
}

/// One panel area's backdrops, with the brushes that paint them, made lazily on first use:
/// each pass only moves them and sets their opacity.
#[derive(Clone)]
struct Surface {
    key: SurfaceKey,
    /// Upscale factor applied to the cached backdrop brush (`1.0` full-res, `4.0` when
    /// downscaled 0.25x for large high-sigma envelopes).
    scale: f32,
    /// Origin offset in source pixels relative to `key.area`'s top-left when padded to the
    /// downscale grid.
    offset: (f32, f32),
    plain: Option<CachedTarget>,
    dimmed: Option<CachedTarget>,
    used: u64,
}

struct Shadow {
    key: (u32, u32, f32, Vec<ShadowLayer>),
    margin: f32,
    bitmap: ID2D1Bitmap1,
    used: u64,
}

impl Backdrop {
    /// An empty one. `dim` is how dark the overlay's dim is once it has risen (0.0 to 1.0):
    /// the dimmed backdrops are made with it.
    pub fn new(dim: f32) -> Backdrop {
        Backdrop {
            dim: Cell::new(dim.clamp(0.0, 1.0)),
            state: RefCell::new(State::default()),
        }
    }

    /// Updates the full dim strength (0.0 to 1.0) used to build dimmed acrylic backdrops.
    /// When it changes, cached `dimmed` brushes are cleared so they rebuild at the new level
    /// while `plain` brushes, shadows, and the noise tile remain cached.
    pub fn set_dim(&self, dim: f32) {
        let clamped = dim.clamp(0.0, 1.0);
        if (self.dim.get() - clamped).abs() <= f32::EPSILON {
            return;
        }
        self.dim.set(clamped);
        let mut s = self.state.borrow_mut();
        let State { surfaces, pool, .. } = &mut *s;
        for surface in surfaces {
            if let Some(target) = surface.dimmed.take() {
                recycle_target(pool, target);
            }
        }
    }

    /// Forgets the backdrops made from the frozen picture, for a new one. The shadows, the
    /// noise tile, and up to [`POOL_KEEP`] reusable target surfaces stay so the next warm
    /// overlay's first frame skips re-allocating the capture bar's GPU surface and shadow.
    pub fn clear(&self) {
        let mut s = self.state.borrow_mut();
        s.source = None;
        recycle_surfaces(&mut s);
        s.made = 0;
    }

    /// Releases the recycled backdrop target pool when idle so zero backdrop VRAM stays
    /// resident after the idle trim timer fires.
    pub fn trim_idle(&self) {
        let mut s = self.state.borrow_mut();
        s.pool.clear();
    }

    /// How many blurred backdrops it has made (a panel area each), for tests that check
    /// they are kept.
    #[cfg(feature = "test-support")]
    pub fn made(&self) -> usize {
        self.state.borrow().made
    }

    /// How many shadow pictures it has made (a panel size each), for tests that check they
    /// are kept.
    #[cfg(feature = "test-support")]
    pub fn shadows_made(&self) -> usize {
        self.state.borrow().shadows_made
    }

    /// The state, ready to make pictures on `ctx`'s device.
    fn ready(
        &self,
        ctx: &ID2D1DeviceContext,
        dev: &Rc<DeviceState>,
    ) -> Result<RefMut<'_, State>, WinError> {
        let mut s = self.state.borrow_mut();
        if !s.dev.as_ref().is_some_and(|d| Rc::ptr_eq(d, dev)) {
            *s = State::default();
            s.dev = Some(Rc::clone(dev));
        }
        if s.ctx.is_none() {
            // SAFETY: plain calls on live objects.
            let own = unsafe {
                let own = ctx
                    .GetDevice()
                    .and_then(|d| d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE))
                    .map_err(win("render: acrylic device context"))?;
                own.SetDpi(96.0, 96.0);
                own
            };
            s.ctx = Some(own);
        }
        Ok(s)
    }
}

impl Painter<'_> {
    /// Fills `shape` (corners rounded to `radius`) with acrylic over `under`, by `recipe`,
    /// with the blur's standard deviation `sigma` in pixels. `area` is the part of the
    /// picture, in the painter's coordinates, kept blurred for this panel: it should cover
    /// the panel. Outside the selection's hole the backdrop is dimmed as the screen around
    /// it.
    ///
    /// Returns false, painting nothing, when `area` is not on the picture.
    #[allow(clippy::too_many_arguments, reason = "one panel's full description")]
    pub(crate) fn acrylic(
        &mut self,
        under: &Under<'_>,
        shape: RectF,
        radius: f32,
        area: Rect,
        recipe: &Recipe,
        sigma: f32,
    ) -> bool {
        // A contrast theme has no acrylic: the caller fills the panel solid.
        if crate::contrast::is_on() {
            return false;
        }
        let size = under.image.size();
        let picture = Rect {
            left: under.origin.x,
            top: under.origin.y,
            right: under
                .origin
                .x
                .saturating_add(i32::try_from(size.w).unwrap_or(i32::MAX)),
            bottom: under
                .origin
                .y
                .saturating_add(i32::try_from(size.h).unwrap_or(i32::MAX)),
        };
        let Some(area) = area.intersect(&picture) else {
            return false;
        };
        if !Rc::ptr_eq(&under.image.dev, &self.target.dev) {
            self.fail(WinError::new(
                "render: acrylic over an image of another device",
                D2DERR_WRONG_RESOURCE_DOMAIN.0,
            ));
            return true;
        }
        let key = SurfaceKey {
            area: area.translate(-under.origin.x, -under.origin.y),
            recipe: *recipe,
            sigma,
        };
        let shape_px = Rect {
            left: shape.left.floor() as i32,
            top: shape.top.floor() as i32,
            right: shape.right.ceil() as i32,
            bottom: shape.bottom.ceil() as i32,
        };
        let needed_area = shape_px
            .intersect(&picture)
            .unwrap_or(area)
            .translate(-under.origin.x, -under.origin.y);
        let backdrop = under.backdrop;
        let backdrop_dim = backdrop.dim.get();
        let at = (area.left as f32, area.top as f32);
        let k = if backdrop_dim > 0.0 {
            (under.dim / backdrop_dim).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let hole = under.hole;
        let near_hole = hole.len() >= 3 && overlaps(hole, shape);
        let rect_hole = near_hole.then(|| axis_aligned(hole)).flatten();
        // A freeform shape whose outline stays clear of the panel: which side it is on.
        let side = (near_hole && rect_hole.is_none())
            .then(|| clear_of_outline(hole, shape, 2.0))
            .flatten();
        // A panel all outside a freeform shape (inside its bounds only) is painted as one
        // outside its bounds: the dimmed backdrop over the plain one, with no layer or
        // polygon, and the same pixels at its corners wherever it stands.
        let hole_inside = near_hole && side != Some(false);
        // The dimmed backdrop shows only outside the hole. A panel all inside it (a toolbar
        // standing in a large selection, a flyout, the lens over it) draws none of it, so
        // it is not made for that panel either: one blurred picture a panel, not two.
        let lit = match rect_hole {
            Some(h) => around(shape, h).next().is_none(),
            None => side == Some(true),
        };
        let need_plain = k < 1.0 || hole_inside;
        let need_dimmed = k > 0.0 && !lit;
        let surface = backdrop
            .ready(&self.target.res.ctx, &self.target.dev)
            .and_then(|mut s| {
                let noise = noise(&mut s)?;
                let (plain, dimmed, scale, offset) = surface(
                    &mut s,
                    &under.image.bitmap,
                    key,
                    needed_area,
                    backdrop_dim,
                    need_plain,
                    need_dimmed,
                )?;
                Ok((plain, dimmed, scale, offset, noise))
            });
        let (plain, dimmed, brush_scale, brush_offset, noise) = match surface {
            Ok(s) => s,
            Err(e) => {
                self.fail(e);
                return true;
            }
        };
        let res = &self.target.res;
        let place_scaled = |brush: &ID2D1BitmapBrush1, at: (f32, f32), scale: f32, opacity: f32| {
            let props = brush_properties_scaled(opacity, at, scale);
            // SAFETY: plain values into a live brush.
            unsafe {
                brush.SetTransform(&props.transform);
                brush.SetOpacity(props.opacity);
            }
        };
        let backdrop_at = (at.0 + brush_offset.0, at.1 + brush_offset.1);
        // SAFETY: drawing between BeginDraw and EndDraw with resources of this device; the
        // layer's parameters are released after the layer is popped.
        let drawn = unsafe {
            (|| -> windows::core::Result<()> {
                let shape_rr = rounded(shape, radius);
                if let Some(plain) = plain.as_ref().filter(|_| need_plain) {
                    place_scaled(plain, backdrop_at, brush_scale, 1.0);
                    res.ctx.FillRoundedRectangle(&shape_rr, plain);
                }
                if let Some(dimmed) = dimmed.as_ref().filter(|_| need_dimmed) {
                    if let Some(hole) = rect_hole {
                        // A rectangular hole: the dimmed backdrop over the plain one in the
                        // bands around it, each clipped on whole pixels (the hole's edges
                        // are), as the mask below paints it, without geometries.
                        place_scaled(dimmed, backdrop_at, brush_scale, k);
                        for band in around(shape, hole) {
                            res.ctx
                                .PushAxisAlignedClip(&rect(band), D2D1_ANTIALIAS_MODE_ALIASED);
                            res.ctx.FillRoundedRectangle(&shape_rr, dimmed);
                            res.ctx.PopAxisAlignedClip();
                        }
                    } else if hole_inside {
                        place_scaled(dimmed, backdrop_at, brush_scale, 1.0);
                        let mask: ID2D1Geometry = res
                            .factory
                            .CreateRoundedRectangleGeometry(&shape_rr)?
                            .cast()?;
                        let outside = res.factory.CreatePathGeometry()?;
                        let sink = outside.Open()?;
                        sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
                        let corners = [
                            vec2!(shape.left, shape.top),
                            vec2!(shape.right, shape.top),
                            vec2!(shape.right, shape.bottom),
                            vec2!(shape.left, shape.bottom),
                        ];
                        sink.BeginFigure(corners[0], D2D1_FIGURE_BEGIN_FILLED);
                        sink.AddLines(&corners[1..]);
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        if let [first, rest @ ..] = hole {
                            sink.BeginFigure(vec2!(first.x, first.y), D2D1_FIGURE_BEGIN_FILLED);
                            super::add_lines_chunked(&sink, rest);
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        }
                        sink.Close()?;
                        let mut params = D2D1_LAYER_PARAMETERS1 {
                            contentBounds: rect(shape),
                            geometricMask: ManuallyDrop::new(Some(mask)),
                            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                            maskTransform: brush_properties(1.0, (0.0, 0.0)).transform,
                            opacity: k,
                            opacityBrush: ManuallyDrop::new(None),
                            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                        };
                        res.ctx.PushLayer(&params, None);
                        res.ctx.FillGeometry(&outside, dimmed, None::<&ID2D1Brush>);
                        res.ctx.PopLayer();
                        ManuallyDrop::drop(&mut params.geometricMask);
                    } else {
                        place_scaled(dimmed, backdrop_at, brush_scale, k);
                        res.ctx.FillRoundedRectangle(&shape_rr, dimmed);
                    }
                }
                if recipe.noise > 0.0 {
                    place_scaled(&noise, (shape.left, shape.top), 1.0, recipe.noise);
                    res.ctx.FillRoundedRectangle(&shape_rr, &noise);
                }
                Ok(())
            })()
        };
        if let Err(e) = drawn {
            self.fail(win("render: acrylic")(e));
        }
        true
    }

    /// A soft shadow of the rounded rectangle `r` (corners rounded to `radius`), made of
    /// `layers`, painted with `opacity`. The shadow picture is kept in `backdrop` for each
    /// size.
    pub(crate) fn soft_shadow(
        &mut self,
        backdrop: &Backdrop,
        r: RectF,
        radius: f32,
        layers: &[ShadowLayer],
        opacity: f32,
    ) {
        let (w, h) = ((r.right - r.left).round(), (r.bottom - r.top).round());
        if w < 1.0 || h < 1.0 || opacity <= 0.0 || layers.is_empty() {
            return;
        }
        let target = RectF {
            left: r.left,
            top: r.top,
            right: r.left + w,
            bottom: r.top + h,
        };
        self.soft_shadow_sized(
            backdrop,
            target,
            (w as u32, h as u32),
            radius,
            layers,
            opacity,
        );
    }

    /// Like [`Painter::soft_shadow`], but keys the cached shadow bitmap by `cache_size` and
    /// draws it into `r` (plus the shadow's margin), so a panel whose height varies slightly
    /// while morphing reuses the pre-cached bar shadow with zero per-frame shadow rebuilds.
    pub(crate) fn soft_shadow_sized(
        &mut self,
        backdrop: &Backdrop,
        r: RectF,
        cache_size: (u32, u32),
        radius: f32,
        layers: &[ShadowLayer],
        opacity: f32,
    ) {
        // A contrast theme has no shadows.
        if crate::contrast::is_on()
            || cache_size.0 < 1
            || cache_size.1 < 1
            || r.right <= r.left
            || r.bottom <= r.top
            || opacity <= 0.0
            || layers.is_empty()
        {
            return;
        }
        // Horizontal 3-slice template when the panel is wide enough that its middle
        // columns have identical blurred shadow profiles (past both rounded corners'
        // Gaussian blur support). Every breadcrumb, tooltip, and bar of the same height
        // shares one cached shadow bitmap across all widths with zero GPU rebuilds.
        let r_w = r.right - r.left;
        let cap = shadow_cap(radius, layers);
        let tpl_w = 2 * cap + SHADOW_MID_PX;
        let use_slices = cache_size.0 >= tpl_w && (r_w - cache_size.0 as f32).abs() < 0.01;
        let key_w = if use_slices { tpl_w } else { cache_size.0 };
        let shadow = backdrop
            .ready(&self.target.res.ctx, &self.target.dev)
            .and_then(|mut s| shadow(&mut s, (key_w, cache_size.1, radius), layers));
        let (bitmap, margin) = match shadow {
            Ok(s) => s,
            Err(e) => return self.fail(e),
        };
        let alpha = opacity.min(1.0);
        if use_slices {
            let bmp_w = (tpl_w + 2 * margin as u32) as f32;
            let bmp_h = (cache_size.1 + 2 * margin as u32) as f32;
            let cap_f = cap as f32;
            let dest_top = r.top - margin;
            let dest_bottom = r.bottom + margin;
            let dest_left = r.left - margin;
            let dest_right = r.right + margin;
            // Snap the two slice joins to whole pixels so per-primitive AA never splits
            // a pixel across adjacent DrawBitmap calls when `r.left` is fractional.
            let split_l = (r.left + cap_f).ceil();
            let split_r = (r.right - cap_f).floor();
            let left_src_r = split_l - dest_left;
            let right_src_l = bmp_w - (dest_right - split_r);
            let mid_src_l = margin + cap_f + 1.0;
            let mid_src_r = mid_src_l + (SHADOW_MID_PX - 2) as f32;
            let draw = |dest: RectF, src: RectF| {
                // SAFETY: drawing a bitmap of this device between BeginDraw and EndDraw.
                unsafe {
                    self.target.res.ctx.DrawBitmap(
                        &bitmap,
                        Some(&rect(dest)),
                        alpha,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        Some(&rect(src)),
                        None,
                    );
                }
            };
            draw(
                RectF {
                    left: dest_left,
                    top: dest_top,
                    right: split_l,
                    bottom: dest_bottom,
                },
                RectF {
                    left: 0.0,
                    top: 0.0,
                    right: left_src_r,
                    bottom: bmp_h,
                },
            );
            if split_l < split_r {
                draw(
                    RectF {
                        left: split_l,
                        top: dest_top,
                        right: split_r,
                        bottom: dest_bottom,
                    },
                    RectF {
                        left: mid_src_l,
                        top: 0.0,
                        right: mid_src_r,
                        bottom: bmp_h,
                    },
                );
            }
            draw(
                RectF {
                    left: split_r,
                    top: dest_top,
                    right: dest_right,
                    bottom: dest_bottom,
                },
                RectF {
                    left: right_src_l,
                    top: 0.0,
                    right: bmp_w,
                    bottom: bmp_h,
                },
            );
            return;
        }
        let dest = RectF {
            left: r.left - margin,
            top: r.top - margin,
            right: r.right + margin,
            bottom: r.bottom + margin,
        };
        // SAFETY: drawing a bitmap of this device between BeginDraw and EndDraw.
        unsafe {
            self.target.res.ctx.DrawBitmap(
                &bitmap,
                Some(&rect(dest)),
                alpha,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            )
        };
    }

    /// Fills the part of the rounded rectangle `r` that the same rectangle moved down by
    /// `shift` does not cover: a band along its top (`shift` > 0) or bottom (`shift` < 0)
    /// edge, as a CSS `box-shadow: inset 0 <shift> 0`.
    pub(crate) fn fill_round_band(&mut self, r: RectF, radius: f32, shift: f32, bgra: [u8; 4]) {
        if !self.visible(r) {
            return;
        }
        let w = (r.right - r.left).max(0.0);
        let h = (r.bottom - r.top).max(0.0);
        let local = RectF {
            left: 0.0,
            top: 0.0,
            right: w,
            bottom: h,
        };
        let moved = RectF {
            left: 0.0,
            top: shift,
            right: w,
            bottom: h + shift,
        };
        // Keyed by local size so a gliding switch pill (Photo<->Video morph) reuses one
        // cached geometry across every X position instead of rebuilding it each frame.
        let key = [
            BAND_GEOMETRY,
            w.to_bits(),
            h.to_bits(),
            radius.to_bits(),
            shift.to_bits(),
            0,
            0,
            0,
        ];
        let band = self.geometry(key, |factory| {
            // SAFETY: geometries are made, combined and closed before they are used.
            unsafe {
                let whole = factory.CreateRoundedRectangleGeometry(&rounded(local, radius))?;
                let cut = factory.CreateRoundedRectangleGeometry(&rounded(moved, radius))?;
                let band = factory.CreatePathGeometry()?;
                let sink = band.Open()?;
                whole.CombineWithGeometry(
                    &cut,
                    D2D1_COMBINE_MODE_EXCLUDE,
                    None,
                    FLATTENING,
                    &sink,
                )?;
                sink.Close()?;
                band.cast()
            }
        });
        if let Some(band) = band {
            self.translate(r.left, r.top, |p| p.fill_geometry(&band, bgra));
        }
    }
}

/// Brush properties: `opacity`, the brush's top-left moved to `at`.
fn brush_properties(opacity: f32, at: (f32, f32)) -> D2D1_BRUSH_PROPERTIES {
    brush_properties_scaled(opacity, at, 1.0)
}

/// Brush properties: `opacity`, scaled uniformly by `scale` and translated to `at`.
fn brush_properties_scaled(opacity: f32, at: (f32, f32), scale: f32) -> D2D1_BRUSH_PROPERTIES {
    let mut p = D2D1_BRUSH_PROPERTIES {
        opacity,
        ..Default::default()
    };
    p.transform.M11 = scale;
    p.transform.M22 = scale;
    p.transform.M31 = at.0;
    p.transform.M32 = at.1;
    p
}

/// A brush painting `bitmap`, beyond its edges by `extend`. Brushes work in every device
/// context of the device, so the backdrop's own context makes them for the painters'.
fn bitmap_brush(
    ctx: &ID2D1DeviceContext,
    bitmap: &ID2D1Bitmap1,
    extend: D2D1_EXTEND_MODE,
) -> windows::core::Result<ID2D1BitmapBrush1> {
    let props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
        extendModeX: extend,
        extendModeY: extend,
        interpolationMode: D2D1_INTERPOLATION_MODE_LINEAR,
    };
    // SAFETY: a bitmap of this device; the properties outlive the call.
    unsafe {
        ctx.CreateBitmapBrush(
            bitmap,
            Some(&props),
            Some(&brush_properties(1.0, (0.0, 0.0))),
        )
    }
}

/// The rectangle `polygon` is, when it is one: four corners on whole pixels, as
/// `overlay`'s hole of a rectangular selection lists them.
fn axis_aligned(polygon: &[PointF]) -> Option<RectF> {
    let [a, b, c, d] = polygon else {
        return None;
    };
    let whole = |v: f32| v.fract() == 0.0;
    let rect = a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x && a.x < b.x && a.y < d.y;
    (rect && [a.x, a.y, c.x, c.y].into_iter().all(whole)).then_some(RectF {
        left: a.x,
        top: a.y,
        right: c.x,
        bottom: c.y,
    })
}

/// The parts of `outer` outside `hole`: up to four bands, above, below, left and right.
fn around(outer: RectF, hole: RectF) -> impl Iterator<Item = RectF> {
    let (top, bottom) = (
        hole.top.clamp(outer.top, outer.bottom),
        hole.bottom.clamp(outer.top, outer.bottom),
    );
    [
        RectF {
            bottom: top,
            ..outer
        },
        RectF {
            top: bottom,
            ..outer
        },
        RectF {
            top,
            bottom,
            right: hole.left.clamp(outer.left, outer.right),
            ..outer
        },
        RectF {
            top,
            bottom,
            left: hole.right.clamp(outer.left, outer.right),
            ..outer
        },
    ]
    .into_iter()
    .filter(|r| r.left < r.right && r.top < r.bottom)
}

/// Whether the bounds of `polygon` overlap `r`.
fn overlaps(polygon: &[PointF], r: RectF) -> bool {
    let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in polygon {
        left = left.min(p.x);
        top = top.min(p.y);
        right = right.max(p.x);
        bottom = bottom.max(p.y);
    }
    left < r.right && right > r.left && top < r.bottom && bottom > r.top
}

/// Whether the closed outline through `points` stays clear of `area` by more than `reach`
/// pixels, and then on which side of it `area` lies: `Some(true)` when all of `area` is
/// inside the shape (by the even-odd rule, as the shape is filled), `Some(false)` when all
/// of it is outside, `None` when the outline passes within `reach` of `area` (or has too
/// few points to be a shape).
///
/// Every edge is looked at, a few comparisons each: next to nothing beside making the
/// shape's geometry and filling it, which a part clear of the outline is spared.
pub(crate) fn clear_of_outline(points: &[PointF], area: RectF, reach: f32) -> Option<bool> {
    if points.len() < 3 {
        return None;
    }
    let f = |v: f32| f64::from(v);
    let reach = f64::from(reach);
    let (left, top) = (f(area.left) - reach, f(area.top) - reach);
    let (right, bottom) = (f(area.right) + reach, f(area.bottom) + reach);
    // A point of `area`, for the side: with no edge through `area`, any will do.
    let (cx, cy) = (
        (f(area.left) + f(area.right)) / 2.0,
        (f(area.top) + f(area.bottom)) / 2.0,
    );
    let mut inside = false;
    let last = points.last()?;
    let (mut ax, mut ay) = (f64::from(last.x), f64::from(last.y));
    for b in points {
        let (bx, by) = (f64::from(b.x), f64::from(b.y));
        // The edge's own rectangle meets the grown area: it passes through it unless all
        // four corners lie strictly on one side of its line.
        if ax.max(bx) >= left && ax.min(bx) <= right && ay.max(by) >= top && ay.min(by) <= bottom {
            let side = |x: f64, y: f64| (bx - ax) * (y - ay) - (by - ay) * (x - ax);
            let corners = [
                side(left, top),
                side(right, top),
                side(right, bottom),
                side(left, bottom),
            ];
            let one_side = corners.iter().all(|s| *s > 0.0) || corners.iter().all(|s| *s < 0.0);
            if !one_side {
                return None;
            }
        }
        // Even-odd: the edges crossing the line to the right of the point.
        if (ay <= cy) != (by <= cy) && ax + (cy - ay) * (bx - ax) / (by - ay) > cx {
            inside = !inside;
        }
        (ax, ay) = (bx, by);
    }
    Some(inside)
}

/// The device context of `s`, which [`Backdrop::ready`] made.
fn own_context(s: &State) -> Result<ID2D1DeviceContext, WinError> {
    s.ctx.clone().ok_or(WinError::new(
        "render: acrylic without a device context",
        E_UNEXPECTED.0,
    ))
}

/// Whether `key` uses the 0.25x downscaled blur pass.
fn use_downscaled_blur(key: SurfaceKey) -> bool {
    let pixels = u64::from(key.area.width()) * u64::from(key.area.height());
    key.sigma >= DOWNSCALE_MIN_SIGMA && pixels >= DOWNSCALE_MIN_PIXELS
}

/// The backdrop of `key`, ensuring the needed (`plain` / `dimmed`) variants are built from
/// `source` lazily on first use. For full-resolution panels, also reuses any cached
/// full-resolution surface with the same recipe and blur sigma whose area contains
/// `needed_area`, since `D2D1Border(Mirror)` mirrors the entire `source` bitmap and every
/// interior sample is identical.
#[allow(clippy::type_complexity)]
fn surface(
    s: &mut State,
    source: &ID2D1Bitmap1,
    key: SurfaceKey,
    needed_area: Rect,
    dim: f32,
    need_plain: bool,
    need_dimmed: bool,
) -> Result<
    (
        Option<ID2D1BitmapBrush1>,
        Option<ID2D1BitmapBrush1>,
        f32,
        (f32, f32),
    ),
    WinError,
> {
    if s.source.as_ref() != Some(source) {
        recycle_surfaces(s);
        s.source = Some(source.clone());
    }
    // Zero-shift LRU via monotonic `tick`: a panel that moves pushes out its own oldest
    // slot, not the backdrop of one that stays.
    s.tick = s.tick.wrapping_add(1);
    let now_tick = s.tick;
    let found = s.surfaces.iter().position(|x| x.key == key).or_else(|| {
        (!use_downscaled_blur(key)).then(|| {
            s.surfaces.iter().position(|x| {
                x.scale == 1.0
                    && x.key.recipe == key.recipe
                    && x.key.sigma == key.sigma
                    && x.key.area.intersect(&needed_area) == Some(needed_area)
            })
        })?
    });
    let idx = if let Some(i) = found {
        s.surfaces[i].used = now_tick;
        i
    } else {
        let fresh = Surface {
            key,
            scale: 1.0,
            offset: (0.0, 0.0),
            plain: None,
            dimmed: None,
            used: now_tick,
        };
        s.made += 1;
        if s.surfaces.len() >= KEEP {
            let evict = s
                .surfaces
                .iter()
                .enumerate()
                .min_by_key(|(_, x)| x.used)
                .map_or(0, |(i, _)| i);
            let old = std::mem::replace(&mut s.surfaces[evict], fresh);
            if let Some(t) = old.plain {
                recycle_target(&mut s.pool, t);
            }
            if let Some(t) = old.dimmed {
                recycle_target(&mut s.pool, t);
            }
            evict
        } else {
            s.surfaces.push(fresh);
            s.surfaces.len() - 1
        }
    };
    let build_plain = need_plain && s.surfaces[idx].plain.is_none();
    let build_dimmed = need_dimmed && s.surfaces[idx].dimmed.is_none();
    if build_plain || build_dimmed {
        let entry_key = s.surfaces[idx].key;
        let ctx = own_context(s)?;
        let fx = acrylic_effects(s, &ctx)?;
        let (plain, dimmed, scale, offset) = build_surface_variants(
            &ctx,
            &fx,
            &mut s.pool,
            source,
            entry_key,
            dim,
            build_plain,
            build_dimmed,
        )
        .map_err(win("render: acrylic backdrop"))?;
        let entry = &mut s.surfaces[idx];
        entry.scale = scale;
        entry.offset = offset;
        if let Some(p) = plain {
            entry.plain = Some(p);
        }
        if let Some(d) = dimmed {
            entry.dimmed = Some(d);
        }
    }
    let entry = &s.surfaces[idx];
    let shift_x = (entry.key.area.left - key.area.left) as f32;
    let shift_y = (entry.key.area.top - key.area.top) as f32;
    Ok((
        entry.plain.as_ref().map(|t| t.brush.clone()),
        entry.dimmed.as_ref().map(|t| t.brush.clone()),
        entry.scale,
        (entry.offset.0 + shift_x, entry.offset.1 + shift_y),
    ))
}

fn acrylic_effects(s: &mut State, ctx: &ID2D1DeviceContext) -> Result<AcrylicEffects, WinError> {
    if let Some(fx) = &s.effects {
        return Ok(fx.clone());
    }
    let fx = make_acrylic_effects(ctx).map_err(win("render: acrylic effects"))?;
    s.effects = Some(fx.clone());
    Ok(fx)
}

fn make_acrylic_effects(ctx: &ID2D1DeviceContext) -> windows::core::Result<AcrylicEffects> {
    let scale_down = effect(ctx, &CLSID_D2D1Scale)?;
    let matrix = effect(ctx, &CLSID_D2D1ColorMatrix)?;
    let border = effect(ctx, &CLSID_D2D1Border)?;
    let blur = effect(ctx, &CLSID_D2D1GaussianBlur)?;
    let lum_flood = effect(ctx, &CLSID_D2D1Flood)?;
    let lum_blend = effect(ctx, &CLSID_D2D1Blend)?;
    let tint_flood = effect(ctx, &CLSID_D2D1Flood)?;
    let tint_blend = effect(ctx, &CLSID_D2D1Blend)?;
    let inv = 1.0 / DOWNSCALE_STEP as f32;
    set(
        &scale_down,
        D2D1_SCALE_PROP_SCALE.0,
        D2D1_PROPERTY_TYPE_VECTOR2,
        &floats2(&[inv, inv]),
    )?;
    set_enum(
        &scale_down,
        D2D1_SCALE_PROP_INTERPOLATION_MODE.0,
        D2D1_SCALE_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR.0,
    )?;
    set_enum(
        &scale_down,
        D2D1_SCALE_PROP_BORDER_MODE.0,
        D2D1_BORDER_MODE_HARD.0,
    )?;
    // Straight: the matrix reads the picture's colours as they are, and its last row makes
    // alpha 1, whatever the frozen picture holds there.
    set_enum(
        &matrix,
        D2D1_COLORMATRIX_PROP_ALPHA_MODE.0,
        D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT.0,
    )?;
    set(
        &matrix,
        D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT.0,
        D2D1_PROPERTY_TYPE_BOOL,
        &1i32.to_ne_bytes(),
    )?;
    set_enum(
        &border,
        D2D1_BORDER_PROP_EDGE_MODE_X.0,
        D2D1_BORDER_EDGE_MODE_MIRROR.0,
    )?;
    set_enum(
        &border,
        D2D1_BORDER_PROP_EDGE_MODE_Y.0,
        D2D1_BORDER_EDGE_MODE_MIRROR.0,
    )?;
    set_enum(
        &blur,
        D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0,
        D2D1_BORDER_MODE_HARD.0,
    )?;
    set_enum(
        &lum_blend,
        D2D1_BLEND_PROP_MODE.0,
        D2D1_BLEND_MODE_LUMINOSITY.0,
    )?;
    set_enum(&tint_blend, D2D1_BLEND_PROP_MODE.0, D2D1_BLEND_MODE_COLOR.0)?;
    // SAFETY: plain calls on live effects and context of this device.
    let (scaled_down, blurred, solid_brush) = unsafe {
        let scaled_down = scale_down.GetOutput()?;
        border.SetInput(0, &matrix.GetOutput()?, false);
        blur.SetInput(0, &border.GetOutput()?, false);
        lum_blend.SetInput(1, &lum_flood.GetOutput()?, false);
        tint_blend.SetInput(1, &tint_flood.GetOutput()?, false);
        let blurred = blur.GetOutput()?;
        let solid_brush = ctx.CreateSolidColorBrush(&color([0xff; 4]), None)?;
        (scaled_down, blurred, solid_brush)
    };
    Ok(AcrylicEffects {
        scale_down,
        scaled_down,
        matrix,
        blur,
        blurred,
        lum_flood,
        lum_blend,
        tint_flood,
        tint_blend,
        solid_brush,
    })
}

/// The colour matrix of CSS `saturate(s)` blended toward cool-slate [`DIM_RGB`] by `dim`
/// (with `k = 1.0 - dim`, keeping `plain` at `dim = 0.0` unchanged) and alpha made 1, as
/// Direct2D's 5x4 matrix: one row per input (R, G, B, A, 1), one column per output (R, G, B, A).
#[rustfmt::skip]
fn dim_matrix(s: f32, dim: f32) -> [f32; 20] {
    let dim = dim.clamp(0.0, 1.0);
    let k = 1.0 - dim;
    let (r, g, b) = (0.213, 0.715, 0.072);
    let [dr, dg, db] = if dim > 0.0 {
        DIM_RGB.map(|c| f32::from(c) / 255.0 * dim)
    } else {
        [0.0, 0.0, 0.0]
    };
    [
        (r + (1.0 - r) * s) * k, (r - r * s) * k,         (r - r * s) * k,         0.0,
        (g - g * s) * k,         (g + (1.0 - g) * s) * k, (g - g * s) * k,         0.0,
        (b - b * s) * k,         (b - b * s) * k,         (b + (1.0 - b) * s) * k, 0.0,
        0.0,                     0.0,                     0.0,                     0.0,
        dr,                      dg,                      db,                      1.0,
    ]
}

fn floats2(values: &[f32; 2]) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (dst, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        *dst = v.to_ne_bytes();
    }
    out
}

fn floats4(values: &[f32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (dst, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        *dst = v.to_ne_bytes();
    }
    out
}

fn floats20(values: &[f32; 20]) -> [u8; 80] {
    let mut out = [0u8; 80];
    for (dst, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        *dst = v.to_ne_bytes();
    }
    out
}

/// Premultiplied RGBA of `bgra` (straight alpha), as the flood effect hands colours on.
fn premultiplied(bgra: [u8; 4]) -> [f32; 4] {
    let [r, g, b, a] = rgba(bgra);
    [r * a, g * a, b * a, a]
}

/// Straight-alpha RGBA of `bgra`, for effect properties.
fn rgba(bgra: [u8; 4]) -> [f32; 4] {
    let D2D1_COLOR_F { r, g, b, a } = color(bgra);
    [r, g, b, a]
}

fn set(
    e: &ID2D1Effect,
    index: i32,
    kind: D2D1_PROPERTY_TYPE,
    data: &[u8],
) -> windows::core::Result<()> {
    let index = u32::try_from(index).unwrap_or_default();
    // SAFETY: `data` holds a value of `kind`, as the property expects.
    unsafe { e.SetValue(index, kind, data) }
}

fn set_enum(e: &ID2D1Effect, index: i32, value: i32) -> windows::core::Result<()> {
    set(e, index, D2D1_PROPERTY_TYPE_ENUM, &value.to_ne_bytes())
}

fn set_float(e: &ID2D1Effect, index: i32, value: f32) -> windows::core::Result<()> {
    set(e, index, D2D1_PROPERTY_TYPE_FLOAT, &value.to_ne_bytes())
}

fn effect(ctx: &ID2D1DeviceContext, id: &GUID) -> windows::core::Result<ID2D1Effect> {
    // SAFETY: a built-in effect's class id.
    unsafe { ctx.CreateEffect(id) }
}

/// A new bitmap of `size`, premultiplied BGRA, holding `data` (rows of `size.width * 4`
/// bytes) when given.
fn new_bitmap(
    ctx: &ID2D1DeviceContext,
    size: D2D_SIZE_U,
    options: D2D1_BITMAP_OPTIONS,
    data: Option<&[u8]>,
) -> windows::core::Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: options,
        ..Default::default()
    };
    // SAFETY: `data`, when given, holds `size.height` rows of `size.width * 4` bytes (the
    // callers make it so); `props` outlives the call.
    unsafe {
        ctx.CreateBitmap(
            size,
            data.map(|d| d.as_ptr().cast()),
            size.width * 4,
            &props,
        )
    }
}

fn recycle_target(pool: &mut Vec<CachedTarget>, target: CachedTarget) {
    if pool.len() < POOL_KEEP {
        pool.push(target);
    }
}

fn recycle_surfaces(s: &mut State) {
    for surf in s.surfaces.drain(..) {
        if let Some(t) = surf.plain {
            recycle_target(&mut s.pool, t);
        }
        if let Some(t) = surf.dimmed {
            recycle_target(&mut s.pool, t);
        }
    }
}

/// Paints with `draw` into an existing target bitmap `target`, cleared to transparent, on the
/// backdrop's own context.
fn paint_into_existing(
    ctx: &ID2D1DeviceContext,
    target: &ID2D1Bitmap1,
    draw: impl FnOnce(&ID2D1DeviceContext) -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    // SAFETY: the context is ours and draws nothing else meanwhile; its target is
    // released after.
    unsafe {
        ctx.SetTarget(target);
        ctx.BeginDraw();
        ctx.Clear(None);
        let drawn = draw(ctx);
        let ended = ctx.EndDraw(None, None);
        ctx.SetTarget(None::<&ID2D1Image>);
        drawn?;
        ended?;
    }
    Ok(())
}

/// Paints with `draw` into a new target bitmap of `size`, cleared to transparent, on the
/// backdrop's own context.
fn paint_into(
    ctx: &ID2D1DeviceContext,
    size: D2D_SIZE_U,
    draw: impl FnOnce(&ID2D1DeviceContext) -> windows::core::Result<()>,
) -> windows::core::Result<ID2D1Bitmap1> {
    let target = new_bitmap(ctx, size, D2D1_BITMAP_OPTIONS_TARGET, None)?;
    paint_into_existing(ctx, &target, draw)?;
    Ok(target)
}

/// Makes the requested plain and/or dimmed backdrops of `key` from `source`: saturated,
/// blurred (mirrored at the picture's edges, as nothing is beyond them), then the luminosity
/// layer and the tint over it, reusing `fx`'s cached Direct2D effects and any matching-size
/// target surfaces in `pool`. Large high-sigma panels route through a 0.25x downscaled blur
/// and upscale seamlessly via the returned brush scale and offset.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn build_surface_variants(
    ctx: &ID2D1DeviceContext,
    fx: &AcrylicEffects,
    pool: &mut Vec<CachedTarget>,
    source: &ID2D1Bitmap1,
    key: SurfaceKey,
    dim: f32,
    build_plain: bool,
    build_dimmed: bool,
) -> windows::core::Result<(Option<CachedTarget>, Option<CachedTarget>, f32, (f32, f32))> {
    let a = key.area;
    let downscale = use_downscaled_blur(key);
    let (size, from, blur_sigma, brush_scale, brush_offset) = if downscale {
        let step = DOWNSCALE_STEP;
        // Pad by one downscaled cell on each side so bilinear upsampling inside `a`
        // never clamps on the border texel.
        let x0 = (a.left - step).div_euclid(step) * step;
        let y0 = (a.top - step).div_euclid(step) * step;
        let x1 = (a.right + 2 * step - 1).div_euclid(step) * step;
        let y1 = (a.bottom + 2 * step - 1).div_euclid(step) * step;
        let w = ((x1 - x0) / step).max(1) as u32;
        let h = ((y1 - y0) / step).max(1) as u32;
        (
            D2D_SIZE_U {
                width: w,
                height: h,
            },
            D2D_RECT_F {
                left: (x0 / step) as f32,
                top: (y0 / step) as f32,
                right: (x1 / step) as f32,
                bottom: (y1 / step) as f32,
            },
            key.sigma / step as f32,
            step as f32,
            ((x0 - a.left) as f32, (y0 - a.top) as f32),
        )
    } else {
        (
            D2D_SIZE_U {
                width: a.width(),
                height: a.height(),
            },
            D2D_RECT_F {
                left: a.left as f32,
                top: a.top as f32,
                right: a.right as f32,
                bottom: a.bottom as f32,
            },
            key.sigma,
            1.0,
            (0.0, 0.0),
        )
    };
    let r = key.recipe;
    let whole = D2D_RECT_F {
        left: 0.0,
        top: 0.0,
        right: size.width as f32,
        bottom: size.height as f32,
    };

    // SAFETY: plain calls on live cached effects of this device; `source` is detached below.
    unsafe {
        if downscale {
            fx.scale_down.SetInput(0, source, false);
            fx.matrix.SetInput(0, &fx.scaled_down, false);
        } else {
            fx.matrix.SetInput(0, source, false);
        }
    }
    let res = (|| -> windows::core::Result<_> {
        set_float(
            &fx.blur,
            D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0,
            blur_sigma,
        )?;
        // WinUI's recipe: the luminosity colour's lightness under the backdrop's hue and
        // saturation, then the tint's hue and saturation over that lightness. Input 0 of
        // Direct2D's blend effect is the backdrop (destination), input 1 the colour (source).
        let finished: ID2D1Image = if r.blend {
            let mut image = fx.blurred.clone();
            if r.luminosity[3] > 0 {
                set(
                    &fx.lum_flood,
                    D2D1_FLOOD_PROP_COLOR.0,
                    D2D1_PROPERTY_TYPE_VECTOR4,
                    &floats4(&premultiplied(r.luminosity)),
                )?;
                // SAFETY: live effects of this device.
                image = unsafe {
                    fx.lum_blend.SetInput(0, &image, false);
                    fx.lum_blend.GetOutput()?
                };
            }
            if r.tint[3] > 0 {
                set(
                    &fx.tint_flood,
                    D2D1_FLOOD_PROP_COLOR.0,
                    D2D1_PROPERTY_TYPE_VECTOR4,
                    &floats4(&premultiplied(r.tint)),
                )?;
                // SAFETY: live effects of this device.
                image = unsafe {
                    fx.tint_blend.SetInput(0, &image, false);
                    fx.tint_blend.GetOutput()?
                };
            }
            image
        } else {
            fx.blurred.clone()
        };
        let mut paint = |d: f32| -> windows::core::Result<CachedTarget> {
            set(
                &fx.matrix,
                D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0,
                D2D1_PROPERTY_TYPE_MATRIX_5X4,
                &floats20(&dim_matrix(r.saturation, d)),
            )?;
            let draw = |ctx: &ID2D1DeviceContext| -> windows::core::Result<()> {
                let origin = vec2!(0.0, 0.0);
                // SAFETY: drawing images of this device between BeginDraw and EndDraw.
                unsafe {
                    ctx.DrawImage(
                        &finished,
                        Some(&origin),
                        Some(&from),
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        D2D1_COMPOSITE_MODE_SOURCE_OVER,
                    );
                    if !r.blend {
                        for layer in [r.luminosity, r.tint] {
                            if layer[3] > 0 {
                                fx.solid_brush.SetColor(&color(layer));
                                ctx.FillRectangle(&whole, &fx.solid_brush);
                            }
                        }
                    }
                }
                Ok(())
            };
            if let Some(i) = pool.iter().position(|t| t.size == size) {
                let target = pool.swap_remove(i);
                paint_into_existing(ctx, &target.bitmap, draw)?;
                Ok(target)
            } else {
                let bitmap = paint_into(ctx, size, draw)?;
                let brush = bitmap_brush(ctx, &bitmap, D2D1_EXTEND_MODE_CLAMP)?;
                Ok(CachedTarget {
                    size,
                    bitmap,
                    brush,
                })
            }
        };
        let plain = if build_plain { Some(paint(0.0)?) } else { None };
        let dimmed = if build_dimmed {
            Some(paint(dim)?)
        } else {
            None
        };
        Ok((plain, dimmed, brush_scale, brush_offset))
    })();
    // Detach the frozen source bitmap so `Backdrop::clear()` can free it immediately.
    // SAFETY: plain call on live effects.
    unsafe {
        fx.matrix.SetInput(0, None::<&ID2D1Image>, false);
        fx.scale_down.SetInput(0, None::<&ID2D1Image>, false);
    }
    res
}

/// Width of the uniform horizontal middle band in a 3-slice shadow template (px):
/// 1 px of subpixel snap slack on each side plus 2 identical interior columns for linear
/// sampling.
const SHADOW_MID_PX: u32 = 4;

/// Horizontal reach (px) from a panel's left or right edge past which every column of
/// its blurred rounded-rectangle shadow is identical.
fn shadow_cap(radius: f32, layers: &[ShadowLayer]) -> u32 {
    let max_sigma = layers.iter().map(|l| l.sigma).fold(0.0f32, f32::max);
    (radius + 3.5 * max_sigma).ceil() as u32 + 2
}

/// The shadow picture of `outline` (width, height, corner radius) made of `layers`, and its
/// margin around the shape, made when it is not kept yet. Finding a kept one allocates
/// nothing: every bar, menu, tooltip and lens asks for its shadow each frame it paints.
fn shadow(
    s: &mut State,
    outline: (u32, u32, f32),
    layers: &[ShadowLayer],
) -> Result<(ID2D1Bitmap1, f32), WinError> {
    // Zero-shift LRU via monotonic `tick`: tooltips of many widths share the list with the
    // bars' shadows, which a frame uses again and again, so the one dropped is the oldest used.
    s.tick = s.tick.wrapping_add(1);
    let now_tick = s.tick;
    let kept = |x: &Shadow| (x.key.0, x.key.1, x.key.2) == outline && x.key.3 == layers;
    if let Some(i) = s.shadows.iter().position(kept) {
        s.shadows[i].used = now_tick;
        return Ok((s.shadows[i].bitmap.clone(), s.shadows[i].margin));
    }
    let ctx = own_context(s)?;
    while s.shadow_effects.len() < layers.len() {
        let e = effect(&ctx, &CLSID_D2D1Shadow).map_err(win("render: soft shadow"))?;
        s.shadow_effects.push(e);
    }
    let white = if let Some(b) = &s.shadow_brush {
        b.clone()
    } else {
        // SAFETY: plain call on live context.
        let b = unsafe { ctx.CreateSolidColorBrush(&color([0xff; 4]), None) }
            .map_err(win("render: soft shadow"))?;
        s.shadow_brush = Some(b.clone());
        b
    };
    let (w, h, radius) = &outline;
    let margin = layers
        .iter()
        .map(|l| 3.0 * l.sigma + l.dy.abs())
        .fold(0.0, f32::max)
        .ceil()
        + 1.0;
    let shape = RectF {
        left: 0.0,
        top: 0.0,
        right: *w as f32,
        bottom: *h as f32,
    };
    let size = D2D_SIZE_U {
        width: w + 2 * margin as u32,
        height: h + 2 * margin as u32,
    };
    // SAFETY: the command list is drawn into and closed before it is used; plain calls on
    // live objects otherwise. Inputs are detached before returning so the command list frees.
    let made = unsafe {
        let res = (|| -> windows::core::Result<ID2D1Bitmap1> {
            let list = ctx.CreateCommandList()?;
            ctx.SetTarget(&list);
            ctx.BeginDraw();
            ctx.FillRoundedRectangle(&rounded(shape, *radius), &white);
            let ended = ctx.EndDraw(None, None);
            ctx.SetTarget(None::<&ID2D1Image>);
            ended?;
            list.Close()?;
            let mut outputs = Vec::with_capacity(layers.len());
            for (e, l) in s.shadow_effects.iter().zip(layers) {
                e.SetInput(0, &list, false);
                set_float(e, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0, l.sigma)?;
                set(
                    e,
                    D2D1_SHADOW_PROP_COLOR.0,
                    D2D1_PROPERTY_TYPE_VECTOR4,
                    &floats4(&rgba(l.color)),
                )?;
                outputs.push((e.GetOutput()?, l.dy));
            }
            paint_into(&ctx, size, |ctx| {
                for (image, dy) in &outputs {
                    let at = vec2!(margin, margin + dy);
                    ctx.DrawImage(
                        image,
                        Some(&at),
                        None,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        D2D1_COMPOSITE_MODE_SOURCE_OVER,
                    );
                }
                Ok(())
            })
        })();
        for e in s.shadow_effects.iter().take(layers.len()) {
            e.SetInput(0, None::<&ID2D1Image>, false);
        }
        res
    }
    .map_err(win("render: soft shadow"))?;
    s.shadows_made += 1;
    let entry = Shadow {
        key: (outline.0, outline.1, outline.2, layers.to_vec()),
        margin,
        bitmap: made.clone(),
        used: now_tick,
    };
    if s.shadows.len() >= KEEP_SHADOWS {
        let evict = s
            .shadows
            .iter()
            .enumerate()
            .min_by_key(|(_, x)| x.used)
            .map_or(0, |(i, _)| i);
        s.shadows[evict] = entry;
    } else {
        s.shadows.push(entry);
    }
    Ok((made, margin))
}

/// The brush repeating the noise tile: mid grey whose alpha varies from pixel to pixel
/// around one half, like fractal noise at its high frequency. The same tile
/// every time.
fn noise(s: &mut State) -> Result<ID2D1BitmapBrush1, WinError> {
    if let Some(n) = &s.noise {
        return Ok(n.clone());
    }
    let ctx = own_context(s)?;
    let mut seed: u32 = 0x9e37_79b9;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32
    };
    let mut data = Vec::with_capacity((NOISE_TILE * NOISE_TILE * 4) as usize);
    for _ in 0..NOISE_TILE * NOISE_TILE {
        let alpha = (next() + next()) / 2.0;
        let grey = (0.5 * alpha * 255.0).round() as u8;
        data.extend([grey, grey, grey, (alpha * 255.0).round() as u8]);
    }
    let size = D2D_SIZE_U {
        width: NOISE_TILE,
        height: NOISE_TILE,
    };
    let made = new_bitmap(&ctx, size, D2D1_BITMAP_OPTIONS_NONE, Some(&data))
        .and_then(|tile| bitmap_brush(&ctx, &tile, D2D1_EXTEND_MODE_WRAP))
        .map_err(win("render: noise tile"))?;
    s.noise = Some(made.clone());
    Ok(made)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use snip_geometry::Size;

    use super::*;
    use crate::renderer::{Backend, Renderer};

    #[test]
    fn a_kept_shadow_is_painted_without_allocating() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(Size { w: 64, h: 64 }).unwrap();
        let backdrop = Backdrop::new(0.0);
        let layers = [
            ShadowLayer {
                dy: 8.0,
                sigma: 8.0,
                color: [0, 0, 0, 0x3d],
            },
            ShadowLayer {
                dy: 0.0,
                sigma: 1.0,
                color: [0, 0, 0, 0x2e],
            },
        ];
        let shape = RectF {
            left: 8.0,
            top: 8.0,
            right: 40.0,
            bottom: 40.0,
        };
        let mut p = t.begin().unwrap();
        // The first one makes the picture; then each frame paints the one kept.
        p.soft_shadow(&backdrop, shape, 8.0, &layers, 1.0);
        let made = crate::allocations::during(|| {
            for _ in 0..10 {
                p.soft_shadow(&backdrop, shape, 8.0, &layers, 1.0);
            }
        });
        p.finish().unwrap();
        assert_eq!(made, 0);
        assert_eq!(backdrop.state.borrow().shadows_made, 1);
    }

    #[test]
    fn acrylic_builds_plain_and_dimmed_lazily_and_keeps_effects_across_clear() {
        use snip_geometry::Bitmap;

        let r = Renderer::new(Backend::Software).unwrap();
        let mut bmp = Bitmap::new(Size { w: 64, h: 64 });
        bmp.bgra.fill(0x80);
        let img = r.image(&bmp).unwrap();
        let mut t = r.offscreen(Size { w: 64, h: 64 }).unwrap();
        let backdrop = Backdrop::new(0.25);
        let area = Rect {
            left: 8,
            top: 8,
            right: 56,
            bottom: 40,
        };
        let shape = RectF::from(area);
        let recipe = Recipe {
            blur_dip: 8.0,
            saturation: 1.0,
            luminosity: [0x2c, 0x2c, 0x2c, 0xf5],
            tint: [0x2c, 0x2c, 0x2c, 0x26],
            noise: 0.02,
            blend: true,
        };
        // Full dim, no hole: only `dimmed` is built on frame 1; `plain` stays unbuilt.
        let mut p = t.begin().unwrap();
        let under_dimmed = Under {
            image: &img,
            origin: Point { x: 0, y: 0 },
            backdrop: &backdrop,
            dim: 0.25,
            hole: &[],
        };
        assert!(p.acrylic(&under_dimmed, shape, 8.0, area, &recipe, 8.0));
        {
            let s = backdrop.state.borrow();
            assert_eq!(s.made, 1);
            assert!(s.surfaces[0].dimmed.is_some());
            assert!(s.surfaces[0].plain.is_none());
            assert!(s.effects.is_some());
        }
        // Now paint with a hole overlapping the panel: `plain` builds lazily, `made` stays 1.
        let hole = [
            PointF { x: 12.0, y: 12.0 },
            PointF { x: 30.0, y: 12.0 },
            PointF { x: 30.0, y: 30.0 },
            PointF { x: 12.0, y: 30.0 },
        ];
        let under_hole = Under {
            hole: &hole,
            ..under_dimmed
        };
        assert!(p.acrylic(&under_hole, shape, 8.0, area, &recipe, 8.0));
        {
            let s = backdrop.state.borrow();
            assert_eq!(s.made, 1);
            assert!(s.surfaces[0].dimmed.is_some());
            assert!(s.surfaces[0].plain.is_some());
        }
        p.finish().unwrap();
        // Clearing for a new capture drops surfaces but retains the cached effect graph.
        backdrop.clear();
        let s = backdrop.state.borrow();
        assert!(s.surfaces.is_empty());
        assert!(s.effects.is_some());
    }

    #[test]
    fn a_panel_all_inside_the_hole_makes_no_dimmed_backdrop() {
        use snip_geometry::Bitmap;

        const SIDE: u32 = 96;
        let r = Renderer::new(Backend::Software).unwrap();
        let mut bmp = Bitmap::new(Size { w: SIDE, h: SIDE });
        for (i, px) in bmp.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % SIDE, i as u32 / SIDE);
            *px = [(x * 2) as u8, (y * 2) as u8, 0x40, 0xff];
        }
        let img = r.image(&bmp).unwrap();
        let area = Rect {
            left: 32,
            top: 32,
            right: 64,
            bottom: 56,
        };
        let shape = RectF::from(area);
        let recipe = Recipe {
            blur_dip: 8.0,
            saturation: 1.0,
            luminosity: [0x2c, 0x2c, 0x2c, 0xf5],
            tint: [0x2c, 0x2c, 0x2c, 0x26],
            noise: 0.02,
            blend: true,
        };
        // The panel over `hole` at full dim, on a new target with a new backdrop: its
        // pixels, and whether the plain and the dimmed backdrops were made.
        let paint = |hole: &[PointF]| {
            let backdrop = Backdrop::new(0.25);
            let mut t = r.offscreen(Size { w: SIDE, h: SIDE }).unwrap();
            let mut p = t.begin().unwrap();
            p.clear([0, 0, 0, 0]);
            let under = Under {
                image: &img,
                origin: Point { x: 0, y: 0 },
                backdrop: &backdrop,
                dim: 0.25,
                hole,
            };
            assert!(p.acrylic(&under, shape, 8.0, area, &recipe, 8.0));
            p.finish().unwrap();
            let s = backdrop.state.borrow();
            let made = (
                s.surfaces[0].plain.is_some(),
                s.surfaces[0].dimmed.is_some(),
            );
            (t.read_back().unwrap(), made)
        };
        let pt = |x: f32, y: f32| PointF { x, y };
        // A rectangle round the panel, and a freeform shape whose outline stays clear of it:
        // the panel is lit all over, the same pixels either way, with no dimmed backdrop.
        let rect = [pt(8.0, 8.0), pt(88.0, 8.0), pt(88.0, 88.0), pt(8.0, 88.0)];
        let round = [
            pt(8.5, 8.5),
            pt(48.5, 4.5),
            pt(88.5, 8.5),
            pt(92.5, 48.5),
            pt(88.5, 88.5),
            pt(8.5, 88.5),
        ];
        let (in_rect, rect_made) = paint(&rect);
        let (in_shape, shape_made) = paint(&round);
        assert!(
            in_shape == in_rect,
            "lit inside a shape as inside a rectangle"
        );
        assert_eq!(rect_made, (true, false));
        assert_eq!(shape_made, (true, false));
        // The outline through the panel: both backdrops, as ever.
        let across = [
            pt(8.5, 8.5),
            pt(88.5, 8.5),
            pt(48.5, 44.5),
            pt(88.5, 88.5),
            pt(8.5, 88.5),
        ];
        let notch = [
            pt(4.5, 4.5),
            pt(92.5, 4.5),
            pt(92.5, 20.5),
            pt(20.5, 20.5),
            pt(20.5, 92.5),
            pt(4.5, 92.5),
        ];
        assert_eq!(paint(&across).1, (true, true));
        // All outside the shape (in the notch), the panel is painted as outside its bounds:
        // the same pixels, corners too, and at full dim only the dimmed backdrop is made.
        let (in_notch, notch_made) = paint(&notch);
        let (unholed, unholed_made) = paint(&[]);
        assert_eq!(notch_made, (false, true));
        assert_eq!(notch_made, unholed_made);
        assert!(in_notch == unholed, "outside a shape as outside its bounds");
        // A rectangle the panel reaches out of: dimmed outside it.
        let part = [pt(8.0, 8.0), pt(48.0, 8.0), pt(48.0, 88.0), pt(8.0, 88.0)];
        assert_eq!(paint(&part).1, (true, true));
    }

    #[test]
    fn large_high_sigma_acrylic_downscales_and_keeps_clipped_parity() {
        use snip_geometry::Bitmap;

        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 540, h: 300 };
        let mut bmp = Bitmap::new(size);
        for y in 0..size.h {
            for x in 0..size.w {
                let i = ((y * size.w + x) * 4) as usize;
                let check = ((x / 20) + (y / 20)) % 2 == 0;
                bmp.bgra[i..i + 4].copy_from_slice(&[
                    if check { 0xd0 } else { 0x30 },
                    (y * 255 / size.h) as u8,
                    (x * 255 / size.w) as u8,
                    0xff,
                ]);
            }
        }
        let img = r.image(&bmp).unwrap();
        let backdrop = Backdrop::new(0.4);
        // 520 x 260 = 135_200 >= DOWNSCALE_MIN_PIXELS with sigma = 30.0 >= DOWNSCALE_MIN_SIGMA.
        let area = Rect {
            left: 10,
            top: 20,
            right: 530,
            bottom: 280,
        };
        let panel = RectF {
            left: 42.0,
            top: 52.0,
            right: 320.0,
            bottom: 112.0,
        };
        let recipe = Recipe {
            blur_dip: 30.0,
            saturation: 1.0,
            luminosity: [0x2c, 0x2c, 0x2c, 0xf5],
            tint: [0x2c, 0x2c, 0x2c, 0x26],
            noise: 0.02,
            blend: true,
        };
        let under = Under {
            image: &img,
            origin: Point { x: 0, y: 0 },
            backdrop: &backdrop,
            dim: 0.4,
            hole: &[],
        };

        let mut whole_t = r.offscreen(size).unwrap();
        let mut p = whole_t.begin().unwrap();
        assert!(p.acrylic(&under, panel, 8.0, area, &recipe, 30.0));
        p.finish().unwrap();
        let whole = whole_t.read_back().unwrap();

        {
            let s = backdrop.state.borrow();
            assert_eq!(s.surfaces.len(), 1);
            assert_eq!(s.surfaces[0].scale, DOWNSCALE_STEP as f32);
        }

        // Clipped partial repaint over the same cached downscaled backdrop must match whole.
        let mut parts_t = r.offscreen(size).unwrap();
        let mut p = parts_t.begin().unwrap();
        for band in [
            RectF {
                left: 0.0,
                top: 0.0,
                right: 180.0,
                bottom: size.h as f32,
            },
            RectF {
                left: 180.0,
                top: 0.0,
                right: size.w as f32,
                bottom: size.h as f32,
            },
        ] {
            p.clip(band, |p| {
                assert!(p.acrylic(&under, panel, 8.0, area, &recipe, 30.0));
            });
        }
        p.finish().unwrap();
        let parts = parts_t.read_back().unwrap();
        assert_eq!(whole.bgra, parts.bgra);
    }

    #[test]
    fn set_dim_clears_only_dimmed_brushes_and_dim_matrix_tints_cool_slate() {
        use snip_geometry::Bitmap;

        let plain_m = dim_matrix(1.5, 0.0);
        assert_eq!(&plain_m[16..20], &[0.0, 0.0, 0.0, 1.0]);
        let dim = 0.54;
        let dimmed_m = dim_matrix(1.5, dim);
        assert!((dimmed_m[16] - f32::from(DIM_RGB[0]) / 255.0 * dim).abs() < 1e-6);
        assert!((dimmed_m[17] - f32::from(DIM_RGB[1]) / 255.0 * dim).abs() < 1e-6);
        assert!((dimmed_m[18] - f32::from(DIM_RGB[2]) / 255.0 * dim).abs() < 1e-6);
        assert_eq!(dimmed_m[19], 1.0);

        let r = Renderer::new(Backend::Software).unwrap();
        let mut bmp = Bitmap::new(Size { w: 64, h: 64 });
        bmp.bgra.fill(0x80);
        let img = r.image(&bmp).unwrap();
        let mut t = r.offscreen(Size { w: 64, h: 64 }).unwrap();
        let backdrop = Backdrop::new(0.48);
        let area = Rect {
            left: 8,
            top: 8,
            right: 56,
            bottom: 40,
        };
        let shape = RectF::from(area);
        let recipe = Recipe {
            blur_dip: 8.0,
            saturation: 1.0,
            luminosity: [0x2c, 0x2c, 0x2c, 0xf5],
            tint: [0x2c, 0x2c, 0x2c, 0x26],
            noise: 0.02,
            blend: true,
        };
        let hole = [
            PointF { x: 12.0, y: 12.0 },
            PointF { x: 30.0, y: 12.0 },
            PointF { x: 30.0, y: 30.0 },
            PointF { x: 12.0, y: 30.0 },
        ];
        let mut p = t.begin().unwrap();
        let under = Under {
            image: &img,
            origin: Point { x: 0, y: 0 },
            backdrop: &backdrop,
            dim: 0.48,
            hole: &hole,
        };
        assert!(p.acrylic(&under, shape, 8.0, area, &recipe, 8.0));
        let layers = [ShadowLayer {
            dy: 4.0,
            sigma: 4.0,
            color: [0, 0, 0, 0x3d],
        }];
        p.soft_shadow(&backdrop, shape, 8.0, &layers, 1.0);
        p.finish().unwrap();

        // No-op when unchanged.
        backdrop.set_dim(0.48);
        assert!(backdrop.state.borrow().surfaces[0].dimmed.is_some());

        // Changing dim drops only `dimmed`; `plain`, `shadows`, and `noise` stay cached.
        backdrop.set_dim(0.54);
        let s = backdrop.state.borrow();
        assert!(s.surfaces[0].plain.is_some());
        assert!(s.surfaces[0].dimmed.is_none());
        assert_eq!(s.shadows.len(), 1);
        assert!(s.noise.is_some());
    }

    #[test]
    fn three_slice_shadow_matches_full_shadow_and_reuses_across_widths() {
        let r = Renderer::new(Backend::Software).unwrap();
        let canvas = Size { w: 720, h: 200 };
        let mut t_sliced = r.offscreen(canvas).unwrap();
        let mut t_full = r.offscreen(canvas).unwrap();
        let mut t_clipped = r.offscreen(canvas).unwrap();

        for (scale, h, widths, max_allowed_diff) in [
            (100u32, 30u32, &[96u32, 180, 320, 520][..], 1u8),
            (125, 38, &[120, 240, 420], 1),
            (150, 45, &[140, 260, 480], 1),
            (200, 60, &[190, 360], 2),
        ] {
            let s = scale as f32 / 100.0;
            let radius = 8.0 * s;
            let layers = [
                ShadowLayer {
                    dy: 8.0 * s,
                    sigma: 8.0 * s,
                    color: [0, 0, 0, 0x3d],
                },
                ShadowLayer {
                    dy: 0.0,
                    sigma: 1.0 * s,
                    color: [0, 0, 0, 0x2e],
                },
            ];
            let sliced_backdrop = Backdrop::new(0.0);
            for &w in widths {
                for &(x, y, opacity) in &[(70.0f32, 70.0f32, 1.0f32), (70.3, 70.7, 0.5)] {
                    let shape = RectF {
                        left: x,
                        top: y,
                        right: x + w as f32,
                        bottom: y + h as f32,
                    };
                    // Sliced path (normal `soft_shadow`).
                    let mut p = t_sliced.begin().unwrap();
                    p.clear([0, 0, 0, 0]);
                    p.soft_shadow(&sliced_backdrop, shape, radius, &layers, opacity);
                    p.finish().unwrap();
                    let actual = t_sliced.read_back().unwrap();

                    // Clipped partial repaint over the same 3-slice shadow must be bit-identical.
                    let mid_x = (x + w as f32 / 2.0).round();
                    let mut p = t_clipped.begin().unwrap();
                    p.clear([0, 0, 0, 0]);
                    for band in [
                        RectF {
                            left: 0.0,
                            top: 0.0,
                            right: mid_x,
                            bottom: canvas.h as f32,
                        },
                        RectF {
                            left: mid_x,
                            top: 0.0,
                            right: canvas.w as f32,
                            bottom: canvas.h as f32,
                        },
                    ] {
                        p.clip(band, |p| {
                            p.soft_shadow(&sliced_backdrop, shape, radius, &layers, opacity);
                        });
                    }
                    p.finish().unwrap();
                    let clipped = t_clipped.read_back().unwrap();
                    assert_eq!(
                        actual.bgra, clipped.bgra,
                        "clipped 3-slice shadow must be bit-identical at scale={scale}% w={w} pos=({x},{y})"
                    );

                    // Un-sliced reference: build exact full-width `(w, h)` shadow directly.
                    // Direct2D's `CLSID_D2D1Shadow` (`OPTIMIZATION_BALANCED`) downscales into a
                    // width-dependent grid, so full-width renders vary by <= 1 LSB (<= 2 at 200%)
                    // in the outer alpha tail.
                    let full_backdrop = Backdrop::new(0.0);
                    let mut p = t_full.begin().unwrap();
                    p.clear([0, 0, 0, 0]);
                    let (bitmap, margin) = full_backdrop
                        .ready(&p.target.res.ctx, &p.target.dev)
                        .and_then(|mut st| shadow(&mut st, (w, h, radius), &layers))
                        .unwrap();
                    let dest = RectF {
                        left: shape.left - margin,
                        top: shape.top - margin,
                        right: shape.right + margin,
                        bottom: shape.bottom + margin,
                    };
                    // SAFETY: live bitmap on this device between BeginDraw and EndDraw.
                    unsafe {
                        p.target.res.ctx.DrawBitmap(
                            &bitmap,
                            Some(&rect(dest)),
                            opacity,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            None,
                            None,
                        );
                    }
                    p.finish().unwrap();
                    let expected = t_full.read_back().unwrap();

                    let max_diff = actual
                        .bgra
                        .iter()
                        .zip(&expected.bgra)
                        .map(|(&a, &e)| a.abs_diff(e))
                        .max()
                        .unwrap_or(0);
                    assert!(
                        max_diff <= max_allowed_diff,
                        "3-slice shadow max_diff={max_diff} > {max_allowed_diff} at scale={scale}% w={w} h={h} pos=({x},{y}) opacity={opacity}"
                    );
                }
            }
            // All widths of the same `(h, radius, layers)` share 1 cached template.
            assert_eq!(
                sliced_backdrop.state.borrow().shadows_made,
                1,
                "expected 1 cached shadow template at scale={scale}%"
            );
            // Painting another width with the cached template allocates nothing.
            let extra = RectF {
                left: 70.0,
                top: 70.0,
                right: 70.0 + (widths[0] + 47) as f32,
                bottom: 70.0 + h as f32,
            };
            let mut p = t_sliced.begin().unwrap();
            let allocs = crate::allocations::during(|| {
                p.soft_shadow(&sliced_backdrop, extra, radius, &layers, 1.0);
            });
            p.finish().unwrap();
            assert_eq!(allocs, 0);
            assert_eq!(sliced_backdrop.state.borrow().shadows_made, 1);
        }
    }
}
