//! Pen and highlighter strokes, painted fast however long they get.
//!
//! A stroke is cut into chunks of [`CHUNK`] segments (each chunk starts on the last point of
//! the one before). Each finished chunk is kept by the target, keyed by its points, width,
//! kind and the flattening tolerance of the scale it is drawn at, that scale rounded up to a
//! power of two ([`tolerance_at`]), so zooming in small steps keeps them: tessellated once into a
//! Direct2D geometry realization when its curve has no tight turn, else as its geometry,
//! stroked plainly each time. Direct2D makes a realization of a tight turn slowly (0.1 to
//! 0.6 ms each, measured 2026-11-29 on a graphics card: 2-10 ms for a scribbled chunk, 150 ms
//! for a zigzag one), and strokes it plainly in 0.02-0.3 ms a chunk whatever its shape; a
//! smooth chunk's realization is made in about 0.2 ms and draws in almost nothing. The last
//! chunk of a stroke being drawn changes with each move, so it is stroked plainly: a
//! realization made each frame cost 2-3 ms now and then besides (a graphics allocation). So
//! a finished stroke rebuilds nothing, and chunks outside the clip are skipped. The stroke
//! drawn whole and the stroke drawn as it grows are the same chunks; the tools repaint each
//! whole once it is finished, so they end with the same pixels.
//!
//! When the scale passes a power of two, tessellated chunks need making again. For 100 of
//! them that took 30 ms, and 20 ms more for the graphics driver to take them in (measured
//! 2026-12-24). A frame that follows a zoom ([`crate::Target::limit_ink`]) makes none, or
//! only a few, and draws the others as kept for a scale near it, until its caller has
//! painted often enough to have them all. A path stroked plainly is exact at any scale.
//!
//! What a paint needs from a stroke's points (its reach, each chunk's reach and the hash of
//! its points) is read once per stroke of the drawing and kept by the target under the
//! stroke's stamp ([`snip_draw::Document::stamped`]), so a frame's cost does not grow with
//! the points already drawn; a stroke in progress supplies its finished chunks directly, so only
//! the growing tail needs a scan.
//!
//! A chunk is drawn as a smooth curve through its points, as Windows Ink draws with
//! `InkDrawingAttributes.FitToCurve` (on by default): quadratic Béziers from the middle of
//! one segment to the middle of the next, each with the point between as its control, and
//! the first and last half-segments straight, so the line still reaches the newest point
//! (no point ahead is waited for). The curve stays inside its points' hull, so the tools'
//! bounds and hit tests on the points hold. A chunk's curve depends on its own points only:
//! where two chunks meet the line goes straight through their shared point.
//!
//! A see-through colour (the highlighter) is painted opaque into a layer that is blended
//! once with the colour's alpha, so the stroke does not darken where it crosses itself or
//! where two chunks meet.

use std::collections::HashMap;
use std::rc::Rc;

use snip_geometry::{PointF, RectF};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ELLIPSE, D2D1_LAYER_OPTIONS1_NONE,
    D2D1_LAYER_PARAMETERS1, D2D1_QUADRATIC_BEZIER_SEGMENT, ID2D1Factory1, ID2D1GeometryRealization,
    ID2D1PathGeometry1,
};

use super::{Painter, rect};
use crate::renderer::win;

/// Segments per chunk: as the tools repaint them ([`snip_draw::INK_CHUNK`]).
pub(crate) const CHUNK: usize = snip_draw::INK_CHUNK;
/// Chunks a target keeps before it drops the ones not used lately.
const KEEP: usize = 4096;
/// Stroke summaries a target keeps before it drops the ones not used lately.
const KEEP_SUMMARIES: usize = 1024;
/// How many doublings of the scale away a chunk made for a larger scale may stand in for
/// another: finer than needed, it only holds more triangles.
const NEAR_FINER: u32 = 6;
/// The same for one made for a smaller scale: at two doublings it is off by a pixel at most.
/// Beyond, zoomed in that far, few chunks show, so they are made at once.
const NEAR_COARSER: u32 = 2;
/// Direct2D's default flattening tolerance, in target pixels.
const TOLERANCE: f32 = 0.25;

/// What a chunk was tessellated from: a hash of its points, its point count, width and
/// kind, and the tolerance (as bits).
type InkKey = [u64; 4];

