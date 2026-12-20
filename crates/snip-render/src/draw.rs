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

use snip_draw::{
    Color, Document, Object, ObjectId, Shape, ShapeKind, TextBox, arrow_head, rotation_handle,
};
use snip_geometry::{Point, PointF, Rect, RectF};
use windows::Win32::Graphics::Direct2D::ID2D1Image;
use windows::core::Interface;

use crate::painter::{
    Obscured, Painter, TextAlign, TextStyle, UI_FONT, annotation_advance, input_area,
    paint_obscured, paint_rect, pixel_rect,
};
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
pub struct PaintList<'a> {
    objects: Vec<Drawn<'a>>,
    editing: Option<(&'a TextBox, usize)>,
}

/// Builds the back-to-front object list for [`paint_document_list`].
pub fn paint_list<'a>(
    doc: &'a Document,
    in_progress: Option<&'a Object>,
    hidden: Option<ObjectId>,
) -> PaintList<'a> {
    let editing = match in_progress {
        Some(Object::Text(text)) => text.caret.map(|offset| (text, offset)),
        _ => None,
    };
    PaintList {
        objects: in_order(doc, in_progress, hidden),
        editing,
    }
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
        paint_objects(p, backing, &list.objects, cull);
    });
    // Keep the draft frame and caret out of both blur inputs and flattened documents.
    if let Some((text, offset)) = list.editing
        && cull.is_none_or(|area| touches(text.rect, area))
    {
        paint_text_edit(p, text, offset, view);
    }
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
        // As in the painter, allow for glyph overhangs and the contrasting outline.
        (Object::Text(t), _) => t.rect.grow(t.size),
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
    // Kept from an earlier frame per blur when that blur and everything before it is as it
    // was: an unstamped object in progress only invalidates blurs at or after it, never
    // earlier blurs.
    let under = backing.map(|b| b.image.bitmap.clone());
    let keys = blur_keys(objects, &shown, backing);
    let mut results: Vec<Option<Obscured>> = Vec::with_capacity(shown.len());
    let mut from_cache: Vec<bool> = Vec::with_capacity(shown.len());
    let mut any_missing = false;
    for (s, &key) in shown.iter().zip(&keys) {
        if let Some(k) = key
            && let Some(hit) = p.kept_blur(k, under.as_ref(), s.out)
        {
            results.push(Some(hit));
            from_cache.push(true);
        } else {
            results.push(None);
            from_cache.push(false);
            any_missing = true;
        }
    }
    if any_missing {
        // Fast path: any missing blur over plain backing with no prior object (or earlier
        // blur) touching its input area reads directly from the backing bitmap, avoiding a
        // scratch bitmap allocation, clear, and copy.
        if let Some(b) = backing {
            let mut backing_img: Option<ID2D1Image> = None;
            for (j, s) in shown.iter().enumerate() {
                if results[j].is_some() {
                    continue;
                }
                let Object::Blur(blur) = objects[s.index].object else {
                    continue;
                };
                if prior_touches_input(p, &objects[..s.index], s.input) {
                    continue;
                }
                let img = match &backing_img {
                    Some(i) => i,
                    None => match b.image.bitmap.cast::<ID2D1Image>() {
                        Ok(i) => backing_img.insert(i),
                        Err(e) => {
                            p.fail(win("render: blur input")(e));
                            break;
                        }
                    },
                };
                results[j] = paint_obscured(p, img, b.origin, blur, s.out);
            }
        }
        if results.iter().any(Option::is_none) {
            under_pass(p, backing, objects, &shown, &mut results);
        }
    }
    let mut next = shown.iter().enumerate().peekable();
    for (i, &d) in objects.iter().enumerate() {
        if let Some((j, _)) = next.next_if(|(_, s)| s.index == i) {
            if let Some(r) = results[j].take() {
                p.draw_obscured(&r);
                if !from_cache[j] {
                    match keys[j] {
                        Some(k) => p.keep_blur(k, under.clone(), r),
                        None => r.release(p),
                    }
                }
            }
        } else if !matches!(d.object, Object::Blur(_)) && reaches(p, d) {
            paint_in_picture(p, d);
        }
    }
}

/// True when any object in `prior` could paint pixels inside `input`.
fn prior_touches_input(p: &mut Painter<'_>, prior: &[Drawn<'_>], input: Rect) -> bool {
    let input_f = RectF::from(input);
    prior.iter().any(|&d| match d.object {
        Object::Blur(b) => paint_rect(b).is_some_and(|pr| pr.intersect(&input).is_some()),
        _ => touches(bounds_of(p, d), input_f),
    })
}

