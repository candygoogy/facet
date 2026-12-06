//! A soft glow just outside a shape's outline, never inside it: the selection's outline
//! pulse when a press outside it is held back.
//!
//! Round a rectangle it is four side bands, each filled with a linear gradient away from
//! the edge, and four corner squares filled with radial gradients round the corner: a
//! handful of fills a frame, no bitmap and no blur, so each step of the pulse costs only
//! the ring it covers. Round a freeform shape it is the outline stroked a few times, widest
//! and faintest first, in a layer that keeps only what lies outside the shape.
//!
//! The Text extractor's glow is a stroke in a conic gradient instead: one rounded rectangle
//! stroked with a bitmap brush of the gradient, turned by the brush's transform.

use std::mem::ManuallyDrop;

use snip_geometry::{PointF, Rect, RectF};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FILL_MODE_ALTERNATE,
    D2D1_GRADIENT_STOP,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BRUSH_PROPERTIES, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_GAMMA_2_2, D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, ID2D1Brush,
    ID2D1Geometry, ID2D1GradientStopCollection, ID2D1RenderTarget, ID2D1StrokeStyle,
};
use windows::core::Interface;

use super::{CONIC_SIDE, Painter, add_lines_chunked, rect, rounded};
use crate::renderer::win;

impl Painter<'_> {
    /// Strokes the outline of `r` with corners rounded to `radius`, `width` wide, centred
    /// on its edges, in the Text extractor's conic gradient centred on `r`, turned
    /// clockwise by `turn_deg` (its pink at 3 o'clock at 0), at `opacity` (0.0 to 1.0).
    ///
    /// The gradient's bitmap ([`super::FormatCache::conic`]) is scaled to a square that
    /// holds the whole outline and turned about the centre by the brush's transform: one
    /// stroke a frame, whatever the turn.
    pub(crate) fn stroke_round_rect_conic(
        &mut self,
        r: RectF,
        radius: f32,
        width: f32,
        turn_deg: f32,
        opacity: f32,
    ) {
        let outer = r.grow(width / 2.0);
        if width <= 0.0 || opacity <= 0.0 || !self.visible(outer) {
            return;
        }
        let res = &mut self.target.res;
        let brush = match res.formats.conic(&res.ctx) {
            Ok(b) => b,
            Err(e) => return self.fail(e),
        };
        let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        let side = (outer.right - outer.left).hypot(outer.bottom - outer.top) + 2.0;
        let half = CONIC_SIDE as f32 / 2.0;
        let scale = side / CONIC_SIDE as f32;
        let (sin, cos) = turn_deg.to_radians().sin_cos();
        // Bitmap pixels to the painter's: centred on the bitmap's middle, scaled, turned
        // clockwise on the screen (row vectors: p * M), then moved to the centre.
        let mut m = D2D1_BRUSH_PROPERTIES::default().transform;
        m.M11 = scale * cos;
        m.M12 = scale * sin;
        m.M21 = -scale * sin;
        m.M22 = scale * cos;
        m.M31 = cx - half * (m.M11 + m.M21);
        m.M32 = cy - half * (m.M12 + m.M22);
        let res = &self.target.res;
        // SAFETY: plain values into a live brush of this device; drawing between BeginDraw
        // and EndDraw.
        unsafe {
            brush.SetTransform(&m);
            brush.SetOpacity(opacity.min(1.0));
            res.ctx.DrawRoundedRectangle(
                &rounded(r, radius),
                &brush,
                width,
                None::<&ID2D1StrokeStyle>,
            );
        }
    }

    /// Paints a glow of `rgb` outside the rectangle `r`, `reach` pixels deep, at `opacity`
    /// (0.0 to 1.0). `stops` give its alpha (0.0 to 1.0) by distance from the edge, as a
    /// share of `reach` (0.0 at the edge, 1.0 at the outer end), in order. Nothing is
    /// painted inside `r`.
    pub(crate) fn glow_around_rect(
        &mut self,
        r: Rect,
        reach: i32,
        stops: &[(f32, f32)],
        rgb: [u8; 3],
        opacity: f32,
    ) {
        if reach <= 0 || opacity <= 0.0 || stops.is_empty() || r.is_empty() {
            return;
        }
        let (l, t, ri, b, w) = (r.left, r.top, r.right, r.bottom, reach);
        let f = |v: i32| v as f32;
        let point = |x: i32, y: i32| vec2!(f(x), f(y));
        // Each side: its band, and where its gradient starts (on the edge) and ends.
        let sides = [
            (rect_of(l, t - w, ri, t), point(l, t), point(l, t - w)),
            (rect_of(l, b, ri, b + w), point(l, b), point(l, b + w)),
            (rect_of(l - w, t, l, b), point(l, t), point(l - w, t)),
            (rect_of(ri, t, ri + w, b), point(ri, t), point(ri + w, t)),
        ];
        // Each corner: its square, and the corner the gradient is centred on.
        let corners = [
            (rect_of(l - w, t - w, l, t), point(l, t)),
            (rect_of(ri, t - w, ri + w, t), point(ri, t)),
            (rect_of(l - w, b, l, b + w), point(l, b)),
            (rect_of(ri, b, ri + w, b + w), point(ri, b)),
        ];
        let shows = |band: &Rect| !band.is_empty() && self.visible(RectF::from(*band));
        let mut sides_len = 0;
        let mut sides_vis = [(Rect::default(), vec2!(0.0, 0.0), vec2!(0.0, 0.0)); 4];
        for s in sides {
            if shows(&s.0) {
                sides_vis[sides_len] = s;
                sides_len += 1;
            }
        }
        let mut corners_len = 0;
        let mut corners_vis = [(Rect::default(), vec2!(0.0, 0.0)); 4];
        for c in corners {
            if shows(&c.0) {
                corners_vis[corners_len] = c;
                corners_len += 1;
            }
        }
        if sides_len == 0 && corners_len == 0 {
            return;
        }
        let ctx = self.target.res.ctx.clone();
        let rt: &ID2D1RenderTarget = &ctx;
        let [r_c, g_c, b_c] = rgb.map(|c| f32::from(c) / 255.0);
        let to_stop = |&(position, alpha): &(f32, f32)| D2D1_GRADIENT_STOP {
            position: position.clamp(0.0, 1.0),
            color: D2D1_COLOR_F {
                r: r_c,
                g: g_c,
                b: b_c,
                a: alpha.clamp(0.0, 1.0),
            },
        };
        let mut stack_stops = [D2D1_GRADIENT_STOP::default(); 20];
        let heap_stops: Vec<D2D1_GRADIENT_STOP>;
        let stops: &[D2D1_GRADIENT_STOP] = if stops.len() <= stack_stops.len() {
            for (dst, s) in stack_stops.iter_mut().zip(stops) {
                *dst = to_stop(s);
            }
            &stack_stops[..stops.len()]
        } else {
            heap_stops = stops.iter().map(to_stop).collect();
            &heap_stops
        };
        // SAFETY: plain calls on live objects of this device between BeginDraw and EndDraw;
        // the stops outlive the call that copies them.
        let drawn = unsafe {
            (|| -> windows::core::Result<()> {
                let collection: ID2D1GradientStopCollection =
                    rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                for &(band, start, end) in &sides_vis[..sides_len] {
                    let brush = rt.CreateLinearGradientBrush(
                        &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                            startPoint: start,
                            endPoint: end,
                        },
                        None,
                        &collection,
                    )?;
                    brush.SetOpacity(opacity.min(1.0));
                    ctx.FillRectangle(&rect(RectF::from(band)), &brush);
                }
                for &(square, centre) in &corners_vis[..corners_len] {
                    let brush = rt.CreateRadialGradientBrush(
                        &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                            center: centre,
                            gradientOriginOffset: vec2!(0.0, 0.0),
                            radiusX: f(w),
                            radiusY: f(w),
                        },
                        None,
                        &collection,
                    )?;
                    brush.SetOpacity(opacity.min(1.0));
                    ctx.FillRectangle(&rect(RectF::from(square)), &brush);
                }
                Ok(())
            })()
        };
        if let Err(e) = drawn {
            self.fail(win("render: glow")(e));
        }
    }

    /// Paints a glow of `rgb` outside the closed polygon `points`, at `opacity` (0.0 to
    /// 1.0): the outline stroked once per entry of `bands`, each `(half width, alpha)` in
    /// pixels and 0.0 to 1.0, widest first, keeping only what lies outside the polygon.
    pub(crate) fn glow_around_polygon(
        &mut self,
        points: &[PointF],
        bands: &[(f32, f32)],
        rgb: [u8; 3],
        opacity: f32,
    ) {
        if points.len() < 3 || opacity <= 0.0 || bands.is_empty() {
            return;
        }
        let reach = bands.iter().map(|b| b.0).fold(0.0, f32::max);
        let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in points {
            left = left.min(p.x);
            top = top.min(p.y);
            right = right.max(p.x);
            bottom = bottom.max(p.y);
        }
        let around = RectF {
            left: left - reach - 1.0,
            top: top - reach - 1.0,
            right: right + reach + 1.0,
            bottom: bottom + reach + 1.0,
        };
        if !self.visible(around) {
            return;
        }
        let corners = [
            vec2!(around.left, around.top),
            vec2!(around.right, around.top),
            vec2!(around.right, around.bottom),
            vec2!(around.left, around.bottom),
        ];
        let res = &self.target.res;
        // SAFETY: the geometry is filled and closed before it is used; the point arrays
        // outlive the calls that read them.
        let outside = unsafe {
            res.factory.CreatePathGeometry().and_then(|g| {
                let sink = g.Open()?;
                sink.SetFillMode(D2D1_FILL_MODE_ALTERNATE);
                sink.BeginFigure(corners[0], D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLines(&corners[1..]);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                if let [first, rest @ ..] = points {
                    sink.BeginFigure(vec2!(first.x, first.y), D2D1_FIGURE_BEGIN_FILLED);
                    add_lines_chunked(&sink, rest);
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                }
                sink.Close()?;
                g.cast::<ID2D1Geometry>()
            })
        };
        let outside = match outside {
            Ok(g) => g,
            Err(e) => return self.fail(win("render: glow outline")(e)),
        };
        let mut params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: rect(around),
            geometricMask: ManuallyDrop::new(Some(outside)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Default::default(),
            opacity: opacity.min(1.0),
            opacityBrush: ManuallyDrop::new(None::<ID2D1Brush>),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        params.maskTransform.M11 = 1.0;
        params.maskTransform.M22 = 1.0;
        // SAFETY: pushed and popped around the strokes; the layer keeps its own reference
        // to the mask while it is pushed.
        unsafe { self.target.res.ctx.PushLayer(&params, None) };
        self.layers += 1;
        let [r, g, b] = rgb;
        for &(half, alpha) in bands {
            let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
            if a > 0 && half > 0.0 {
                self.polyline(points, 2.0 * half, [b, g, r, a], true);
            }
        }
        self.layers -= 1;
        // SAFETY: pops the layer pushed above.
        unsafe { self.target.res.ctx.PopLayer() };
        // The mask was only lent to the parameters; this releases it.
        drop(ManuallyDrop::into_inner(params.geometricMask));
    }
}

fn rect_of(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}
