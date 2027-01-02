//! Holes, dim bands, cutout shadow, glow and the highlight.

use super::*;

/// What the selection looks like now.
pub(super) enum Shape<'a> {
    None,
    /// A rectangle being dragged, or selected (`true`: with handles).
    Rect(Rect, bool),
    /// A selected freeform shape, and its bounds.
    Path(&'a [Point], Rect),
    /// A freeform shape being drawn, and its bounds.
    Drawing(&'a [Point], Rect),
    /// The window under the pointer in Window mode, or the zone lit in Rectangle mode.
    Window(Rect),
}

impl<'a> Shape<'a> {
    pub(super) fn of(s: &'a Selection) -> Shape<'a> {
        if let Some(region) = s.region() {
            return match region {
                Region::Rect(r) => Shape::Rect(*r, true),
                Region::Path(path) => match s.freeform_bounds() {
                    Some(b) => Shape::Path(path.points(), b),
                    None => Shape::None,
                },
            };
        }
        if let Some(r) = s.dragging_rect() {
            return Shape::Rect(r, false);
        }
        if let Some(points) = s.drawing_points() {
            return match s.freeform_bounds() {
                Some(b) => Shape::Drawing(points, b),
                None => Shape::None,
            };
        }
        match s.hover_rect() {
            Some(r) => Shape::Window(r),
            None => Shape::None,
        }
    }

    /// As it shows with the marks `moving`: over a window, the light where it flies
    /// ([`SelectionMotion::light`]). Hit-testing and the capture keep the window's bounds.
    pub(super) fn lit(self, moving: &SelectionMotion) -> Shape<'a> {
        match (self, moving.light) {
            (Shape::Window(_), Some(light)) => Shape::Window(light),
            (shape, _) => shape,
        }
    }

    /// The shape as the marks layer paints it with the marks `moving`: as [`Shape::lit`],
    /// but while the light flies from one window to another the bars' acrylic (the only
    /// thing of the marks layer the light changes) shows it where it was until it lands
    /// ([`SelectionMotion::bars_light`]); the compositor's dim follows the flight.
    pub(super) fn lit_marks(self, moving: &SelectionMotion) -> Shape<'a> {
        match (self, moving.bars_light) {
            (Shape::Window(_), Some(held)) => Shape::Window(held),
            (shape, _) => shape.lit(moving),
        }
    }

    /// The dim's rectangular hole with the marks `moving`: the shape's rectangle, or with
    /// nothing to show a light that goes, open under its cover until its fade ends
    /// ([`SelectionMotion::light_fade`]); the marks draw nothing there.
    pub(super) fn dim_hole(&self, moving: &SelectionMotion) -> Option<Rect> {
        match self {
            Shape::Rect(r, _) | Shape::Window(r) => Some(*r),
            Shape::None => moving.light_fade.filter(LightFade::goes).map(|f| f.rect),
            Shape::Path(..) | Shape::Drawing(..) => None,
        }
    }

    /// The undimmed area, as a polygon on pixel edges.
    pub(super) fn hole(&self) -> Hole {
        match self {
            Shape::Rect(r, _) | Shape::Window(r) => Hole::Corners(corners(*r)),
            Shape::Path(points, _) => Hole::Points(points.iter().map(|p| centre(*p)).collect()),
            Shape::None | Shape::Drawing(..) => Hole::Points(Vec::new()),
        }
    }

    /// The rectangle the size label belongs to.
    pub(super) fn bounds(&self) -> Option<Rect> {
        match self {
            Shape::Rect(r, _) | Shape::Window(r) => Some(*r),
            Shape::Path(_, b) | Shape::Drawing(_, b) => Some(*b),
            Shape::None => None,
        }
    }
}

/// The selection shape as the marks layer sees it: in `selection_on_marks` fallback, the
/// marks layer paints the dim itself so hover lights follow the live spring ([`Shape::lit`]);
/// on the normal compositor path, `bars_light` holds bar acrylic steady until landing
/// ([`Shape::lit_marks`]).
pub(super) fn marks_shape<'a>(view: &OverlayView<'a>, moving: &SelectionMotion) -> Shape<'a> {
    let shape = Shape::of(view.selection);
    if view.markup.selection_on_marks {
        shape.lit(moving)
    } else {
        shape.lit_marks(moving)
    }
}

