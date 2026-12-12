//! Painting drawings: the objects of a [`snip_draw::Document`] over a picture.
//!
//! Objects are in picture pixels; a [`ViewTransform`] places them on the target (the
//! editor's zoom and scroll, or the overlay's monitor offset). Strokes go through
//! [`Painter::ink`], which keeps their tessellation, so a long stroke repaints cheaply.
//!
//! A blur hides the picture and the objects before it, so painting goes in two passes when
//! a blur shows: first the picture and the objects up to the last blur shown are painted
//! into a scratch bitmap, in picture pixels, each blur made from what that bitmap holds
//! when its turn comes (and laid into it for the blurs after); then the objects are painted
//! on the target as usual, each blur as its result. The screen (the overlay's marks layer,
//! the editor's canvas) and [`crate::flatten`] go through the same code. Only the part of
//! each blur that shows, and what that part reads, is made.

use snip_draw::{Color, Document, Object, ObjectId, Shape, ShapeKind, arrow_head, rotation_handle};
use snip_geometry::{Point, PointF, Rect, RectF};
use windows::Win32::Graphics::Direct2D::ID2D1Image;
use windows::core::Interface;

use crate::painter::{Obscured, Painter, input_area, paint_obscured, paint_rect, pixel_rect};
use crate::renderer::{Image, win};

/// The picture under a drawing, which blurs hide: `image`, its top-left pixel at `origin`
/// in drawing coordinates.
#[derive(Clone, Copy)]
pub struct Backing<'a> {
    /// The picture.
    pub image: &'a Image,
    /// Where its top-left pixel is, in drawing coordinates.
    pub origin: Point,
}

/// From picture pixels to target pixels: `target = picture * scale + offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewTransform {
    /// Target pixels per picture pixel.
    pub scale: f32,
    /// Where the picture's origin lands on the target.
    pub offset: PointF,
}

impl ViewTransform {
    /// Picture pixels shown one to one at the target's origin.
    pub const IDENTITY: ViewTransform = ViewTransform {
        scale: 1.0,
        offset: PointF { x: 0.0, y: 0.0 },
    };

    /// `r` in target pixels, rounded outwards and grown by one pixel for smoothed edges:
    /// the pixels to repaint and present when `r` changed.
    pub fn to_target(&self, r: RectF) -> Rect {
        let t = self.rect(r);
        Rect {
            left: t.left.floor() as i32 - 1,
            top: t.top.floor() as i32 - 1,
            right: t.right.ceil() as i32 + 1,
            bottom: t.bottom.ceil() as i32 + 1,
        }
    }

    /// A picture point on the target.
    pub fn point(&self, q: PointF) -> PointF {
        PointF {
            x: q.x * self.scale + self.offset.x,
            y: q.y * self.scale + self.offset.y,
        }
    }

    /// A target point in picture pixels.
    pub fn to_picture(&self, q: PointF) -> PointF {
        let s = if self.scale.abs() < f32::EPSILON {
            1.0
        } else {
            self.scale
        };
        PointF {
            x: (q.x - self.offset.x) / s,
            y: (q.y - self.offset.y) / s,
        }
    }

    /// A picture rectangle on the target.
    pub(crate) fn rect(&self, r: RectF) -> RectF {
        let (a, b) = (
            self.point(PointF {
                x: r.left,
                y: r.top,
            }),
            self.point(PointF {
                x: r.right,
                y: r.bottom,
            }),
        );
        RectF {
            left: a.x.min(b.x),
            top: a.y.min(b.y),
            right: a.x.max(b.x),
            bottom: a.y.max(b.y),
        }
    }
}

/// Ordered drawing list built once per frame so multi-dirty-rect passes avoid rebuilding
/// the object order vector for each dirty rectangle.
pub struct PaintList<'a>(Vec<Drawn<'a>>);

/// Builds the back-to-front object list for [`paint_document_list`].
pub fn paint_list<'a>(
    doc: &'a Document,
    in_progress: Option<&'a Object>,
    hidden: Option<ObjectId>,
) -> PaintList<'a> {
    PaintList(in_order(doc, in_progress, hidden))
}

