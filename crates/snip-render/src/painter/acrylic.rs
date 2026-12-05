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

use std::cell::{RefCell, RefMut};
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
    CLSID_D2D1GaussianBlur, CLSID_D2D1Shadow, D2D1_ANTIALIAS_MODE_ALIASED,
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
    D2D1_PROPERTY_TYPE_MATRIX_5X4, D2D1_PROPERTY_TYPE_VECTOR4,
    D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION, D2D1_SHADOW_PROP_COLOR, ID2D1Bitmap1,
    ID2D1BitmapBrush1, ID2D1Brush, ID2D1DeviceContext, ID2D1Effect, ID2D1Geometry, ID2D1Image,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{GUID, Interface};

use super::{Painter, color, rect, rounded};
use crate::renderer::{DeviceState, Image, win};

/// Flattening tolerance of combined geometries (D2D1_DEFAULT_FLATTENING_TOLERANCE).
const FLATTENING: f32 = 0.25;
/// Side of the square noise tile, in pixels.
const NOISE_TILE: u32 = 128;
/// How many panel backdrops a [`Backdrop`] keeps: the capture bar, its two menus, the
/// toolbar, a flyout, and room for where the toolbar was.
const KEEP: usize = 8;
/// How many shadows a [`Backdrop`] keeps: the bars, menus and toolbars made ahead
/// ([`crate::prepare_overlay`], about ten), and room for the tooltips and flyouts used
/// lately. At 4K, 150 %, the largest is about 0.5 MB.
const KEEP_SHADOWS: usize = 16;
/// Marks the geometries of [`Painter::fill_round_band`] among those a target keeps.
const BAND_GEOMETRY: u32 = 0x6261_6e64;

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
    dim: f32,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    dev: Option<Rc<DeviceState>>,
    /// A device context of its own, to make pictures while a painter draws.
    ctx: Option<ID2D1DeviceContext>,
    /// The frozen picture the backdrops were made from.
    source: Option<ID2D1Bitmap1>,
    surfaces: Vec<Surface>,
    shadows: Vec<Shadow>,
    /// The brush repeating the noise tile.
    noise: Option<ID2D1BitmapBrush1>,
    /// How many blurred backdrops were made since the last [`Backdrop::clear`].
    made: usize,
    /// How many shadow pictures were made.
    shadows_made: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SurfaceKey {
    /// The area, in the frozen picture's pixels.
    area: Rect,
    recipe: Recipe,
    sigma: f32,
}

/// One panel area's backdrops, with the brushes that paint them, made once: each pass
/// only moves them and sets their opacity.
#[derive(Clone)]
struct Surface {
    key: SurfaceKey,
    plain: ID2D1BitmapBrush1,
    dimmed: ID2D1BitmapBrush1,
}

struct Shadow {
    key: (u32, u32, f32, Vec<ShadowLayer>),
    margin: f32,
    bitmap: ID2D1Bitmap1,
}

impl Backdrop {
    /// An empty one. `dim` is how dark the overlay's dim is once it has risen (0.0 to 1.0):
    /// the dimmed backdrops are made with it.
    pub fn new(dim: f32) -> Backdrop {
        Backdrop {
            dim: dim.clamp(0.0, 1.0),
            state: RefCell::new(State::default()),
        }
    }