/// Everything the `selection_on_marks` fallback paints on the marks layer for the dim hole,
/// fading light cover, and rectangle frame. Shared by the painter (`paint_overlay_in`) and
/// [`Footprint`] so any change on screen also changes the footprint and dirties its full area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FallbackPaint {
    /// Rectangular undimmed hole painted in the dim (the live light / selection rectangle, or
    /// an outgoing `light_fade` hole while it fades).
    pub(super) dim_hole: Option<Rect>,
    /// Fading dim cover painted over `dim_hole`: `(rect, opacity.min(1.0).to_bits())` while
    /// `dim_hole.is_some()` and `opacity > 0.0`.
    pub(super) light_cover: Option<(Rect, u32)>,
    /// Rectangle selection frame painted on marks: `Some((rect, handles))` for
    /// `Shape::Rect(rect, handles)` when marks are not hidden by the extractor.
    pub(super) frame: Option<(Rect, bool)>,
}

impl FallbackPaint {
    pub(super) fn of(
        view: &OverlayView<'_>,
        shape: &Shape<'_>,
        moving: &SelectionMotion,
    ) -> FallbackPaint {
        let dim_hole = shape.dim_hole(moving);
        let light_cover = dim_hole.and_then(|_| {
            moving
                .light_fade
                .filter(|f| f.opacity > 0.0)
                .map(|f| (f.rect, f.opacity.min(1.0).to_bits()))
        });
        let frame = match *shape {
            Shape::Rect(r, handles) if !view.markup.extractor.is_some_and(|e| !e.marks) => {
                Some((r, handles))
            }
            _ => None,
        };
        FallbackPaint {
            dim_hole,
            light_cover,
            frame,
        }
    }
}

/// The undimmed area's polygon: a rectangle's corners without a copy on the heap, or a
/// shape's points.
pub(crate) enum Hole {
    Corners([PointF; 4]),
    Points(Vec<PointF>),
}

impl Hole {
    pub(crate) fn rect(r: Rect) -> Hole {
        Hole::Corners(corners(r))
    }

    pub(crate) fn points(&self) -> &[PointF] {
        match self {
            Hole::Corners(c) => c,
            Hole::Points(p) => p,
        }
    }
}

pub(super) fn marks_motion(moving: SelectionMotion, extractor: bool) -> SelectionMotion {
    if extractor {
        SelectionMotion::SETTLED
    } else {
        moving
    }
}

/// The undimmed hole that marks-layer acrylic sees for `selection` with `moving`
/// (`SelectionMotion::SETTLED` for the Text extractor), plus the rectangle itself when
/// rectangular (for fast hint-overlap checks).
pub(crate) fn marks_hole(
    selection: &Selection,
    moving: &SelectionMotion,
    extractor: bool,
) -> (Hole, Option<Rect>) {
    let m = marks_motion(*moving, extractor);
    let shape = Shape::of(selection).lit_marks(&m);
    let rect = match &shape {
        Shape::Rect(r, _) | Shape::Window(r) => Some(*r),
        Shape::None | Shape::Path(..) | Shape::Drawing(..) => None,
    };
    (shape.hole(), rect)
}

fn corners(r: Rect) -> [PointF; 4] {
    let f = RectF::from(r);
    [
        PointF {
            x: f.left,
            y: f.top,
        },
        PointF {
            x: f.right,
            y: f.top,
        },
        PointF {
            x: f.right,
            y: f.bottom,
        },
        PointF {
            x: f.left,
            y: f.bottom,
        },
    ]
}

/// The centre of pixel `p`.
pub(super) fn centre(p: Point) -> PointF {
    PointF {
        x: p.x as f32 + 0.5,
        y: p.y as f32 + 0.5,
    }
}

pub(super) fn bounds(points: &[Point]) -> Option<Rect> {
    let first = points.first()?;
    let start = Rect::pixel(*first);
    Some(points.iter().fold(start, |r, p| Rect {
        left: r.left.min(p.x),
        top: r.top.min(p.y),
        right: r.right.max(p.x + 1),
        bottom: r.bottom.max(p.y + 1),
    }))
}