/// The finished chunks a target keeps, with the frame each was last drawn in; and the
/// summaries of the drawing's strokes, by stamp.
#[derive(Default)]
pub(crate) struct InkCache {
    chunks: HashMap<InkKey, (Kept, u64)>,
    summaries: HashMap<u64, (Rc<Summary>, u64)>,
    /// How many summaries were made: for tests that check they are kept.
    summaries_made: usize,
    /// How many finished chunks were made and how many chunks were drawn: for tests that
    /// check chunks are kept and the clip skips the rest.
    #[cfg(feature = "test-support")]
    chunks_made: usize,
    #[cfg(feature = "test-support")]
    chunks_drawn: usize,
    frame: u64,
    /// How many more chunks this painting may make where one of another tolerance can stand
    /// in; `None`: all it needs.
    may_make: Option<usize>,
    /// A chunk of another tolerance stood in since [`crate::Target::limit_ink`].
    stood_in: bool,
}

/// A chunk as painted: tessellated, or (the last chunk of a stroke being drawn, a curve with
/// a tight turn, or a device context that cannot make realizations) its geometry, stroked
/// plainly.
enum Kept {
    Realized(ID2D1GeometryRealization),
    Plain(ID2D1PathGeometry1),
}

/// What painting a stroke reads from its points, worked out once.
pub(crate) struct Summary {
    /// What the stroke covers, as [`snip_draw::bounds`] gives it.
    pub(crate) bounds: RectF,
    /// What it may touch: grown by a pixel for smoothed edges.
    reach: RectF,
    /// All its points are one point (a dot).
    dot: bool,
    /// Each chunk's reach and the hash of its points.
    chunks: Vec<(RectF, u64)>,
}

impl Summary {
    fn of(points: &[PointF], width: f32) -> Summary {
        let h = width / 2.0;
        let bounds = around(points, h);
        let dot = points
            .first()
            .is_some_and(|&f| points.iter().all(|&q| q == f));
        let last = points.len().saturating_sub(1);
        let mut chunks = Vec::with_capacity(last.div_ceil(CHUNK));
        let mut start = 0;
        while start < last {
            let end = (start + CHUNK).min(last);
            let chunk = &points[start..=end];
            chunks.push((around(chunk, h + 1.0), snip_draw::ink_hash(chunk)));
            start = end;
        }
        Summary {
            bounds,
            reach: bounds.grow(1.0),
            dot,
            chunks,
        }
    }
}

impl InkCache {
    /// Drops every chunk and summary kept.
    pub(crate) fn clear(&mut self) {
        self.chunks.clear();
        self.summaries.clear();
    }

    /// Draws the chunk kept for the tolerance nearest to `tolerance`, the finer first,
    /// within [`NEAR_FINER`] and [`NEAR_COARSER`]. Returns whether one was found.
    fn draw_near(&mut self, key: InkKey, tolerance: f32, draw: impl FnOnce(&Kept)) -> bool {
        let frame = self.frame;
        for k in 1..=NEAR_FINER {
            let by = (1_u32 << k) as f32;
            let coarser = (k <= NEAR_COARSER).then_some(tolerance * by);
            for t in [Some(tolerance / by), coarser].into_iter().flatten() {
                let mut other = key;
                other[3] = tolerance_key(t);
                if let Some((kept, used)) = self.chunks.get_mut(&other) {
                    *used = frame;
                    draw(kept);
                    if matches!(kept, Kept::Plain(_)) {
                        // Only realizations have a tolerance. Keep the same path under the
                        // new key so the next exact paint has nothing to make either.
                        if let Some(path) = self.chunks.remove(&other) {
                            self.chunks.insert(key, path);
                        }
                    } else {
                        self.stood_in = true;
                    }
                    return true;
                }
            }
        }
        false
    }

    /// How many stroke summaries were made.
    #[cfg(feature = "test-support")]
    pub(crate) fn summaries_made(&self) -> usize {
        self.summaries_made
    }

    /// How many chunks are kept.
    #[cfg(feature = "test-support")]
    pub(crate) fn len(&self) -> usize {
        self.chunks.len()
    }

    /// How many finished chunks were made, and how many chunks were drawn.
    #[cfg(feature = "test-support")]
    pub(crate) fn chunk_counts(&self) -> (usize, usize) {
        (self.chunks_made, self.chunks_drawn)
    }