/// Paints a pre-built [`PaintList`], culling objects wholly outside `cull` (in picture
/// pixels) when `Some`.
pub fn paint_document_list(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    list: &PaintList<'_>,
    view: ViewTransform,
    cull: Option<RectF>,
) {
    p.scaled(view.scale, view.offset.x, view.offset.y, |p| {
        paint_objects(p, backing, &list.0, cull);
    });
}

/// Paints the document's objects back to front, the one being moved (`hidden`) in its
/// place as `in_progress` shows it, or else `in_progress` on top. Blurs hide `backing` (the
/// picture, already painted under the objects or not) and the objects before them; with no
/// backing, only those objects, over transparent black.
pub fn paint_document(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    doc: &Document,
    in_progress: Option<&Object>,
    hidden: Option<ObjectId>,
    view: ViewTransform,
) {
    let list = paint_list(doc, in_progress, hidden);
    paint_document_list(p, backing, &list, view, None);
}

/// An object to paint, with its stamp in the document ([`Document::stamped`]) when it is
/// the document's: what the target works out from it is kept under that.
#[derive(Clone, Copy)]
pub(crate) struct Drawn<'a> {
    pub(crate) object: &'a Object,
    pub(crate) stamp: Option<u64>,
}

/// The objects to paint, back to front: the document's, the one being moved (`hidden`)
/// in its place as `in_progress`; a new object in progress on top.
pub(crate) fn in_order<'a>(
    doc: &'a Document,
    in_progress: Option<&'a Object>,
    hidden: Option<ObjectId>,
) -> Vec<Drawn<'a>> {
    let objects = doc.stamped();
    let mut out = Vec::with_capacity(objects.size_hint().0 + usize::from(in_progress.is_some()));
    let mut placed = false;
    let fresh = |object| Drawn {
        object,
        stamp: None,
    };
    for (id, stamp, o) in objects {
        if Some(id) == hidden {
            if let Some(n) = in_progress {
                out.push(fresh(n));
                placed = true;
            }
        } else {
            out.push(Drawn {
                object: o,
                stamp: Some(stamp),
            });
        }
    }
    if !placed && let Some(n) = in_progress {
        out.push(fresh(n));
    }
    out
}

/// What `d` covers ([`snip_draw::bounds`]); a stroke's from the summary its target keeps.
fn bounds_of(p: &mut Painter<'_>, d: Drawn<'_>) -> RectF {
    match (d.object, d.stamp) {
        (Object::Stroke(s), Some(stamp)) => p.ink_summary(stamp, &s.points, s.width).bounds,
        (o, _) => snip_draw::bounds(o),
    }
}

/// One blur that shows: its place among the objects, the pixels of it made, and the pixels
/// under it they are made from.
struct Shown {
    index: usize,
    out: Rect,
    input: Rect,
}