/// For each blur of `shown`, a key naming it and everything before it: its stamp, the
/// stamps of the objects before it, the picture under them and where it lies. Once an
/// unstamped object (being drawn or moved) appears, that blur and any blurs after it get
/// `None`; earlier blurs still keep their keys.
fn blur_keys(
    objects: &[Drawn<'_>],
    shown: &[Shown],
    backing: Option<&Backing<'_>>,
) -> Vec<Option<u64>> {
    use std::hash::{Hash, Hasher};
    // Each successive key extends the same sequence of fixed-width stamps.
    // Finish a snapshot of the hash at each visible blur, then continue with
    // the next object, including intervening blurs outside the current clip.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let origin = backing.map(|b| (b.origin.x, b.origin.y));
    origin.hash(&mut h);
    let mut start = 0;
    let mut stamped = true;
    let mut keys = Vec::with_capacity(shown.len());
    for s in shown {
        for d in &objects[start..=s.index] {
            if let Some(st) = d.stamp {
                if stamped {
                    st.hash(&mut h);
                }
            } else {
                stamped = false;
            }
        }
        keys.push(stamped.then(|| h.finish()));
        start = s.index + 1;
    }
    keys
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

/// The first pass: the picture and the objects under the still-missing blurs of `shown`,
/// into a scratch bitmap sized only to those missing blurs' inputs. Already-cached or
/// direct-from-backing earlier blurs are drawn into the scratch bitmap without recomputing
/// them when they intersect `area`.
fn under_pass(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    objects: &[Drawn<'_>],
    shown: &[Shown],
    results: &mut [Option<Obscured>],
) {
    let mut area: Option<Rect> = None;
    let mut last_missing: Option<usize> = None;
    for (j, s) in shown.iter().enumerate() {
        if results[j].is_none() {
            area = Some(match area {
                Some(a) => a.union(&s.input),
                None => s.input,
            });
            last_missing = Some(j);
        }
    }
    let (Some(area), Some(last_j)) = (area, last_missing) else {
        return;
    };
    let Some(bitmap) = p.scratch(area.size()) else {
        return;
    };
    let under: ID2D1Image = match bitmap.cast() {
        Ok(i) => i,
        Err(e) => {
            p.fail(win("render: blur input")(e));
            p.give_back(bitmap);
            return;
        }
    };
    let at = Point {
        x: area.left,
        y: area.top,
    };
    let last_obj = shown[last_j].index;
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
        let mut next = shown.iter().enumerate().peekable();
        let area_f = RectF::from(area);
        for (i, &d) in objects.iter().enumerate().take(last_obj + 1) {
            if let Some((j, s)) = next.next_if(|(_, s)| s.index == i) {
                if let Some(existing) = results[j].as_ref() {
                    if j < last_j && s.out.intersect(&area).is_some() {
                        p.draw_obscured(existing);
                    }
                    continue;
                }
                let Object::Blur(b) = d.object else {
                    continue;
                };
                let made = paint_obscured(p, &under, at, b, s.out);
                if j < last_j
                    && let Some(r) = &made
                {
                    p.draw_obscured(r);
                }
                results[j] = made;
            } else if !matches!(d.object, Object::Blur(_)) && touches(bounds_of(p, d), area_f) {
                paint_in_picture(p, d);
            }
        }
    });
    p.give_back(bitmap);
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
/// 1-px line. Text can only be moved, so it has a frame without handles.
pub fn paint_selection_frame(
    p: &mut Painter<'_>,
    o: &Object,
    view: ViewTransform,
    accent: [u8; 4],
    px_per_dip: f32,
) {
    let s = match o {
        Object::Text(text) => {
            p.stroke_rect(view.rect(text.rect).grow(FRAME_GAP), 1.0, accent);
            return;
        }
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

fn annotation_style(size: f32) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size,
        weight: 600,
        align: TextAlign::Start,
    }
}

/// Advance of the widest explicit line of a text annotation, including trailing spaces,
/// in picture pixels. Fall back to an em per character if DirectWrite is unavailable.
pub fn annotation_width(text: &str, size: f32) -> f32 {
    let style = annotation_style(size);
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            annotation_advance(line, &style).unwrap_or_else(|| line.chars().count() as f32 * size)
        })
        .fold(0.0, f32::max)
}

const LINE_HEIGHT: f32 = 1.4;

fn paint_annotation(p: &mut Painter<'_>, text: &TextBox) {
    let style = annotation_style(text.size);
    let ink = bgra(text.color);
    let mut outline = crate::text_on_accent(ink);
    outline[3] = ink[3].min(190);
    let height = text.size * LINE_HEIGHT;
    for (i, line) in text.text.lines().enumerate() {
        let top = text.rect.top + i as f32 * height;
        let r = RectF {
            top,
            bottom: top + height,
            ..text.rect
        };
        p.annotation_line(line, r, &style, ink, outline);
    }
}