    /// A new frame starts: when the cache is over its size, drops what the last two frames
    /// did not draw.
    pub(crate) fn next_frame(&mut self) {
        self.frame += 1;
        let recent = self.frame.saturating_sub(2);
        if self.chunks.len() > KEEP {
            self.chunks.retain(|_, (_, used)| *used >= recent);
            if self.chunks.len() > KEEP {
                self.chunks.clear();
            }
        }
        if self.summaries.len() > KEEP_SUMMARIES {
            self.summaries.retain(|_, (_, used)| *used >= recent);
        }
    }
}

impl crate::renderer::Target {
    /// From now on each painting makes at most `most` ink chunks for a new scale (`None`:
    /// all it needs, exactly as at rest), and draws the others as it keeps them for a scale
    /// near it: off by a pixel at most, while a zoom moves. Set before each painting.
    pub fn limit_ink(&mut self, most: Option<usize>) {
        self.res.ink.may_make = most;
        self.res.ink.stood_in = false;
    }

    /// Whether the painting since [`Target::limit_ink`](crate::Target::limit_ink) drew ink
    /// made for another scale, so that what shows is not exact yet.
    pub fn ink_stood_in(&self) -> bool {
        self.res.ink.stood_in
    }
}

#[cfg(feature = "test-support")]
impl crate::renderer::Target {
    /// How many finished ink chunks it has made, and how many chunks it has drawn, for
    /// tests that check chunks are kept and a clip skips the others.
    pub fn ink_chunk_counts(&self) -> (usize, usize) {
        self.res.ink.chunk_counts()
    }
}

impl<'a> Painter<'a> {
    /// A pen stroke (round ends and joins) or a highlighter stroke (flat ends, round
    /// joins) through `points`, `width` wide, in `bgra` with straight alpha. A stroke whose
    /// points are all one point is a dot: round for the pen, square for the highlighter.
    pub fn ink(&mut self, points: &[PointF], width: f32, bgra: [u8; 4], highlighter: bool) {
        self.ink_stamped(None, points, width, bgra, highlighter, None);
    }