/// Paints `objects` back to front in the painter's coordinates (picture pixels), skipping
/// those wholly outside `cull`; blurs as the module documentation says.
pub(crate) fn paint_objects(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    objects: &[Drawn<'_>],
    cull: Option<RectF>,
) {
    let reaches =
        |p: &mut Painter<'_>, d: Drawn<'_>| cull.is_none_or(|a| touches(bounds_of(p, d), a));
    let shown = shown_blurs(p, objects);
    if shown.is_empty() {
        for &d in objects {
            if reaches(p, d) {
                paint_in_picture(p, d);
            }
        }
        return;
    }
    // Kept from an earlier frame when every blur shown and everything under it is as it
    // was: then nothing is blurred again.
    let under = backing.map(|b| b.image.bitmap.clone());
    let keys = blur_keys(objects, &shown, backing);
    let kept: Option<Vec<Obscured>> = keys.as_ref().and_then(|keys| {
        keys.iter()
            .zip(&shown)
            .map(|(&k, s)| p.kept_blur(k, under.as_ref(), s.out))
            .collect()
    });
    let fresh = kept.is_none();
    let made = kept.map_or_else(
        || under_pass(p, backing, objects, &shown),
        |k| k.into_iter().map(Some).collect(),
    );
    let mut results = made.into_iter().enumerate();
    let mut next = shown.iter().peekable();
    for (i, &d) in objects.iter().enumerate() {
        if next.peek().is_some_and(|s| s.index == i) {
            next.next();
            if let Some((j, Some(r))) = results.next() {
                p.draw_obscured(&r);
                match keys.as_ref().filter(|_| fresh) {
                    Some(keys) => p.keep_blur(keys[j], under.clone(), r),
                    None if fresh => r.release(p),
                    // A kept result: its bitmap stays kept.
                    None => {}
                }
            }
        } else if !matches!(d.object, Object::Blur(_)) && reaches(p, d) {
            paint_in_picture(p, d);
        }
    }
}

/// For each blur of `shown`, a key naming it and everything under it: its stamp, the
/// stamps of the objects before it, the picture under them and where it lies. `None` when
/// one of them has no stamp (an object being drawn or moved): it changes from frame to
/// frame, and nothing is kept.
fn blur_keys(
    objects: &[Drawn<'_>],
    shown: &[Shown],
    backing: Option<&Backing<'_>>,
) -> Option<Vec<u64>> {
    use std::hash::{Hash, Hasher};
    // Each successive key extends the same sequence of fixed-width stamps.
    // Finish a snapshot of the hash at each visible blur, then continue with
    // the next object, including intervening blurs outside the current clip.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let origin = backing.map(|b| (b.origin.x, b.origin.y));
    origin.hash(&mut h);
    let mut start = 0;
    let mut keys = Vec::with_capacity(shown.len());
    for s in shown {
        for d in &objects[start..=s.index] {
            d.stamp?.hash(&mut h);
        }
        keys.push(h.finish());
        start = s.index + 1;
    }
    Some(keys)
}

/// The blurs that show in the painter's visible area, front to back worked out (a blur
/// shows where a blur after it reads it too), in order.
fn shown_blurs(p: &Painter<'_>, objects: &[Drawn<'_>]) -> Vec<Shown> {
    let Some(mut need) = p.area_shown() else {
        return Vec::new();
    };
    let mut shown = Vec::new();
    for (index, d) in objects.iter().enumerate().rev() {
        let Object::Blur(b) = d.object else { continue };
        let (Some(rect), Some(paints)) = (pixel_rect(b), paint_rect(b)) else {
            continue;
        };
        let Some(out) = paints.intersect(&need) else {
            continue;
        };
        let Some(input) = input_area(b, rect, out) else {
            continue;
        };
        need = need.union(&input);
        shown.push(Shown { index, out, input });
    }
    shown.reverse();
    shown
}

/// The first pass: the picture and the objects under the blurs of `shown`, into a scratch
/// bitmap, each blur made in turn. One result per blur of `shown`, `None` where it failed
/// (reported by [`Painter::finish`]).
fn under_pass(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    objects: &[Drawn<'_>],
    shown: &[Shown],
) -> Vec<Option<Obscured>> {
    let mut results: Vec<Option<Obscured>> = Vec::new();
    // Fast path: a single blur over plain backing with no prior non-blur objects touching
    // its input area reads directly from the backing bitmap, avoiding a scratch bitmap
    // allocation, clear, and full-area GPU copy.
    if let [s] = shown
        && let Some(b) = backing
        && let Object::Blur(blur) = objects[s.index].object
    {
        let input_f = RectF::from(s.input);
        let any_prior = objects[..s.index]
            .iter()
            .any(|&d| !matches!(d.object, Object::Blur(_)) && touches(bounds_of(p, d), input_f));
        if !any_prior {
            let under: ID2D1Image = match b.image.bitmap.cast() {
                Ok(i) => i,
                Err(e) => {
                    p.fail(win("render: blur input")(e));
                    return vec![None];
                }
            };
            let made = paint_obscured(p, &under, b.origin, blur, s.out);
            return vec![made];
        }
    }
    let Some(area) = shown.iter().map(|s| s.input).reduce(|a, b| a.union(&b)) else {
        return results;
    };
    let Some(bitmap) = p.scratch(area.size()) else {
        return results;
    };
    let under: ID2D1Image = match bitmap.cast() {
        Ok(i) => i,
        Err(e) => {
            p.fail(win("render: blur input")(e));
            p.give_back(bitmap);
            return results;
        }
    };
    let at = Point {
        x: area.left,
        y: area.top,
    };
    let last = shown.last().map_or(0, |s| s.index);
    p.offscreen(&bitmap, at, |p| {
        if let Some(b) = backing {
            let size = b.image.size();
            let whole = Rect {
                left: 0,
                top: 0,
                right: i32::try_from(size.w).unwrap_or(i32::MAX),
                bottom: i32::try_from(size.h).unwrap_or(i32::MAX),
            };
            let placed = whole.translate(b.origin.x, b.origin.y);
            if let Some(part) = placed.intersect(&area) {
                p.bitmap(
                    b.image,
                    part.translate(-b.origin.x, -b.origin.y),
                    RectF::from(part),
                );
            }
        }
        let mut next = shown.iter().peekable();
        let area = RectF::from(area);
        for (i, &d) in objects.iter().enumerate().take(last + 1) {
            if let Some(s) = next.next_if(|s| s.index == i) {
                let Object::Blur(b) = d.object else {
                    results.push(None);
                    continue;
                };
                let made = paint_obscured(p, &under, at, b, s.out);
                if let Some(r) = &made {
                    p.draw_obscured(r);
                }
                results.push(made);
            } else if !matches!(d.object, Object::Blur(_)) && touches(bounds_of(p, d), area) {
                paint_in_picture(p, d);
            }
        }
    });
    p.give_back(bitmap);
    results.resize_with(shown.len(), || None);
    results
}

/// Whether `a` (an object's bounds) reaches into `area`, with a pixel for smoothed edges.
fn touches(a: RectF, area: RectF) -> bool {
    a.left - 1.0 < area.right
        && a.right + 1.0 > area.left
        && a.top - 1.0 < area.bottom
        && a.bottom + 1.0 > area.top
}

/// Handle radius and frame width on screen, in target pixels.
const HANDLE_RADIUS: f32 = 5.0;
const HANDLE_RING: f32 = 2.0;
/// How far the frame stands off the shape's outline, in target pixels.
const FRAME_GAP: f32 = 3.0;

/// The selected shape's or blur's frame and handles, in the accent colour, a fixed size on
/// screen: a thin frame round a rectangle, oval or blur with a handle at each corner, and a
/// handle at each end of a line or arrow; a shape's frame and corners turn with it. A
/// shape also has its rotation handle ([`snip_draw::rotation_handle`], placed with
/// `px_per_dip` picture pixels to a DIP, as the tools place it), joined to the frame by a
/// 1-px line. Other objects have none.
pub fn paint_selection_frame(
    p: &mut Painter<'_>,
    o: &Object,
    view: ViewTransform,
    accent: [u8; 4],
    px_per_dip: f32,
) {
    let s = match o {
        Object::Shape(s) => *s,
        Object::Blur(bl) => Shape {
            kind: ShapeKind::Rectangle,
            a: PointF {
                x: bl.rect.left,
                y: bl.rect.top,
            },
            b: PointF {
                x: bl.rect.right,
                y: bl.rect.bottom,
            },
            ..Shape::default()
        },
        _ => return,
    };
    // How far the frame stands off the outline's centre, on screen.
    let g = s.width * view.scale / 2.0 + FRAME_GAP;
    let mut handles_buf = [PointF::default(); 4];
    let handles_len = match s.kind {
        ShapeKind::Line | ShapeKind::Arrow => {
            handles_buf[0] = view.point(s.a);
            handles_buf[1] = view.point(s.b);
            2
        }
        ShapeKind::Rectangle | ShapeKind::Oval => {
            let r = view.rect(RectF {
                left: s.a.x.min(s.b.x),
                top: s.a.y.min(s.b.y),
                right: s.a.x.max(s.b.x),
                bottom: s.a.y.max(s.b.y),
            });
            let frame = RectF {
                left: r.left - g,
                top: r.top - g,
                right: r.right + g,
                bottom: r.bottom + g,
            };
            if s.angle == 0.0 {
                p.stroke_rect(frame, 1.0, accent);
            } else {
                p.rotated(s.angle, view.point(s.centre()), |p| {
                    p.stroke_rect(frame, 1.0, accent)
                });
            }
            for (dst, &c) in handles_buf.iter_mut().zip(s.corners().iter()) {
                *dst = view.point(c);
            }
            4
        }
    };
    if matches!(o, Object::Shape(_)) {
        let (handle, foot) = rotation_handle(&s, px_per_dip);
        let (h, f) = (view.point(handle), view.point(foot));
        let (dx, dy) = (h.x - f.x, h.y - f.y);
        let len = (dx * dx + dy * dy).sqrt();
        if len > g + HANDLE_RADIUS {
            let (ux, uy) = (dx / len, dy / len);
            let from = PointF {
                x: f.x + ux * g,
                y: f.y + uy * g,
            };
            let to = PointF {
                x: h.x - ux * HANDLE_RADIUS,
                y: h.y - uy * HANDLE_RADIUS,
            };
            p.line(from, to, 1.0, accent);
        }
        paint_handle(p, h, accent);
    }
    for &h in &handles_buf[..handles_len] {
        paint_handle(p, h, accent);
    }
}

fn paint_handle(p: &mut Painter<'_>, at: PointF, accent: [u8; 4]) {
    p.fill_ellipse(at, HANDLE_RADIUS, HANDLE_RADIUS, [255, 255, 255, 255]);
    p.stroke_ellipse(at, HANDLE_RADIUS, HANDLE_RADIUS, HANDLE_RING, accent);
}

fn bgra(c: Color) -> [u8; 4] {
    [c.b, c.g, c.r, c.a]
}

/// A rectangle or oval in the box `r`, upright in the painter's coordinates.
fn upright_box(p: &mut Painter<'_>, s: &Shape, r: RectF, outline: [u8; 4]) {
    if s.kind == ShapeKind::Rectangle {
        if let Some(f) = s.fill {
            p.fill_rect(r, bgra(f));
        }
        p.stroke_rect(r, s.width, outline);
    } else {
        let c = PointF {
            x: (r.left + r.right) / 2.0,
            y: (r.top + r.bottom) / 2.0,
        };
        let (rx, ry) = ((r.right - r.left) / 2.0, (r.bottom - r.top) / 2.0);
        if let Some(f) = s.fill {
            p.fill_ellipse(c, rx, ry, bgra(f));
        }
        p.stroke_ellipse(c, rx, ry, s.width, outline);
    }
}

fn paint_in_picture(p: &mut Painter<'_>, d: Drawn<'_>) {
    match d.object {
        Object::Stroke(s) => {
            p.ink_stamped(d.stamp, &s.points, s.width, bgra(s.color), s.highlighter)
        }
        Object::Shape(s) => {
            let r = RectF {
                left: s.a.x.min(s.b.x),
                top: s.a.y.min(s.b.y),
                right: s.a.x.max(s.b.x),
                bottom: s.a.y.max(s.b.y),
            };
            let outline = bgra(s.outline);
            match s.kind {
                ShapeKind::Rectangle | ShapeKind::Oval if s.angle != 0.0 => {
                    let upright = Shape { angle: 0.0, ..*s };
                    p.rotated(s.angle, s.centre(), |p| {
                        upright_box(p, &upright, r, outline)
                    });
                }
                ShapeKind::Rectangle | ShapeKind::Oval => upright_box(p, s, r, outline),
                ShapeKind::Line => p.round_line(s.a, s.b, s.width, outline),
                ShapeKind::Arrow => {
                    let head = arrow_head(s.a, s.b, s.width);
                    let back = PointF {
                        x: (head[1].x + head[2].x) / 2.0,
                        y: (head[1].y + head[2].y) / 2.0,
                    };
                    // The shaft stops at the head's back; an arrow shorter than its head
                    // is only the head.
                    let shaft =
                        (back.x - s.a.x) * (s.b.x - s.a.x) + (back.y - s.a.y) * (s.b.y - s.a.y);
                    if shaft > 0.0 {
                        p.round_line(s.a, back, s.width, outline);
                    }
                    p.fill_polygon(&head, outline);
                }
            }
        }
        Object::Redaction(r) => p.fill_rect(r.rect, [0, 0, 0, 255]),
        // Painted from what is under it, by `paint_objects`.
        Object::Blur(_) => {}
    }
}