/// The bottom layer of one monitor's overlay window: its frozen picture, undimmed, pixel
/// for pixel over `monitor` (virtual-desktop coordinates, as in [`paint_overlay`]).
pub fn paint_picture(p: &mut Painter<'_>, frozen_part: &Image, monitor: Rect) {
    let size = frozen_part.size();
    let whole = Rect {
        left: 0,
        top: 0,
        right: i32::try_from(size.w).unwrap_or(i32::MAX),
        bottom: i32::try_from(size.h).unwrap_or(i32::MAX),
    };
    p.bitmap(
        frozen_part,
        whole,
        RectF::from(whole.translate(monitor.left, monitor.top)),
    );
}

/// Where the desktop compositor dims one monitor (`monitor`, virtual-desktop pixels) around
/// the selection of `selection`: the bands above, below, left and right of its rectangular
/// hole, which together cover every pixel outside it that [`paint_overlay`] dims, and
/// nothing else. Empty bands show nothing. With no hole on this monitor (nothing selected,
/// a freeform shape being drawn, a selection on another monitor), the first band is the
/// whole monitor.
///
/// Over a window, the hole is the light where it flies with the marks `moving`
/// ([`SelectionMotion::light`]), on whole pixels: the bands move with the line, with no
/// pixel painted.
///
/// `None` for a selected freeform shape: its hole is no rectangle, so its dim is painted
/// into the marks layer instead ([`paint_marks`]).
pub fn dim_bands(
    selection: &Selection,
    moving: &SelectionMotion,
    monitor: Rect,
) -> Option<[Rect; 4]> {
    let shape = Shape::of(selection).lit(moving);
    match shape {
        Shape::Path(..) => None,
        _ => Some(monitor.bands_around(shape.dim_hole(moving))),
    }
}

pub(super) fn paint_cutout_shadow(
    p: &mut Painter<'_>,
    window: Rect,
    scale_percent: u32,
    dim: f32,
    dark: bool,
) {
    if dim <= 0.0 {
        return;
    }
    let shadow_opacity = (dim / dim_for_theme(dark)).clamp(0.0, 1.0);
    if shadow_opacity > 0.0 {
        p.glow_around_rect(
            window,
            dip_to_px(CUTOUT_SHADOW_REACH_DIP, scale_percent),
            &CUTOUT_SHADOW_STOPS,
            DIM_RGB,
            shadow_opacity,
        );
    }
}

/// The line over the window under the pointer, `window`, at its final look, with its
/// shadow (at `scale_percent`, over a dim of `dim`, `dark` the theme's): what the
/// compositor's zone line ([`crate::ZoneLine`]) shows, cut from this painted once round its
/// template ([`line_template`], [`line_pieces`]). Only within [`marks_reach`] outside the
/// window and [`marks_inner_reach`] inside it.
pub fn paint_highlight(
    p: &mut Painter<'_>,
    window: Rect,
    scale_percent: u32,
    dim: f32,
    dark: bool,
) {
    let marks = selection_marks_style(scale_percent, false);
    paint_cutout_shadow(p, window, scale_percent, dim, dark);
    let look = Outline {
        gap: 0.0,
        step: 0.0,
        opacity: 1.0,
    };
    marks.outline(p, selection_outline_line(window, marks.width, false), look);
}

/// How far a selected freeform shape's outline paints from its line, in pixels at `scale`
/// percent: the lift shadow round it ([`CUTOUT_SHADOW_REACH_DIP`]), the dark edge's round
/// joins and the white line's mitres ([`Marks::path_reach`], of the widest marks), and the
/// smoothed edge of the dim painted round the shape, with a pixel of room.
pub(super) fn path_marks_reach(scale: u32) -> f32 {
    let widest = selection_marks_style(scale, false);
    widest.path_reach().max(marks_reach(scale) as f32) + 1.0
}

/// Edge dim opacity paired with `dim` for theme `dark`: scales proportionally while
/// fading in/out below full theme strength, and adds the vignette boost at or above full
/// strength.
pub(super) fn vignette_edge(dim: f32, dark: bool) -> f32 {
    let full_center = dim_for_theme(dark);
    if dim <= 0.0 {
        0.0
    } else if dim < full_center {
        dim_edge(full_center) * (dim / full_center)
    } else {
        dim_edge(dim)
    }
}

/// Linearly interpolates [`CUTOUT_SHADOW_STOPS`] at normalized distance `t` in `0.0..=1.0`.
fn cutout_shadow_alpha(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    for pair in CUTOUT_SHADOW_STOPS.windows(2) {
        let ((t0, a0), (t1, a1)) = (pair[0], pair[1]);
        if t <= t1 {
            let span = (t1 - t0).max(f32::EPSILON);
            let u = (t - t0) / span;
            return a0 + (a1 - a0) * u;
        }
    }
    0.0
}