fn paint_text_edit(p: &mut Painter<'_>, text: &TextBox, offset: usize, view: ViewTransform) {
    let Some(before) = text.text.get(..offset) else {
        return;
    };
    let line = before.rsplit('\n').next().unwrap_or_default();
    let row = before.bytes().filter(|&b| b == b'\n').count();
    let at = view.point(PointF {
        x: text.rect.left + annotation_width(line, text.size),
        y: text.rect.top + (row as f32 * LINE_HEIGHT + 0.2) * text.size,
    });
    let end = PointF {
        y: at.y + text.size * view.scale,
        ..at
    };
    let frame = view.rect(text.rect);
    p.stroke_rect(frame, 2.0, [0, 0, 0, 160]);
    p.stroke_rect(frame, 1.0, [255, 255, 255, 230]);
    p.line(at, end, 3.0, [0, 0, 0, 255]);
    p.line(at, end, 1.0, [255; 4]);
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
        Object::Stroke(s) => p.ink_stamped(
            d.stamp,
            &s.points,
            s.width,
            bgra(s.color),
            s.highlighter,
            d.stamp.is_none().then_some(&s.points),
        ),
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
        Object::Text(text) => paint_annotation(p, text),
        Object::Redaction(r) => p.fill_rect(r.rect, [0, 0, 0, 255]),
        // Painted from what is under it, by `paint_objects`.
        Object::Blur(_) => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::renderer::{Backend, Renderer};
    use snip_draw::{Blur, BlurLook, Stroke};
    use snip_geometry::{Bitmap, Size};

    fn patterned_bitmap(w: u32, h: u32) -> Bitmap {
        let mut b = Bitmap::new(Size { w, h });
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                b.bgra[i] = ((x * 5 + y * 3) & 0xff) as u8;
                b.bgra[i + 1] = ((x * 2 + y * 7) & 0xff) as u8;
                b.bgra[i + 2] = (((x * 11) ^ (y * 13)) & 0xff) as u8;
                b.bgra[i + 3] = 255;
            }
        }
        b
    }

    fn blur_obj(left: f32, top: f32, right: f32, bottom: f32, look: BlurLook) -> Object {
        Object::Blur(Blur {
            rect: RectF {
                left,
                top,
                right,
                bottom,
            },
            look,
            strength: 5,
        })
    }

    fn render_doc(
        r: &Renderer,
        target: &mut crate::renderer::Target,
        bg_img: &Image,
        doc: &Document,
        in_progress: Option<&Object>,
        hidden: Option<ObjectId>,
    ) -> Bitmap {
        let _ = r;
        let backing = Backing {
            image: bg_img,
            origin: Point { x: 0, y: 0 },
        };
        let sz = bg_img.size();
        {
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 255]);
            p.bitmap(
                bg_img,
                Rect {
                    left: 0,
                    top: 0,
                    right: sz.w as i32,
                    bottom: sz.h as i32,
                },
                RectF {
                    left: 0.0,
                    top: 0.0,
                    right: sz.w as f32,
                    bottom: sz.h as f32,
                },
            );
            paint_document(
                &mut p,
                Some(&backing),
                doc,
                in_progress,
                hidden,
                ViewTransform::IDENTITY,
            );
            p.finish().unwrap();
        }
        target.read_back().unwrap()
    }

    #[test]
    fn annotation_advance_includes_spaces_and_uses_the_widest_line() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut target = r.offscreen(Size { w: 200, h: 100 }).unwrap();
        let mut p = target.begin().unwrap();
        let style = annotation_style(24.0);
        let width = p.text_advance("Ω  ", &style);
        assert!(width > p.text_advance("Ω", &style));
        assert_eq!(annotation_width("i\nΩ  \n", style.size), width);
        assert_eq!(annotation_width("\n", style.size), 0.0);
        p.finish().unwrap();
    }

    #[test]
    fn annotation_preview_matches_flatten_without_retaining_text_or_exporting_draft_marks() {
        let r = Renderer::new(Backend::Software).unwrap();
        let base = patterned_bitmap(180, 120);
        let image = r.image(&base).unwrap();
        let mut target = r.offscreen(base.size).unwrap();
        let mut doc = Document::new(base.size);
        let mut text = TextBox {
            rect: RectF {
                left: 10.0,
                top: 10.0,
                right: 140.0,
                bottom: 94.0,
            },
            text: "é  \n  \nX".into(),
            size: 20.0,
            color: Color {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
            caret: None,
        };
        let preview = render_doc(
            &r,
            &mut target,
            &image,
            &doc,
            Some(&Object::Text(text.clone())),
            None,
        );
        let changed = |top| {
            (top..top + 28).any(|y| (10..140).any(|x| preview.pixel(x, y) != base.pixel(x, y)))
        };
        assert!(changed(10) && !changed(38) && changed(66));
        text.caret = Some("é  \n  ".len());
        let caret_x = (text.rect.left + annotation_width("  ", text.size)).floor() as u32;
        assert!(caret_x > 12);
        let draft = Object::Text(text);
        let editing = render_doc(&r, &mut target, &image, &doc, Some(&draft), None);
        assert_ne!(editing.pixel(caret_x, 52), preview.pixel(caret_x, 52));
        assert_eq!(editing.pixel(caret_x, 80), preview.pixel(caret_x, 80));
        assert_ne!(editing.pixel(80, 10), preview.pixel(80, 10));
        // Commit the draft directly. Neither its frame nor its caret may survive.
        doc.add(draft);
        let out = snip_geometry::Region::Rect(Rect {
            left: 0,
            top: 0,
            right: 180,
            bottom: 120,
        });
        let exported = crate::flatten(&r, &base, &doc, Point { x: 0, y: 0 }, &out).unwrap();
        assert_eq!(exported.bgra, preview.bgra);
        assert_eq!(r.cached_layout_counts(), (0, 0));
    }

    #[test]
    fn annotation_damage_includes_the_changed_blur_on_edit_and_escape() {
        let r = Renderer::new(Backend::Software).unwrap();
        let base = patterned_bitmap(300, 260);
        let image = r.image(&base).unwrap();
        let mut target = r.offscreen(base.size).unwrap();
        for look in [BlurLook::Pixelate, BlurLook::Blur] {
            let mut doc = Document::new(base.size);
            let mut tools = snip_draw::ToolState::new(snip_draw::default_style());
            let mut label = TextBox {
                rect: RectF {
                    left: 126.,
                    top: 100.,
                    right: 192.,
                    bottom: 140.,
                },
                text: " X".into(),
                size: 28.,
                color: Color {
                    r: 255,
                    g: 255,
                    b: 255,
                    a: 255,
                },
                caret: None,
            };
            let id = doc.add(Object::Text(label.clone()));
            doc.add(Object::Blur(Blur {
                rect: RectF {
                    left: 100.,
                    top: 100.,
                    right: 280.,
                    bottom: 244.,
                },
                look,
                strength: 10,
            }));
            let mut previous = render_doc(&r, &mut target, &image, &doc, None, None);
            for cancel in [false, true] {
                if cancel {
                    tools.end_text_preview();
                } else {
                    label.text = "MX".into();
                    tools.preview_text(&doc, Some(id), label.clone());
                }
                let area = tools.changed_area().unwrap().grow(12.);
                let full = render_doc(
                    &r,
                    &mut target,
                    &image,
                    &doc,
                    tools.in_progress(),
                    tools.hidden(),
                );
                assert_ne!(previous.bgra, full.bgra);
                // Replacing only the reported area must equal a fresh full frame.
                for (i, (a, b)) in previous
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(full.bgra.as_chunks::<4>().0)
                    .enumerate()
                {
                    if a != b {
                        let (x, y) = ((i % 300) as f32, (i / 300) as f32);
                        assert!(
                            x >= area.left && x < area.right && y >= area.top && y < area.bottom,
                            "{look:?} cancel={cancel} stale ({x},{y}) outside {area:?}"
                        );
                    }
                }
                previous = full;
            }
        }
    }

    #[test]
    fn annotation_selection_is_a_move_only_frame_at_the_current_zoom() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut target = r.offscreen(Size { w: 200, h: 120 }).unwrap();
        let view = ViewTransform {
            scale: 2.0,
            offset: PointF { x: 10.0, y: 5.0 },
        };
        let obj = Object::Text(TextBox {
            rect: RectF {
                left: 10.0,
                top: 10.0,
                right: 80.0,
                bottom: 45.0,
            },
            ..TextBox::default()
        });
        let mut p = target.begin().unwrap();
        p.clear([0; 4]);
        paint_selection_frame(&mut p, &obj, view, [255; 4], 1.0);
        p.finish().unwrap();
        let frame = target.read_back().unwrap();
        // Frame runs three screen pixels outside the box. A resize handle would
        // leave ink at its corner and a rotation handle above the top edge.
        assert_ne!(frame.pixel(100, 22), Some([0; 4]));
        assert_eq!(frame.pixel(30, 25), Some([0; 4]));
        assert!((0..20).all(|y| frame.pixel(100, y) == Some([0; 4])));
    }

    #[test]
    fn disjoint_blurs_skip_union_scratch_and_keep_first_blur_cached_while_dragging_second() {
        let r = Renderer::new(Backend::Software).unwrap();
        let bg = patterned_bitmap(640, 480);
        let bg_img = r.image(&bg).unwrap();
        let mut target = r.offscreen(bg.size).unwrap();

        let mut doc = Document::new(bg.size);
        let _id1 = doc.add(blur_obj(20.0, 20.0, 120.0, 100.0, BlurLook::Blur));
        let id2 = doc.add(blur_obj(480.0, 340.0, 580.0, 420.0, BlurLook::Blur));

        // Frame 1: two disjoint blurs over plain backing. Each blur allocates only its own
        // output scratch bitmap (2 total), with zero union scratch bitmap.
        let frame1 = render_doc(&r, &mut target, &bg_img, &doc, None, None);
        assert_eq!(target.res.scratch.made(), 2);
        assert_eq!(target.res.scratch.created(), 2);

        // Frame 2: dragging blur #2 (unstamped `in_progress`, `hidden = Some(id2)`).
        // Blur #1 must stay cached (`made` rises by 1, not 2), and pixels must match a fresh
        // uncached render bit-for-bit.
        let moved2 = blur_obj(460.0, 320.0, 560.0, 400.0, BlurLook::Blur);
        let frame2 = render_doc(&r, &mut target, &bg_img, &doc, Some(&moved2), Some(id2));
        assert_eq!(
            target.res.scratch.made(),
            3,
            "blur #1 must hit cache while blur #2 is dragged"
        );
        // Fresh uncached target must produce identical pixels.
        let mut fresh = r.offscreen(bg.size).unwrap();
        let frame2_fresh = render_doc(&r, &mut fresh, &bg_img, &doc, Some(&moved2), Some(id2));
        assert_eq!(frame2.bgra, frame2_fresh.bgra);

        // Frame 1 pixels match fresh render too.
        let mut fresh1 = r.offscreen(bg.size).unwrap();
        let frame1_fresh = render_doc(&r, &mut fresh1, &bg_img, &doc, None, None);
        assert_eq!(frame1.bgra, frame1_fresh.bgra);
    }

    #[test]
    fn overlapping_and_stroke_backed_blurs_keep_earlier_blur_cached_with_exact_pixels() {
        let r = Renderer::new(Backend::Software).unwrap();
        let bg = patterned_bitmap(480, 360);
        let bg_img = r.image(&bg).unwrap();
        let mut target = r.offscreen(bg.size).unwrap();

        let mut doc = Document::new(bg.size);
        let _id1 = doc.add(blur_obj(40.0, 40.0, 180.0, 160.0, BlurLook::Pixelate));
        let _stroke_id = doc.add(Object::Stroke(Stroke {
            points: vec![PointF { x: 100.0, y: 100.0 }, PointF { x: 300.0, y: 220.0 }].into(),
            color: Color {
                r: 230,
                g: 40,
                b: 30,
                a: 255,
            },
            width: 12.0,
            highlighter: false,
        }));
        let id2 = doc.add(blur_obj(120.0, 100.0, 260.0, 220.0, BlurLook::Blur));

        // Frame 1: Blur #1 direct-from-backing + Blur #2 over Blur #1 and the stroke.
        let f1 = render_doc(&r, &mut target, &bg_img, &doc, None, None);
        assert_eq!(target.res.scratch.made(), 2);

        // Frame 2: Drag Blur #2 while still overlapping both Blur #1 and the stroke.
        // Blur #1 must stay cached (`made` rises by 1, not 2).
        let moved2 = blur_obj(135.0, 110.0, 275.0, 230.0, BlurLook::Blur);
        let f2 = render_doc(&r, &mut target, &bg_img, &doc, Some(&moved2), Some(id2));
        assert_eq!(
            target.res.scratch.made(),
            3,
            "blur #1 must stay cached when overlapping blur #2 moves"
        );

        let mut fresh1 = r.offscreen(bg.size).unwrap();
        let f1_ref = render_doc(&r, &mut fresh1, &bg_img, &doc, None, None);
        assert_eq!(f1.bgra, f1_ref.bgra);

        let mut fresh2 = r.offscreen(bg.size).unwrap();
        let f2_ref = render_doc(&r, &mut fresh2, &bg_img, &doc, Some(&moved2), Some(id2));
        assert_eq!(f2.bgra, f2_ref.bgra);
    }
}