    /// Forgets the backdrops made from the frozen picture, for a new one. The shadows and
    /// the noise tile stay: the overlay's first frame, as its fade-in starts, would make
    /// them again (2026-11-29: the capture bar's shadow, ~4 ms of that frame's work).
    pub fn clear(&self) {
        let mut s = self.state.borrow_mut();
        s.source = None;
        s.surfaces.clear();
        s.made = 0;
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
        let backdrop = under.backdrop;
        let surface = backdrop
            .ready(&self.target.res.ctx, &self.target.dev)
            .and_then(|mut s| {
                let noise = noise(&mut s)?;
                let surface = surface(&mut s, &under.image.bitmap, key, backdrop.dim)?;
                Ok((surface, noise))
            });
        let (surface, noise) = match surface {
            Ok(s) => s,
            Err(e) => {
                self.fail(e);
                return true;
            }
        };

        let at = (area.left as f32, area.top as f32);
        let k = if backdrop.dim > 0.0 {
            (under.dim / backdrop.dim).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let hole = under.hole;
        let hole_inside = hole.len() >= 3 && overlaps(hole, shape);
        let res = &self.target.res;
        let place = |brush: &ID2D1BitmapBrush1, at: (f32, f32), opacity: f32| {
            let props = brush_properties(opacity, at);
            // SAFETY: plain values into a live brush.
            unsafe {
                brush.SetTransform(&props.transform);
                brush.SetOpacity(props.opacity);
            }
        };
        // SAFETY: drawing between BeginDraw and EndDraw with resources of this device; the
        // layer's parameters are released after the layer is popped.
        let drawn = unsafe {
            (|| -> windows::core::Result<()> {
                let shape_rr = rounded(shape, radius);
                if k < 1.0 || hole_inside {
                    place(&surface.plain, at, 1.0);
                    res.ctx.FillRoundedRectangle(&shape_rr, &surface.plain);
                }
                if k > 0.0 {
                    if let Some(hole) = hole_inside.then(|| axis_aligned(hole)).flatten() {
                        // A rectangular hole: the dimmed backdrop over the plain one in the
                        // bands around it, each clipped on whole pixels (the hole's edges
                        // are), as the mask below paints it, without geometries.
                        place(&surface.dimmed, at, k);
                        for band in around(shape, hole) {
                            res.ctx
                                .PushAxisAlignedClip(&rect(band), D2D1_ANTIALIAS_MODE_ALIASED);
                            res.ctx.FillRoundedRectangle(&shape_rr, &surface.dimmed);
                            res.ctx.PopAxisAlignedClip();
                        }
                    } else if hole_inside {
                        place(&surface.dimmed, at, 1.0);
                        let dimmed = &surface.dimmed;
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
                        let points: Vec<_> = hole.iter().map(|p| vec2!(p.x, p.y)).collect();
                        if let [first, rest @ ..] = points.as_slice() {
                            sink.BeginFigure(*first, D2D1_FIGURE_BEGIN_FILLED);
                            sink.AddLines(rest);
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
                        place(&surface.dimmed, at, k);
                        res.ctx.FillRoundedRectangle(&shape_rr, &surface.dimmed);
                    }
                }
                if recipe.noise > 0.0 {
                    place(&noise, (shape.left, shape.top), recipe.noise);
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
        let shadow = backdrop
            .ready(&self.target.res.ctx, &self.target.dev)
            .and_then(|mut s| shadow(&mut s, (w as u32, h as u32, radius), layers));
        let (bitmap, margin) = match shadow {
            Ok(s) => s,
            Err(e) => return self.fail(e),
        };
        let dest = RectF {
            left: r.left - margin,
            top: r.top - margin,
            right: r.left + w + margin,
            bottom: r.top + h + margin,
        };
        // SAFETY: drawing a bitmap of this device between BeginDraw and EndDraw.
        unsafe {
            self.target.res.ctx.DrawBitmap(
                &bitmap,
                Some(&rect(dest)),
                opacity.min(1.0),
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
        let moved = RectF {
            top: r.top + shift,
            bottom: r.bottom + shift,
            ..r
        };
        // Kept by the target: the same button's band every frame.
        let key = [
            BAND_GEOMETRY,
            r.left.to_bits(),
            r.top.to_bits(),
            r.right.to_bits(),
            r.bottom.to_bits(),
            radius.to_bits(),
            shift.to_bits(),
            0,
        ];
        let band = self.geometry(key, |factory| {
            // SAFETY: geometries are made, combined and closed before they are used.
            unsafe {
                let whole = factory.CreateRoundedRectangleGeometry(&rounded(r, radius))?;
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
            self.fill_geometry(&band, bgra);
        }
    }
}

/// Brush properties: `opacity`, the brush's top-left moved to `at`.
fn brush_properties(opacity: f32, at: (f32, f32)) -> D2D1_BRUSH_PROPERTIES {
    let mut p = D2D1_BRUSH_PROPERTIES {
        opacity,
        ..Default::default()
    };
    p.transform.M11 = 1.0;
    p.transform.M22 = 1.0;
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

/// The device context of `s`, which [`Backdrop::ready`] made.
fn own_context(s: &State) -> Result<ID2D1DeviceContext, WinError> {
    s.ctx.clone().ok_or(WinError::new(
        "render: acrylic without a device context",
        E_UNEXPECTED.0,
    ))
}

/// The backdrop of `key`, made from `source` when it is not kept yet.
fn surface(
    s: &mut State,
    source: &ID2D1Bitmap1,
    key: SurfaceKey,
    dim: f32,
) -> Result<Surface, WinError> {
    if s.source.as_ref() != Some(source) {
        s.surfaces.clear();
        s.source = Some(source.clone());
    }
    // The most recently used last, so a panel that moves (the strip following its
    // selection) pushes out its own old places, not the backdrop of one that stays.
    if let Some(i) = s.surfaces.iter().position(|x| x.key == key) {
        let found = s.surfaces.remove(i);
        s.surfaces.push(found.clone());
        return Ok(found);
    }
    let ctx = own_context(s)?;
    let made = build_surface(&ctx, source, key, dim).map_err(win("render: acrylic backdrop"))?;
    s.made += 1;
    if s.surfaces.len() >= KEEP {
        s.surfaces.remove(0);
    }
    s.surfaces.push(made.clone());
    Ok(made)
}

/// The colour matrix of CSS `saturate(s)` with every colour multiplied by `k` (a dim) and
/// alpha made 1, as Direct2D's 5x4 matrix: one row per input (R, G, B, A, 1), one column per
/// output (R, G, B, A).
#[rustfmt::skip]
fn saturate(s: f32, k: f32) -> [f32; 20] {
    let (r, g, b) = (0.213, 0.715, 0.072);
    [
        (r + (1.0 - r) * s) * k, (r - r * s) * k,         (r - r * s) * k,         0.0,
        (g - g * s) * k,         (g + (1.0 - g) * s) * k, (g - g * s) * k,         0.0,
        (b - b * s) * k,         (b - b * s) * k,         (b + (1.0 - b) * s) * k, 0.0,
        0.0,                     0.0,                     0.0,                     0.0,
        0.0,                     0.0,                     0.0,                     1.0,
    ]
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_ne_bytes()).collect()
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

/// Paints with `draw` into a new target bitmap of `size`, cleared to transparent, on the
/// backdrop's own context.
fn paint_into(
    ctx: &ID2D1DeviceContext,
    size: D2D_SIZE_U,
    draw: impl FnOnce(&ID2D1DeviceContext) -> windows::core::Result<()>,
) -> windows::core::Result<ID2D1Bitmap1> {
    let target = new_bitmap(ctx, size, D2D1_BITMAP_OPTIONS_TARGET, None)?;
    // SAFETY: the context is ours and draws nothing else meanwhile; its target is
    // released after.
    unsafe {
        ctx.SetTarget(&target);
        ctx.BeginDraw();
        ctx.Clear(None);
        let drawn = draw(ctx);
        let ended = ctx.EndDraw(None, None);
        ctx.SetTarget(None::<&ID2D1Image>);
        drawn?;
        ended?;
    }
    Ok(target)
}

/// Makes the plain and dimmed backdrops of `key` from `source`: saturated, blurred
/// (mirrored at the picture's edges, as nothing is beyond them), then the luminosity layer
/// and the tint over it.
fn build_surface(
    ctx: &ID2D1DeviceContext,
    source: &ID2D1Bitmap1,
    key: SurfaceKey,
    dim: f32,
) -> windows::core::Result<Surface> {
    let a = key.area;
    let size = D2D_SIZE_U {
        width: a.width(),
        height: a.height(),
    };
    let from = D2D_RECT_F {
        left: a.left as f32,
        top: a.top as f32,
        right: a.right as f32,
        bottom: a.bottom as f32,
    };
    let r = key.recipe;

    let matrix = effect(ctx, &CLSID_D2D1ColorMatrix)?;
    let border = effect(ctx, &CLSID_D2D1Border)?;
    let blur = effect(ctx, &CLSID_D2D1GaussianBlur)?;
    // SAFETY: plain calls on live effects of this device.
    let blurred = unsafe {
        matrix.SetInput(0, source, false);
        border.SetInput(0, &matrix.GetOutput()?, false);
        blur.SetInput(0, &border.GetOutput()?, false);
        blur.GetOutput()?
    };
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
    set_float(
        &blur,
        D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0,
        key.sigma,
    )?;
    set_enum(
        &blur,
        D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0,
        D2D1_BORDER_MODE_HARD.0,
    )?;

    let whole = D2D_RECT_F {
        left: 0.0,
        top: 0.0,
        right: size.width as f32,
        bottom: size.height as f32,
    };
    // WinUI's recipe: the luminosity colour's lightness under the backdrop's hue and
    // saturation, then the tint's hue and saturation over that lightness. Input 0 of
    // Direct2D's blend effect is the backdrop (destination), input 1 the colour (source).
    let finished: ID2D1Image = if r.blend {
        let mut image = blurred.clone();
        for (layer, mode) in [
            (r.luminosity, D2D1_BLEND_MODE_LUMINOSITY),
            (r.tint, D2D1_BLEND_MODE_COLOR),
        ] {
            if layer[3] == 0 {
                continue;
            }
            let flood = effect(ctx, &CLSID_D2D1Flood)?;
            set(
                &flood,
                D2D1_FLOOD_PROP_COLOR.0,
                D2D1_PROPERTY_TYPE_VECTOR4,
                &floats(&premultiplied(layer)),
            )?;
            let blend = effect(ctx, &CLSID_D2D1Blend)?;
            set_enum(&blend, D2D1_BLEND_PROP_MODE.0, mode.0)?;
            // SAFETY: plain calls on live effects of this device.
            image = unsafe {
                blend.SetInput(0, &image, false);
                blend.SetInput(1, &flood.GetOutput()?, false);
                blend.GetOutput()?
            };
        }
        image
    } else {
        blurred.clone()
    };
    let paint = |k: f32| -> windows::core::Result<ID2D1Bitmap1> {
        set(
            &matrix,
            D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0,
            D2D1_PROPERTY_TYPE_MATRIX_5X4,
            &floats(&saturate(r.saturation, k)),
        )?;
        paint_into(ctx, size, |ctx| {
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
                            let brush = ctx.CreateSolidColorBrush(&color(layer), None)?;
                            ctx.FillRectangle(&whole, &brush);
                        }
                    }
                }
            }
            Ok(())
        })
    };
    Ok(Surface {
        key,
        plain: bitmap_brush(ctx, &paint(1.0)?, D2D1_EXTEND_MODE_CLAMP)?,
        dimmed: bitmap_brush(ctx, &paint(1.0 - dim)?, D2D1_EXTEND_MODE_CLAMP)?,
    })
}

/// The shadow picture of `outline` (width, height, corner radius) made of `layers`, and its
/// margin around the shape, made when it is not kept yet. Finding a kept one allocates
/// nothing: every bar, menu, tooltip and lens asks for its shadow each frame it paints.
fn shadow(
    s: &mut State,
    outline: (u32, u32, f32),
    layers: &[ShadowLayer],
) -> Result<(ID2D1Bitmap1, f32), WinError> {
    // Kept most recently used last: tooltips of many widths share the list with the bars'
    // shadows, which a frame uses again and again, so the one dropped is the oldest used.
    let kept = |x: &Shadow| (x.key.0, x.key.1, x.key.2) == outline && x.key.3 == layers;
    if let Some(i) = s.shadows.iter().position(kept) {
        let found = s.shadows.remove(i);
        let made = (found.bitmap.clone(), found.margin);
        s.shadows.push(found);
        return Ok(made);
    }
    let ctx = own_context(s)?;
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
    // live objects otherwise.
    let made = unsafe {
        (|| -> windows::core::Result<ID2D1Bitmap1> {
            let list = ctx.CreateCommandList()?;
            let white = ctx.CreateSolidColorBrush(&color([0xff; 4]), None)?;
            ctx.SetTarget(&list);
            ctx.BeginDraw();
            ctx.FillRoundedRectangle(&rounded(shape, *radius), &white);
            let ended = ctx.EndDraw(None, None);
            ctx.SetTarget(None::<&ID2D1Image>);
            ended?;
            list.Close()?;
            let mut effects = Vec::new();
            for l in layers {
                let e = effect(&ctx, &CLSID_D2D1Shadow)?;
                e.SetInput(0, &list, false);
                set_float(&e, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0, l.sigma)?;
                set(
                    &e,
                    D2D1_SHADOW_PROP_COLOR.0,
                    D2D1_PROPERTY_TYPE_VECTOR4,
                    &floats(&rgba(l.color)),
                )?;
                effects.push((e.GetOutput()?, l.dy));
            }
            paint_into(&ctx, size, |ctx| {
                for (image, dy) in &effects {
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
        })()
    }
    .map_err(win("render: soft shadow"))?;
    s.shadows_made += 1;
    if s.shadows.len() >= KEEP_SHADOWS {
        s.shadows.remove(0);
    }
    s.shadows.push(Shadow {
        key: (outline.0, outline.1, outline.2, layers.to_vec()),
        margin,
        bitmap: made.clone(),
    });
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
}