fn shadow_bands<const N: usize>(sample: impl Fn(usize) -> (f32, f32)) -> [(f32, f32); N] {
    let mut bands = std::array::from_fn(|i| sample(N - i));
    // A band adds only what the wider ones under it leave: 1 - (1 - a) / (1 - under).
    for i in (1..N).rev() {
        let under = bands[i - 1].1;
        let want = bands[i].1;
        bands[i].1 = 1.0 - (1.0 - want) / (1.0 - under).max(f32::EPSILON);
    }
    bands
}

/// Paints the outer cutout lift shadow round a closed freeform polygon in
/// [`CUTOUT_SHADOW_BANDS`] smooth bands out to `reach_px`, compensating each inner band for
/// the outer bands under it.
pub(super) fn paint_cutout_shadow_polygon(
    p: &mut Painter<'_>,
    points: &[PointF],
    reach_px: f32,
    opacity: f32,
) {
    if reach_px <= 0.0 || opacity <= 0.0 {
        return;
    }
    let bands = shadow_bands::<CUTOUT_SHADOW_BANDS>(|k| {
        let out_t = k as f32 / CUTOUT_SHADOW_BANDS as f32;
        let mid_t = (k as f32 - 0.5) / CUTOUT_SHADOW_BANDS as f32;
        (reach_px * out_t, cutout_shadow_alpha(mid_t))
    });
    p.glow_around_polygon(points, &bands, DIM_RGB, opacity);
}

/// The outline pulse at `strength` (0.0 to 1.0): the glow just outside a rectangle's edge,
/// or along a freeform shape's outline, never inside the selection.
pub(super) fn paint_glow(
    p: &mut Painter<'_>,
    shape: &Shape<'_>,
    hole: &Hole,
    scale: u32,
    strength: f32,
) {
    const WHITE_RGB: [u8; 3] = [0xff, 0xff, 0xff];
    let px_per_dip = scale as f32 / 100.0;
    match shape {
        Shape::Rect(r, _) | Shape::Window(r) => {
            let reach = dip_to_px(GLOW_REACH_DIP, scale);
            let reach_dip = reach as f32 / px_per_dip;
            let stops = GLOW_SAMPLES_DIP.map(|d| (d / reach_dip, glow_alpha(d)));
            p.glow_around_rect(*r, reach, &stops, WHITE_RGB, strength);
        }
        Shape::Path(..) => {
            // Bands out to evenly spaced distances, each holding the glow's value in the
            // middle of its stretch: widest first, so where they overlap they add up to it.
            let step = GLOW_REACH_DIP / GLOW_BANDS as f32;
            let bands = shadow_bands::<GLOW_BANDS>(|k| {
                let (out, mid) = (step * k as f32, step * (k as f32 - 0.5));
                (out * px_per_dip, glow_alpha(mid))
            });
            p.glow_around_polygon(hole.points(), &bands, WHITE_RGB, strength);
        }
        Shape::None | Shape::Drawing(..) => {}
    }
}

/// The glow's alpha at its peak `d` DIPs outside the selection's edge: its layers laid over
/// one another ([`GLOW_LAYERS`], the ring), each a blurred edge.
fn glow_alpha(d: f32) -> f32 {
    let ring = if d < GLOW_RING_DIP {
        GLOW_RING_ALPHA
    } else {
        0.0
    };
    let clear = GLOW_LAYERS
        .iter()
        .fold(1.0 - ring, |clear, &(spread, sigma, alpha)| {
            clear * (1.0 - alpha * normal_above((d - spread) / sigma))
        });
    1.0 - clear
}

/// The share of a standard normal distribution above `z`.
pub fn normal_above(z: f32) -> f32 {
    0.5 * erfc(z / std::f32::consts::SQRT_2)
}

/// The complementary error function (Abramowitz and Stegun 7.1.26, within 1.5e-7).
fn erfc(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152_1 + t * 1.061_405_4))));
    let e = poly * (-x * x).exp();
    if x >= 0.0 { e } else { 2.0 - e }
}

/// How far the outline pulse paints past the selection's edge, in pixels at `scale`.
pub(super) fn glow_reach(scale: u32) -> i32 {
    dip_to_px(GLOW_REACH_DIP, scale) + 1
}