    /// [`Painter::ink`] for a stroke of the drawing with its `stamp`, whose summary the
    /// target keeps ([`Painter::ink_summary`]); `None` reads the points (a stroke in
    /// progress).
    pub(crate) fn ink_stamped(
        &mut self,
        stamp: Option<u64>,
        points: &[PointF],
        width: f32,
        bgra: [u8; 4],
        highlighter: bool,
        live: Option<&snip_draw::InkPoints>,
    ) {
        let Some(&first) = points.first() else {
            return;
        };
        let summary = stamp.map(|s| self.ink_summary(s, points, width));
        let reach = match (&summary, live) {
            (Some(s), _) => s.reach,
            (None, Some(path)) => path.bounds().grow(width / 2.0 + 1.0),
            _ => around(points, width / 2.0 + 1.0),
        };
        if width <= 0.0 || !self.visible(reach) {
            return;
        }
        let [b, g, r, a] = bgra;
        let opaque = [b, g, r, 255];
        let dot = summary
            .as_ref()
            .map_or_else(|| points.iter().all(|&q| q == first), |s| s.dot);
        let draw = |p: &mut Painter<'a>| {
            if dot {
                let h = width / 2.0;
                if highlighter {
                    let square = RectF {
                        left: first.x - h,
                        top: first.y - h,
                        right: first.x + h,
                        bottom: first.y + h,
                    };
                    p.fill_rect(square, opaque);
                } else {
                    p.fill_ellipse(first, h, h, opaque);
                }
            } else {
                p.ink_chunks(points, width, opaque, highlighter, summary.as_deref(), live);
            }
        };
        if a == 255 {
            draw(self);
        } else {
            self.layer(reach, f32::from(a) / 255.0, draw);
        }
    }

    /// The summary of the stroke with `stamp` (its `points`, `width` wide): kept, or made
    /// now.
    pub(crate) fn ink_summary(&mut self, stamp: u64, points: &[PointF], width: f32) -> Rc<Summary> {
        let ink = &mut self.target.res.ink;
        let frame = ink.frame;
        if let Some((s, used)) = ink.summaries.get_mut(&stamp) {
            *used = frame;
            return Rc::clone(s);
        }
        let s = Rc::new(Summary::of(points, width));
        ink.summaries.insert(stamp, (Rc::clone(&s), frame));
        ink.summaries_made += 1;
        s
    }

    fn ink_chunks(
        &mut self,
        points: &[PointF],
        width: f32,
        bgra: [u8; 4],
        highlighter: bool,
        summary: Option<&Summary>,
        live: Option<&snip_draw::InkPoints>,
    ) {
        let tolerance = tolerance_at(self.scale());
        self.set_color(bgra);
        let last = points.len() - 1;
        let mut start = 0;
        let mut k = 0;
        while start < last {
            let end = (start + CHUNK).min(last);
            let chunk = &points[start..=end];
            start = end;
            let kept = summary.and_then(|s| s.chunks.get(k)).copied().or_else(|| {
                live?
                    .chunk(k)
                    .map(|(bounds, hash)| (bounds.grow(width / 2.0 + 1.0), hash))
            });
            k += 1;
            let reach = kept.map_or_else(|| around(chunk, width / 2.0 + 1.0), |(r, _)| r);
            if !self.visible(reach) {
                continue;
            }
            #[cfg(feature = "test-support")]
            {
                self.target.res.ink.chunks_drawn += 1;
            }
            // The stroke in progress has no summary; its last chunk grows until it has all
            // its segments (the tools repaint it whole then). Skip hashing while growing.
            let growing = summary.is_none() && start == last && chunk.len() <= CHUNK;
            let key = (!growing).then(|| {
                let hash = kept.map_or_else(|| snip_draw::ink_hash(chunk), |(_, h)| h);
                key(hash, chunk.len(), width, highlighter, tolerance)
            });
            if let Err(e) = self.paint_chunk(key, chunk, width, tolerance, highlighter) {
                return self.fail(e);
            }
        }
    }

    /// Paints with `f` with every ink chunk made for its scale: for what is kept.
    pub(crate) fn exact_ink(&mut self, f: impl FnOnce(&mut Painter<'a>)) {
        let most = self.target.res.ink.may_make.take();
        f(self);
        self.target.res.ink.may_make = most;
    }

    /// Draws straight from the cache without taking another COM reference to the style,
    /// context or geometry. A growing chunk has no key and is never kept.
    fn paint_chunk(
        &mut self,
        key: Option<InkKey>,
        chunk: &[PointF],
        width: f32,
        tolerance: f32,
        highlighter: bool,
    ) -> Result<(), snip_win::WinError> {
        let res = &mut self.target.res;
        let style = if highlighter { &res.flat } else { &res.round };
        let draw = |kept: &Kept| match kept {
            Kept::Realized(made) => {
                if let Some(ctx1) = &res.ctx1 {
                    // SAFETY: this device's realization and brush, between BeginDraw and EndDraw.
                    unsafe { ctx1.DrawGeometryRealization(made, &res.brush) };
                }
            }
            Kept::Plain(geometry) => {
                // SAFETY: a closed geometry and live resources between BeginDraw and EndDraw.
                unsafe { res.ctx.DrawGeometry(geometry, &res.brush, width, style) };
            }
        };
        let curve = || curve_geometry(&res.factory, chunk).map_err(win("render: ink"));
        let Some(key) = key else {
            draw(&Kept::Plain(curve()?));
            return Ok(());
        };
        let frame = res.ink.frame;
        if let Some((kept, used)) = res.ink.chunks.get_mut(&key) {
            *used = frame;
            draw(kept);
            return Ok(());
        }
        match &mut res.ink.may_make {
            Some(0) => {
                if res.ink.draw_near(key, tolerance, draw) {
                    return Ok(());
                }
            }
            Some(n) => *n -= 1,
            None => {}
        }
        let geometry = curve()?;
        let kept = match res.ctx1.as_ref().filter(|_| !has_tight_turn(chunk, width)) {
            Some(ctx1) => {
                // SAFETY: the geometry is closed before it is realized.
                unsafe { ctx1.CreateStrokedGeometryRealization(&geometry, tolerance, width, style) }
                    .map(Kept::Realized)
                    .map_err(win("render: ink realization"))?
            }
            None => Kept::Plain(geometry),
        };
        draw(&kept);
        res.ink.chunks.insert(key, (kept, frame));
        #[cfg(feature = "test-support")]
        {
            res.ink.chunks_made += 1;
        }
        Ok(())
    }

    /// The scale of the current transform (painters only move and scale).
    pub(crate) fn scale(&self) -> f32 {
        self.transform[0].abs()
    }

    /// Paints with `f` into a layer limited to `bounds`, blended over what was there with
    /// `opacity`.
    pub(crate) fn layer(&mut self, bounds: RectF, opacity: f32, f: impl FnOnce(&mut Painter<'a>)) {
        let mut params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: rect(bounds),
            geometricMask: std::mem::ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Default::default(),
            opacity: opacity.clamp(0.0, 1.0),
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        params.maskTransform.M11 = 1.0;
        params.maskTransform.M22 = 1.0;
        // SAFETY: pushed and popped around `f`; the parameters hold no interfaces, so the
        // `ManuallyDrop` fields leak nothing.
        unsafe { self.target.res.ctx.PushLayer(&params, None) };
        f(self);
        // SAFETY: pops the layer pushed above.
        unsafe { self.target.res.ctx.PopLayer() };
    }
}

/// The smooth curve through `chunk` (module documentation), as a closed path geometry.
fn curve_geometry(
    factory: &ID2D1Factory1,
    chunk: &[PointF],
) -> windows::core::Result<ID2D1PathGeometry1> {
    let v = |q: PointF| vec2!(q.x, q.y);
    let mid = |a: PointF, b: PointF| vec2!((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
    // SAFETY: plain calls on live objects; the sink is closed before the geometry is used.
    unsafe {
        let geometry = factory.CreatePathGeometry()?;
        let sink = geometry.Open()?;
        if let [first, .., last] = chunk {
            sink.BeginFigure(v(*first), D2D1_FIGURE_BEGIN_HOLLOW);
            if chunk.len() == 2 {
                sink.AddLine(v(*last));
            } else {
                sink.AddLine(mid(chunk[0], chunk[1]));
                let mut buf = [D2D1_QUADRATIC_BEZIER_SEGMENT::default(); 64];
                let mut len = 0;
                for w in chunk.windows(2).skip(1) {
                    buf[len] = D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: v(w[0]),
                        point2: mid(w[0], w[1]),
                    };
                    len += 1;
                    if len == buf.len() {
                        sink.AddQuadraticBeziers(&buf);
                        len = 0;
                    }
                }
                if len > 0 {
                    sink.AddQuadraticBeziers(&buf[..len]);
                }
                sink.AddLine(v(*last));
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        Ok(geometry)
    }
}

/// Whether the curve through `chunk` (module documentation) bends anywhere more tightly than
/// a stroke `width` wide can follow: tighter than half the width, where the inner edge of
/// the stroke folds back on itself. Direct2D makes a realization of such a turn slowly.
///
/// Each Bézier's tangent changes linearly, B'(t) = 2((1 - t)u + tv) with u and v its two
/// half-segments, and B' x B'' = 4(u x v) is constant, so its tightest radius is
/// 2 * min|(1 - t)u + tv|^3 / |u x v|, where the tangent is shortest.
fn has_tight_turn(chunk: &[PointF], width: f32) -> bool {
    let half = width / 2.0;
    chunk.windows(3).any(|w| {
        let u = ((w[1].x - w[0].x) / 2.0, (w[1].y - w[0].y) / 2.0);
        let v = ((w[2].x - w[1].x) / 2.0, (w[2].y - w[1].y) / 2.0);
        let (uu, vv) = (u.0 * u.0 + u.1 * u.1, v.0 * v.0 + v.1 * v.1);
        if uu == 0.0 || vv == 0.0 {
            // A repeated point: the Bézier is straight.
            return false;
        }
        let cross = u.0 * v.1 - u.1 * v.0;
        if cross.abs() <= 1e-6 * uu.max(vv) {
            // In line: straight on, or straight back (a cusp).
            return u.0 * v.0 + u.1 * v.1 < 0.0;
        }
        // The shortest tangent, where u + t(v - u) is perpendicular to v - u.
        let d = (v.0 - u.0, v.1 - u.1);
        let t = (-(u.0 * d.0 + u.1 * d.1) / (d.0 * d.0 + d.1 * d.1)).clamp(0.0, 1.0);
        let m = (u.0 + t * d.0, u.1 + t * d.1);
        let shortest = (m.0 * m.0 + m.1 * m.1).sqrt();
        2.0 * shortest.powi(3) / cross.abs() < half
    })
}

fn key(hash: u64, len: usize, width: f32, highlighter: bool, tolerance: f32) -> InkKey {
    [
        hash,
        len as u64,
        u64::from(width.to_bits()) | (u64::from(highlighter) << 32),
        tolerance_key(tolerance),
    ]
}

fn tolerance_key(tolerance: f32) -> u64 {
    u64::from(tolerance.to_bits())
}

/// The flattening tolerance, in picture pixels, of chunks drawn at `scale` target pixels to
/// a picture pixel: [`TOLERANCE`] on the target at `scale` rounded up to a power of two, so
/// the curve is never further than that from its true line, and a zoom that stays within
/// one power of two uses the chunks kept (Microsoft's advice for geometry realizations under
/// a changing scale: make them again only after a 2x change). At a power of two (the
/// overlay, a flattening, 100 %) it is exactly the target's tolerance there.
pub(crate) fn tolerance_at(scale: f32) -> f32 {
    let up = scale.max(1e-3).log2().ceil().exp2();
    TOLERANCE / up
}

/// The smallest rectangle around `points`, grown by `by`.
fn around(points: &[PointF], by: f32) -> RectF {
    let mut r = RectF {
        left: f32::MAX,
        top: f32::MAX,
        right: f32::MIN,
        bottom: f32::MIN,
    };
    for q in points {
        r.left = r.left.min(q.x);
        r.top = r.top.min(q.y);
        r.right = r.right.max(q.x);
        r.bottom = r.bottom.max(q.y);
    }
    RectF {
        left: r.left - by,
        top: r.top - by,
        right: r.right + by,
        bottom: r.bottom + by,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(n: usize, f: impl Fn(f32) -> (f32, f32)) -> Vec<PointF> {
        (0..n)
            .map(|i| {
                let (x, y) = f(i as f32);
                PointF { x, y }
            })
            .collect()
    }

    #[test]
    fn stroke_summaries_fit_the_segments_including_a_shared_endpoint() {
        for (n, expected) in [
            (1, 0),
            (2, 1),
            (CHUNK + 1, 1),
            (CHUNK + 2, 2),
            (5 * CHUNK, 5),
        ] {
            let points = line(n, |i| (i, i * 0.5));
            let summary = Summary::of(&points, 3.0);
            assert_eq!(summary.chunks.len(), expected);
            assert_eq!(summary.chunks.capacity(), expected);
            for (i, (_, hash)) in summary.chunks.iter().enumerate() {
                let start = i * CHUNK;
                let end = (start + CHUNK).min(n - 1);
                assert_eq!(*hash, snip_draw::ink_hash(&points[start..=end]));
            }
        }
    }

    #[test]
    fn a_tight_turn_is_one_a_stroke_of_its_width_cannot_follow() {
        let straight = line(64, |i| (i, 10.0));
        let arc = line(64, |i| {
            let a = i * 2.0 / 400.0;
            (400.0 * a.cos(), 400.0 * a.sin())
        });
        // Radius 15: loose for a 4 px pen, tight for a 40 px one.
        let loops = line(64, |i| {
            let a = i * 2.0 / 15.0;
            (15.0 * a.cos() + i * 0.4, 15.0 * a.sin())
        });
        let zigzag = line(64, |i| (i * 4.0, if i % 2.0 == 0.0 { 0.0 } else { 20.0 }));
        let scribble = line(64, |i| {
            let a = i * std::f32::consts::TAU / 12.0;
            (i * 3.0, 100.0 * a.sin())
        });
        let back = line(3, |i| (if i == 1.0 { 10.0 } else { 0.0 }, 0.0));
        for (name, points, width, tight) in [
            ("straight", &straight, 4.0, false),
            ("arc", &arc, 4.0, false),
            ("loops", &loops, 4.0, false),
            ("loops, wide pen", &loops, 40.0, true),
            ("zigzag", &zigzag, 4.0, true),
            ("scribble", &scribble, 4.0, true),
            ("straight back", &back, 4.0, true),
        ] {
            assert_eq!(has_tight_turn(points, width), tight, "{name}");
        }
    }

    /// The tolerance is the target's own at a power of two (a flattening, the overlay), is
    /// never coarser than it on the target, and is one value from just over one power of
    /// two up to the next.
    #[test]
    fn the_tolerance_is_the_target_s_at_the_power_of_two_above_the_scale() {
        assert_eq!(tolerance_at(1.0), TOLERANCE);
        assert_eq!(tolerance_at(0.5), TOLERANCE * 2.0);
        assert_eq!(tolerance_at(2.0), TOLERANCE / 2.0);
        for k in 1..400 {
            let scale = k as f32 * 0.01;
            assert!(tolerance_at(scale) * scale <= TOLERANCE, "{scale}");
        }
        assert_eq!(tolerance_at(0.51), tolerance_at(0.99));
        assert_eq!(tolerance_at(1.01), tolerance_at(1.99));
    }
}
