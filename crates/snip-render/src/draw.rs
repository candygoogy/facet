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
    BlurLook, Color, Document, Object, ObjectId, Shape, ShapeKind, TextBox, TextFeedback,
    arrow_head, blur_reach, rotation_handle,
};
use snip_geometry::{Point, PointF, Rect, RectF};
use windows::Win32::Graphics::Direct2D::ID2D1Image;
use windows::core::Interface;

use crate::controls::paint::{fade, paint_passing_label, theme};
use crate::painter::{
    Averaged, Caption, Obscured, Painter, TextAlign, TextStyle, annotation_advance, cells_around,
    fits_one_bitmap, input_area, paint_obscured, paint_rect, pieces, pixel_rect,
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
    crop: Option<Rect>,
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
        crop: doc.crop(),
        objects: in_order(doc, in_progress, hidden),
        editing,
    }
}

impl PaintList<'_> {
    /// An output band or a dirty rectangle is never the sampling boundary.
    pub(crate) fn within(mut self, crop: Rect) -> Self {
        self.crop = Some(
            self.crop
                .map_or(crop, |r| r.intersect(&crop).unwrap_or_default()),
        );
        self
    }

    /// The same objects for a view of the whole picture, as while a crop is changed:
    /// filters read past the crop applied before. For the screen only.
    pub fn uncropped(&self) -> Self {
        PaintList {
            crop: None,
            objects: self.objects.clone(),
            editing: self.editing,
        }
    }

    fn boxes(&self) -> impl Iterator<Item = Rect> + '_ {
        self.objects.iter().filter_map(|d| match d.object {
            Object::Redaction(b) => Some(b.rect.whole_pixels()),
            _ => None,
        })
    }
}

/// Paints a pre-built [`PaintList`], culling objects wholly outside `cull` (in picture
/// pixels) when `Some`.
#[allow(
    clippy::too_many_arguments,
    reason = "drawing view and editor frame appearance"
)]
pub fn paint_document_list(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    list: &PaintList<'_>,
    view: ViewTransform,
    cull: Option<RectF>,
    accent: [u8; 4],
    dark: bool,
    opacity: f32,
) {
    PreparedFilters::default().paint(p, backing, list, view, cull, accent, dark, opacity);
}

/// The surfaces for one drawing pass. These must be built before entering
/// a rounded clip or opacity layer, where the target cannot be changed.
#[derive(Default)]
pub struct PreparedFilters(Option<(Vec<Shown>, Vec<BlurResult>)>);

impl PaintList<'_> {
    /// Prepare just the visible filters with the same view and backing
    /// that will be used to paint this list inside a layer.
    pub fn prepare_filters(
        &self,
        p: &mut Painter<'_>,
        backing: Option<&Backing<'_>>,
        view: ViewTransform,
    ) -> PreparedFilters {
        let mut prepared = PreparedFilters::default();
        p.scaled(view.scale, view.offset.x, view.offset.y, |p| {
            prepared.0 = Some(prepare_filters(p, backing, self));
        });
        prepared
    }
}

impl PreparedFilters {
    /// Draw the objects once, consuming the surfaces prepared outside the layer.
    #[allow(
        clippy::too_many_arguments,
        reason = "drawing view and editor frame appearance"
    )]
    pub fn paint(
        self,
        p: &mut Painter<'_>,
        backing: Option<&Backing<'_>>,
        list: &PaintList<'_>,
        view: ViewTransform,
        cull: Option<RectF>,
        accent: [u8; 4],
        dark: bool,
        opacity: f32,
    ) {
        // Share one transient DirectWrite layout between painting the active draft's glyphs
        // and hit-testing its caret/selection in this frame; dropped before returning.
        let editing_caption = list.editing.and_then(|(text, _)| {
            cull.is_none_or(|area| touches(text.edit_bounds(), area))
                .then(|| p.make_caption(text))
                .flatten()
                .map(|c| (text, c))
        });
        let shared = editing_caption.as_ref().map(|(t, c)| (*t, c));
        p.scaled(view.scale, view.offset.x, view.offset.y, |p| {
            paint_objects(p, backing, list, cull, shared, self);
        });
        // Keep the draft frame and caret out of both blur inputs and flattened documents.
        if let Some((text, offset)) = list.editing
            && cull.is_none_or(|area| touches(text.edit_bounds(), area))
        {
            paint_text_edit(
                p,
                text,
                offset,
                view,
                accent,
                dark,
                opacity,
                editing_caption.as_ref().map(|(_, c)| c),
            );
        }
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
    paint_document_list(
        p,
        backing,
        &list,
        view,
        None,
        [245, 140, 38, 255],
        false,
        1.,
    );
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

/// One blur that shows, or one piece of a blur too long for one bitmap: its place among the
/// objects, the pixels of it made, and the pixels under it they are made from.
struct Shown {
    index: usize,
    out: Rect,
    input: Rect,
    /// For a piece, the part of the blur it draws ([`pieces`]).
    cut: Option<Rect>,
}

/// Where the bitmap goes after painting.
enum Reuse {
    Cached,
    Keep(u64),
    Scratch,
}

/// One entry per visible blur, with its cache decision and its pixels once ready.
struct BlurResult {
    // Exclusions to carry forward when another filter reads this one.
    exclusions: Option<u64>,
    reuse: Reuse,
    bitmap: Option<Obscured>,
}

impl BlurResult {
    fn keep(&self) -> bool {
        matches!(self.reuse, Reuse::Keep(_))
    }
}

/// Paints `objects` back to front in the painter's coordinates (picture pixels), skipping
/// those wholly outside `cull`; blurs as the module documentation says.
fn paint_objects(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    list: &PaintList<'_>,
    cull: Option<RectF>,
    shared: Option<(&TextBox, &Caption)>,
    prepared: PreparedFilters,
) {
    let objects = &list.objects;
    let reaches =
        |p: &mut Painter<'_>, d: Drawn<'_>| cull.is_none_or(|a| touches(bounds_of(p, d), a));
    let (shown, mut results) = prepared
        .0
        .unwrap_or_else(|| prepare_filters(p, backing, list));
    if shown.is_empty() {
        // The last blur is gone: so are the averages of the picture, and the hold on it.
        if !objects.iter().any(|d| matches!(d.object, Object::Blur(_))) {
            p.drop_means();
        }
        for &d in objects {
            if reaches(p, d) {
                paint_in_picture_with(p, d, shared);
            }
        }
        return;
    }
    let mut next = shown.iter().enumerate().peekable();
    for (i, &d) in objects.iter().enumerate() {
        let mut blurred = false;
        while let Some((j, _)) = next.next_if(|(_, s)| s.index == i) {
            blurred = true;
            if let Some(r) = results[j].bitmap.take() {
                p.draw_obscured(&r);
                match results[j].reuse {
                    Reuse::Cached => {}
                    Reuse::Keep(k) => p.keep_blur(k, backing.map(|b| b.image.bitmap.clone()), r),
                    Reuse::Scratch => r.release(p),
                }
            }
        }
        if !blurred && !matches!(d.object, Object::Blur(_)) && reaches(p, d) {
            paint_in_picture_with(p, d, shared);
        }
    }
}

fn prepare_filters(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    list: &PaintList<'_>,
) -> (Vec<Shown>, Vec<BlurResult>) {
    let objects = &list.objects;
    let shown = shown_blurs(p, objects);
    if shown.is_empty() {
        return (shown, Vec::new());
    }
    // Kept from an earlier frame per blur when that blur and everything before it is as it
    // was. Redactions also affect earlier filters through the source mask.
    let mut results = blur_results(p, list, &shown, backing);
    // A selection covering the backing can feed a single blur directly
    // when the entire sampling margin is inside the picture.
    let full_selection = matches!((list.crop, backing, shown.as_slice()),
        (Some(clip), Some(b), [s]) if objects.len() == 1
            && matches!(objects[0].object, Object::Blur(blur) if blur.look == BlurLook::Blur)
            && !b.image.is_tiled()
            && placed(b) == clip
            && clip.intersect(&s.input) == Some(s.input));
    // With exclusions, build the input from the visible source first.
    if results.iter().any(|r| r.bitmap.is_none())
        && (list.crop.is_none() || full_selection)
        && list.boxes().next().is_none()
    {
        // Fast path: any missing blur over plain backing with no prior object (or earlier
        // blur) touching its input area reads directly from the backing bitmap, avoiding a
        // scratch bitmap allocation, clear, and copy. A picture in tiles is read from the
        // tile holding all of the blur's input; a blur reading across a tile edge takes the
        // first pass, which draws the picture.
        if let Some(b) = backing.filter(|b| b.image.is_tiled()) {
            for (j, s) in shown.iter().enumerate() {
                if results[j].bitmap.is_some() {
                    continue;
                }
                let Object::Blur(blur) = objects[s.index].object else {
                    continue;
                };
                if prior_touches_input(p, &objects[..s.index], s.input) {
                    continue;
                }
                let input = s.input.translate(-b.origin.x, -b.origin.y);
                let (tile, at) = match b.image.tile_holding(input) {
                    Ok(Some(t)) => t,
                    Ok(None) => continue,
                    Err(e) => {
                        p.fail(e);
                        break;
                    }
                };
                let img = match tile.cast::<ID2D1Image>() {
                    Ok(i) => i,
                    Err(e) => {
                        p.fail(win("render: blur input")(e));
                        break;
                    }
                };
                let at = Point {
                    x: b.origin.x + at.x,
                    y: b.origin.y + at.y,
                };
                results[j].bitmap = paint_obscured(
                    p,
                    Some(&img),
                    at,
                    blur,
                    (s.out, results[j].keep()),
                    Some(&Averaged::plain(&tile, at)),
                )
                .map(|r| r.cut_to(s.cut));
            }
        } else if let Some(b) = backing {
            let mut backing_img: Option<ID2D1Image> = None;
            // Keep the selection's existing grid. Cached means round differently.
            let plain = (!full_selection).then(|| Averaged::plain(&b.image.bitmap, b.origin));
            for (j, s) in shown.iter().enumerate() {
                if results[j].bitmap.is_some() {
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
                results[j].bitmap = paint_obscured(
                    p,
                    Some(img),
                    b.origin,
                    blur,
                    (s.out, results[j].keep()),
                    plain.as_ref(),
                )
                .map(|r| r.cut_to(s.cut));
            }
        }
        if let Some(b) = backing {
            moved_blurs(p, b, objects, &shown, &mut results);
        }
    }
    if results.iter().any(|r| r.bitmap.is_none()) {
        under_pass(p, backing, list, &shown, &mut results);
    }
    (shown, results)
}

/// The still-missing blurs of `shown` that are being drawn or moved over finished marks: from
/// the block means kept of the picture with those marks on it, so that only what such a blur
/// newly comes to is painted and averaged. (A finished blur's result is kept whole.) Not with
/// another blur or pixelation near: what that one shows depends on the part being painted.
fn moved_blurs(
    p: &mut Painter<'_>,
    b: &Backing<'_>,
    objects: &[Drawn<'_>],
    shown: &[Shown],
    results: &mut [BlurResult],
) {
    use std::hash::{Hash, Hasher};
    for (j, s) in shown.iter().enumerate() {
        let Object::Blur(blur) = objects[s.index].object else {
            continue;
        };
        if results[j].bitmap.is_some() || results[j].keep() || blur.look != BlurLook::Blur {
            continue;
        }
        let under = &objects[..s.index];
        let mut marks = std::collections::hash_map::DefaultHasher::new();
        if !under.iter().all(|d| {
            d.stamp.hash(&mut marks);
            d.stamp.is_some()
        }) {
            continue;
        }
        // Marks may reach past the picture: all a blur on the picture reads is covered.
        let past = (blur_reach(blur.strength) as i32).saturating_add(1);
        let placed = placed(b);
        let of = Averaged {
            picture: b.image.bitmap.clone(),
            at: b.origin,
            covers: Rect {
                left: placed.left - past,
                top: placed.top - past,
                right: placed.right + past,
                bottom: placed.bottom + past,
            },
            marks: Some(marks.finish()),
        };
        let Some(cells) = cells_around(&of, blur, s.input) else {
            continue;
        };
        let holds_all = of.covers.intersect(&s.input) == Some(s.input);
        let blur_near = under.iter().any(|d| match d.object {
            Object::Blur(other) => paint_rect(other).is_some_and(|r| r.intersect(&cells).is_some()),
            _ => false,
        });
        if !holds_all || blur_near || !fits_one_pass(cells) {
            continue;
        }
        let Some(area) = p.means_missing(&of, blur, s.input) else {
            let at = Point { x: 0, y: 0 };
            results[j].bitmap =
                paint_obscured(p, None, at, blur, (s.out, results[j].keep()), Some(&of))
                    .map(|r| r.cut_to(s.cut));
            continue;
        };
        with_under(p, area, |p, image, at| {
            paint_backing(p, b, area);
            for &d in under {
                if !matches!(d.object, Object::Blur(_))
                    && touches(bounds_of(p, d), RectF::from(area))
                {
                    paint_in_picture_with(p, d, None);
                }
            }
            results[j].bitmap = paint_obscured(
                p,
                Some(image),
                at,
                blur,
                (s.out, results[j].keep()),
                Some(&of),
            )
            .map(|r| r.cut_to(s.cut));
        });
    }
}

/// Where the picture under a drawing lies.
fn placed(b: &Backing<'_>) -> Rect {
    let size = b.image.size();
    Rect {
        left: 0,
        top: 0,
        right: i32::try_from(size.w).unwrap_or(i32::MAX),
        bottom: i32::try_from(size.h).unwrap_or(i32::MAX),
    }
    .translate(b.origin.x, b.origin.y)
}

/// Paints the part of the picture in `area`.
fn paint_backing(p: &mut Painter<'_>, b: &Backing<'_>, area: Rect) {
    if let Some(part) = placed(b).intersect(&area) {
        p.bitmap(
            b.image,
            part.translate(-b.origin.x, -b.origin.y),
            RectF::from(part),
        );
    }
}

/// Paints with `paint` into a scratch bitmap holding `area` (picture pixels), given as an
/// image and where its first pixel lies, for blurs to read.
fn with_under(
    p: &mut Painter<'_>,
    area: Rect,
    paint: impl FnOnce(&mut Painter<'_>, &ID2D1Image, Point),
) {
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
    // A blur's result is kept, so what it reads is exact.
    p.exact_ink(|p| {
        p.offscreen(&bitmap, at, |p| paint(p, &under, at));
    });
    p.give_back(bitmap);
}

/// True when any object in `prior` could paint pixels inside `input`.
fn prior_touches_input(p: &mut Painter<'_>, prior: &[Drawn<'_>], input: Rect) -> bool {
    let input_f = RectF::from(input);
    prior.iter().any(|&d| match d.object {
        Object::Blur(b) => paint_rect(b).is_some_and(|pr| pr.intersect(&input).is_some()),
        _ => touches(bounds_of(p, d), input_f),
    })
}

/// Look up each visible blur as we work out its key from the picture and the
/// stamps up to that blur, together with the exclusions reaching its input.
fn blur_results(
    p: &mut Painter<'_>,
    list: &PaintList<'_>,
    shown: &[Shown],
    backing: Option<&Backing<'_>>,
) -> Vec<BlurResult> {
    use std::hash::{Hash, Hasher};
    // Each successive key extends the same sequence of fixed-width stamps.
    // Finish a snapshot of the hash at each visible blur, then continue with
    // the next object, including intervening blurs outside the current clip.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let origin = backing.map(|b| (b.origin.x, b.origin.y));
    origin.hash(&mut h);
    let boxes = list.boxes().next().is_some();
    // Never share the unrestricted block-means path with a masked input.
    let masked = boxes || list.crop.is_some();
    masked.hash(&mut h);
    let objects = &list.objects;
    let mut start = 0;
    let mut stamped = true;
    let mut results = Vec::with_capacity(shown.len());
    let under = backing.map(|b| &b.image.bitmap);
    for s in shown {
        for d in &objects[start..=s.index] {
            // Boxes are fully described by their pixel bounds and order
            // below, including a moving box without a stamp.
            if matches!(d.object, Object::Redaction(_)) {
                continue;
            }
            if let Some(st) = d.stamp {
                if stamped {
                    st.hash(&mut h);
                }
            } else {
                stamped = false;
            }
        }
        let exclusions = if stamped && masked {
            filter_exclusions(list, boxes, s, shown, &results)
        } else {
            None
        };
        let key = stamped.then(|| {
            let mut piece = h.clone();
            (exclusions, s.cut.map(|r| (r.left, r.top))).hash(&mut piece);
            piece.finish()
        });
        let bitmap = key.and_then(|k| p.kept_blur(k, under, s.out));
        let reuse = match key {
            Some(_) if bitmap.is_some() => Reuse::Cached,
            Some(k) => Reuse::Keep(k),
            None => Reuse::Scratch,
        };
        results.push(BlurResult {
            exclusions,
            reuse,
            bitmap,
        });
        start = s.index + 1;
    }
    results
}

/// A selection edge matters only where the filter reads. An earlier
/// filter may relay an exclusion outside that rectangle, even through
/// several intervening filters. Its own key already covers that chain.
fn filter_exclusions(
    list: &PaintList<'_>,
    boxes: bool,
    s: &Shown,
    shown: &[Shown],
    prior: &[BlurResult],
) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut hash: Option<std::hash::DefaultHasher> = None;
    let visible = list.crop.map_or(Some(s.input), |c| c.intersect(&s.input));
    if visible != Some(s.input) {
        (0u8, visible).hash(hash.get_or_insert_default());
    }
    if boxes {
        let mut order = 0usize;
        for (i, d) in list.objects.iter().enumerate() {
            let Object::Redaction(b) = d.object else {
                order += 1;
                continue;
            };
            // A later box masks only the backing. An earlier one also
            // paints over marks in sequence, even beyond the crop.
            let before = i < s.index;
            let area = if before { Some(s.input) } else { visible };
            if let Some(r) = area.and_then(|a| a.intersect(&b.rect.whole_pixels())) {
                (1u8, before.then_some(order), r).hash(hash.get_or_insert_default());
            }
        }
    }
    for (prev, result) in shown.iter().zip(prior) {
        if let Some(key) = result.exclusions
            && prev.index < s.index
            && prev.cut.unwrap_or(prev.out).intersect(&s.input).is_some()
        {
            (2u8, list.objects[prev.index].stamp, prev.cut, key).hash(hash.get_or_insert_default());
        }
    }
    hash.map(|h| h.finish())
}

/// The blurs that show in the painter's visible area, front to back worked out (a blur
/// shows where a blur after it reads it too), in order.
fn shown_blurs(p: &Painter<'_>, objects: &[Drawn<'_>]) -> Vec<Shown> {
    let Some(mut need) = p.area_shown() else {
        return Vec::new();
    };
    let mut shown = Vec::new();
    let whole = p.band_of();
    for (index, d) in objects.iter().enumerate().rev() {
        let Object::Blur(b) = d.object else { continue };
        let (Some(rect), Some(paints)) = (pixel_rect(b), paint_rect(b)) else {
            continue;
        };
        let Some(mut out) = p.blur_output(b, paints, need) else {
            continue;
        };
        // A band of a larger painting: the blur worked out as that painting works it out.
        if let Some(w) = whole
            && let Some(all) = paints.intersect(&w)
        {
            out = all.union(&out);
        }
        let Some(input) = input_area(b, rect, out) else {
            continue;
        };
        if fits_one_bitmap(input) {
            need = need.union(&input);
            shown.push(Shown {
                index,
                out,
                input,
                cut: None,
            });
            continue;
        }
        // Too long for one bitmap: in pieces, those that show (last first, as the blurs).
        let seen = need;
        for (cut, out) in pieces(paints, seen).into_iter().rev() {
            if let Some(input) = input_area(b, rect, out) {
                need = need.union(&input);
                shown.push(Shown {
                    index,
                    out,
                    input,
                    cut: Some(cut),
                });
            }
        }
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
    list: &PaintList<'_>,
    shown: &[Shown],
    results: &mut [BlurResult],
) {
    // As few passes as fit one bitmap: blurs far apart, and the pieces of a long one, may
    // need more than one. In order, so each pass finds the earlier blurs made.
    let mut group: Option<(Rect, usize)> = None;
    for (j, s) in shown.iter().enumerate() {
        if results[j].bitmap.is_some() {
            continue;
        }
        let joined = group.map_or(s.input, |(area, _)| area.union(&s.input));
        if let Some((area, last)) = group
            && !fits_one_pass(joined)
        {
            under_pass_of(p, backing, list, shown, results, area, last);
            group = Some((s.input, j));
        } else {
            group = Some((joined, j));
        }
    }
    if let Some((area, last)) = group {
        under_pass_of(p, backing, list, shown, results, area, last);
    }
}

/// Whether one pass may draw all of `area`: it fits one bitmap, of at most 160 MB unless one
/// blur alone needs more.
fn fits_one_pass(area: Rect) -> bool {
    const PIXELS: u64 = 40 << 20;
    fits_one_bitmap(area) && u64::from(area.width()) * u64::from(area.height()) <= PIXELS
}

/// One pass of [`under_pass`]: `area` under the missing blurs of `shown` up to `last_j`.
fn under_pass_of(
    p: &mut Painter<'_>,
    backing: Option<&Backing<'_>>,
    list: &PaintList<'_>,
    shown: &[Shown],
    results: &mut [BlurResult],
    area: Rect,
    last_j: usize,
) {
    let objects = &list.objects;
    let last_obj = shown[last_j].index;
    with_under(p, area, |p, under, at| {
        if let Some(b) = backing
            && let Some(visible) = list.crop.map_or(Some(area), |crop| crop.intersect(&area))
        {
            paint_backing(p, b, visible);
            for mask in list.boxes().filter_map(|r| r.intersect(&visible)) {
                p.fill_rect(mask.into(), [0, 0, 0, 255]);
            }
        }
        let mut next = shown.iter().enumerate().peekable();
        let area_f = RectF::from(area);
        for (i, &d) in objects.iter().enumerate().take(last_obj + 1) {
            let from = next.peek().map_or(shown.len(), |&(j, _)| j);
            let mut to = from;
            while next.next_if(|(_, s)| s.index == i).is_some() {
                to += 1;
            }
            if let Object::Blur(b) = d.object {
                // All its pieces before any is drawn: none reads another's result.
                for (j, s) in shown.iter().enumerate().take(to).skip(from) {
                    if j <= last_j && results[j].bitmap.is_none() {
                        results[j].bitmap =
                            paint_obscured(p, Some(under), at, b, (s.out, results[j].keep()), None)
                                .map(|r| r.cut_to(s.cut));
                    }
                }
                if i < last_obj {
                    for (s, r) in shown.iter().zip(results.iter()).take(to).skip(from) {
                        if let Some(r) = &r.bitmap
                            && s.out.intersect(&area).is_some()
                        {
                            p.draw_obscured(r);
                        }
                    }
                }
            } else if touches(bounds_of(p, d), area_f) {
                paint_in_picture_with(p, d, None);
            }
        }
    });
}

/// Whether `a` (an object's bounds) reaches into `area`, with a pixel for smoothed edges.
fn touches(a: RectF, area: RectF) -> bool {
    a.left - 1.0 < area.right
        && a.right + 1.0 > area.left
        && a.top - 1.0 < area.bottom
        && a.bottom + 1.0 > area.top
}

/// Handle radius and ring width on screen, in DIPs.
const HANDLE_RADIUS: f32 = 5.0;
const HANDLE_RING: f32 = 2.0;
/// How far the frame stands off the shape's outline, in target pixels.
const FRAME_GAP: f32 = 3.0;

/// The selected shape's or blur's frame and handles, in the accent colour, the same size on
/// screen at every zoom: a thin frame round a rectangle, oval or blur with a handle at each corner, and a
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
            p.rotated(text.angle, view.point(text.frame().centre()), |p| {
                p.stroke_rect(view.rect(text.rect).grow(FRAME_GAP), 1.0, accent)
            });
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
    // Target pixels to a DIP: the handles grow with the display's scale.
    let dip = px_per_dip * view.scale;
    let radius = HANDLE_RADIUS * dip;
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
        if len > g + radius {
            let (ux, uy) = (dx / len, dy / len);
            let from = PointF {
                x: f.x + ux * g,
                y: f.y + uy * g,
            };
            let to = PointF {
                x: h.x - ux * radius,
                y: h.y - uy * radius,
            };
            p.line(from, to, 1.0, accent);
        }
        paint_handle(p, h, accent, dip);
    }
    for &h in &handles_buf[..handles_len] {
        paint_handle(p, h, accent, dip);
    }
}

fn paint_handle(p: &mut Painter<'_>, at: PointF, accent: [u8; 4], dip: f32) {
    let radius = HANDLE_RADIUS * dip;
    p.fill_ellipse(at, radius, radius, [255, 255, 255, 255]);
    p.stroke_ellipse(at, radius, radius, HANDLE_RING * dip, accent);
}

fn bgra(c: Color) -> [u8; 4] {
    [c.b, c.g, c.r, c.a]
}

fn annotation_style(size: f32) -> TextStyle {
    TextStyle {
        family: "Segoe UI",
        size,
        weight: 400,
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

#[allow(
    clippy::too_many_arguments,
    reason = "draft text edit overlay parameters"
)]
fn paint_text_edit(
    p: &mut Painter<'_>,
    text: &TextBox,
    offset: usize,
    view: ViewTransform,
    accent: [u8; 4],
    dark: bool,
    opacity: f32,
    prebuilt: Option<&Caption>,
) {
    let accent = crate::contrast::accent(accent);
    // Keep selection and insertion feedback immediate, even on the first frame.
    p.scaled(view.scale, view.offset.x, view.offset.y, |p| {
        p.rotated(text.angle, text.frame().centre(), |p| {
            p.caption_edit_with(text, offset, view.scale, accent, prebuilt)
        });
    });
    draw_caption_frame(p, text, view, accent, dark, opacity, text.feedback);
}

/// The disappearing frame alone. No glyphs, selection or live drag feedback.
pub fn paint_caption_frame(
    p: &mut Painter<'_>,
    text: &TextBox,
    view: ViewTransform,
    accent: [u8; 4],
    dark: bool,
    opacity: f32,
) {
    draw_caption_frame(p, text, view, accent, dark, opacity, TextFeedback::Idle);
}

fn draw_caption_frame(
    p: &mut Painter<'_>,
    text: &TextBox,
    view: ViewTransform,
    accent: [u8; 4],
    dark: bool,
    opacity: f32,
    feedback: TextFeedback,
) {
    if opacity <= 0. {
        return;
    }
    let scale = text.handle_scale;
    let dip = scale * view.scale;
    let shape = text.edit_frame(scale);
    let frame = view.rect(RectF {
        left: shape.a.x,
        top: shape.a.y,
        right: shape.b.x,
        bottom: shape.b.y,
    });
    let centre = view.point(shape.centre());
    let t = theme(dark);
    let contrast = t.contrast.is_some();
    let active = matches!(feedback, TextFeedback::Resizing);
    let ring = if contrast {
        2. * dip
    } else {
        (0.75 * dip).round()
    }
    .max(1.);
    // Centre an upright hairline on a pixel, even at fractional zoom. Keep
    // rotated frames and all hit geometry in the original coordinates.
    let frame = if text.angle == 0. && !contrast {
        let inset = (ring * 0.5).fract();
        let snap = |x: f32| (x - inset).round() + inset;
        RectF {
            left: snap(frame.left),
            top: snap(frame.top),
            right: snap(frame.right),
            bottom: snap(frame.bottom),
        }
    } else {
        frame
    };
    // A picture can be either light or dark regardless of the app theme.
    // Use the same light grips and fine dark keyline over both backgrounds.
    let (stroke, halo, grip) = if contrast {
        (t.focus.0, t.focus.1, t.solid)
    } else {
        ([0, 0, 0, 145], [255, 255, 255, 210], [255; 4])
    };
    let (line, halo) = if active {
        (
            accent,
            fade(
                crate::text_on_accent(accent),
                if contrast { 1. } else { 0.55 },
            ),
        )
    } else {
        (stroke, halo)
    };
    let line = fade(line, opacity);
    let halo_width = if contrast { ring + 1.5 } else { ring + 0.8 };
    if let TextFeedback::Moving { x, y } = feedback {
        let bounds = view.rect(text.bounds());
        let x = x.map(|x| x * view.scale + view.offset.x);
        let y = y.map(|y| y * view.scale + view.offset.y);
        paint_alignment(p, bounds, x, y, dip, fade(accent, opacity));
    }
    p.rotated(text.angle, centre, |p| {
        p.stroke_round_rect(frame, 2. * dip, halo_width, fade(halo, opacity));
        p.stroke_round_rect(frame, 2. * dip, ring, line);
        if dip > 0. {
            paint_text_grips(p, frame, centre, dip, line, fade(grip, opacity));
        }
    });
    if dip <= 0. {
        return;
    }
    let rotating = matches!(feedback, TextFeedback::Rotating { .. });
    let moving = matches!(feedback, TextFeedback::Moving { .. });
    let radius = 10. * dip;
    let (grab, turn) = text.edit_handles(scale);
    let to_screen = |q| view.point(snip_draw::rotate_about(q, shape.centre(), text.angle));
    let (grab, turn) = (to_screen(grab), to_screen(turn));
    let at = PointF {
        x: (grab.x + turn.x) * 0.5,
        y: (grab.y + turn.y) * 0.5,
    };
    let fill = fade(t.solid, opacity);
    let ink = fade(t.icon, opacity);
    let edge = fade(if contrast { t.stroke } else { t.divider_strong }, opacity);
    p.rotated(text.angle, at, |p| {
        let pill = RectF {
            left: at.x - 22. * dip,
            right: at.x + 22. * dip,
            top: at.y - radius,
            bottom: at.y + radius,
        };
        if !contrast {
            let shadow = RectF {
                top: pill.top + dip,
                bottom: pill.bottom + dip,
                ..pill
            };
            p.fill_round_rect(
                shadow.grow(0.5 * dip),
                radius,
                fade(t.raised_shadow.2, 0.6 * opacity),
            );
        }
        p.fill_round_rect(pill, radius, fill);
        p.stroke_round_rect(pill, radius, ring, edge);
        p.line(
            PointF {
                x: at.x,
                y: at.y - 6. * dip,
            },
            PointF {
                x: at.x,
                y: at.y + 6. * dip,
            },
            ring,
            edge,
        );
    });
    if moving || rotating {
        let active = if moving { grab } else { turn };
        p.fill_ellipse(active, radius - dip, radius - dip, fade(accent, opacity));
    }
    let active_ink = fade(crate::text_on_accent(accent), opacity);
    for x in [-2., 2.] {
        for y in [-4., 0., 4.] {
            let dot = PointF {
                x: grab.x + x * dip,
                y: grab.y + y * dip,
            };
            p.fill_ellipse(dot, dip, dip, if moving { active_ink } else { ink });
        }
    }
    let face = RectF {
        left: turn.x - radius,
        right: turn.x + radius,
        top: turn.y - radius,
        bottom: turn.y + radius,
    };
    p.text(
        "\u{E72C}",
        face,
        &TextStyle {
            family: crate::ICON_FONT,
            size: 12. * dip,
            weight: 400,
            align: TextAlign::Center,
        },
        if rotating { active_ink } else { ink },
    );
    if let TextFeedback::Rotating { clip } = feedback {
        // Keep the label upright opposite the pointer. The fixed width and
        // small passing-label cache keep changing numbers out of the UI cache.
        let degrees = (text.angle.to_degrees().round() as i32).rem_euclid(360);
        let point = to_screen(PointF {
            x: shape.centre().x,
            y: shape.b.y + 17. * scale,
        });
        let clip = view.rect(RectF::from(clip));
        let (w, h) = (44. * dip, 22. * dip);
        let left = (point.x - w / 2.).clamp(clip.left, (clip.right - w).max(clip.left));
        let top = (point.y - h / 2.).clamp(clip.top, (clip.bottom - h).max(clip.top));
        let r = RectF {
            left,
            top,
            right: left + w,
            bottom: top + h,
        };
        paint_passing_label(
            p,
            &format!("{degrees}°"),
            r,
            dark,
            (dip * 100.).round() as u32,
        );
    }
}

/// Short continuations of a snapped axis leave the letters unobstructed and
/// avoid invalidating an entire screen-sized cross on each pointer event.
fn paint_alignment(
    p: &mut Painter<'_>,
    bounds: RectF,
    x: Option<f32>,
    y: Option<f32>,
    dip: f32,
    accent: [u8; 4],
) {
    let halo = fade(
        crate::text_on_accent(accent),
        0.7 * f32::from(accent[3]) / 255.,
    );
    let mut mark = |a: PointF, b: PointF| {
        p.line(a, b, dip + 1.5, halo);
        p.line(a, b, dip, accent);
    };
    for sign in [-1., 1.] {
        if let Some(x) = x {
            let edge = if sign < 0. { bounds.top } else { bounds.bottom };
            mark(
                PointF {
                    x,
                    y: edge + sign * 12. * dip,
                },
                PointF {
                    x,
                    y: edge + sign * 42. * dip,
                },
            );
        }
        if let Some(y) = y {
            let edge = if sign < 0. { bounds.left } else { bounds.right };
            mark(
                PointF {
                    x: edge + sign * 12. * dip,
                    y,
                },
                PointF {
                    x: edge + sign * 42. * dip,
                    y,
                },
            );
        }
    }
}

/// Draw the four edge grips in the frame's local axes. Shorten them on tiny
/// boxes so there is always a gap between a side and its corner handles.
fn paint_text_grips(
    p: &mut Painter<'_>,
    frame: RectF,
    centre: PointF,
    dip: f32,
    ink: [u8; 4],
    fill: [u8; 4],
) {
    let radius = 2. * dip;
    let ring = dip.max(1.);
    let extent = |span: f32| (span * 0.5 - 6. * dip).clamp(radius, 6. * dip);
    let horizontal = extent(frame.right - frame.left);
    let vertical = extent(frame.bottom - frame.top);
    let mut pill = |x: f32, y: f32, rx: f32, ry: f32| {
        let r = RectF {
            left: x - rx,
            top: y - ry,
            right: x + rx,
            bottom: y + ry,
        };
        p.fill_round_rect(r, radius, fill);
        p.stroke_round_rect(r, radius, ring, ink);
    };
    for x in [frame.left, frame.right] {
        pill(x, centre.y, radius, vertical);
    }
    for y in [frame.top, frame.bottom] {
        pill(centre.x, y, horizontal, radius);
    }
    let r = 3.5 * dip;
    for x in [frame.left, frame.right] {
        for y in [frame.top, frame.bottom] {
            let at = PointF { x, y };
            p.fill_ellipse(at, r, r, fill);
            p.stroke_ellipse(at, r, r, ring, ink);
        }
    }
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

fn paint_in_picture_with(p: &mut Painter<'_>, d: Drawn<'_>, shared: Option<(&TextBox, &Caption)>) {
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
        Object::Text(text) => {
            let prebuilt = shared.and_then(|(t, c)| std::ptr::eq(t, text).then_some(c));
            p.rotated(text.angle, text.frame().centre(), |p| {
                p.caption_with(text, prebuilt)
            });
        }
        // Whole pixels: none at its edge shows a part of what is under it.
        Object::Redaction(r) => p.fill_rect(r.rect.whole_pixels().into(), [0, 0, 0, 255]),
        // Painted from what is under it, by `paint_objects`.
        Object::Blur(_) => {}
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::renderer::{Backend, Renderer, Target};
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

    #[test]
    fn only_a_full_selection_without_exclusions_can_skip_the_blur_underlay() {
        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 1536, h: 896 };
        let image = r.image(&patterned_bitmap(size.w, size.h)).unwrap();
        let backing = Backing {
            image: &image,
            origin: Point { x: 27, y: 30 },
        };
        let full = placed(&backing);
        let mut doc = Document::new(size);
        doc.add(blur_obj(400., 420., 1040., 680., BlurLook::Blur));
        let paint = |doc: &Document, clip| {
            let mut target = r.offscreen(size).unwrap();
            let mut p = target.begin().unwrap();
            p.clear([0; 4]);
            paint_document_list(
                &mut p,
                Some(&backing),
                &paint_list(doc, None, None).within(clip),
                ViewTransform::IDENTITY,
                None,
                [0; 4],
                false,
                1.,
            );
            p.finish().unwrap();
            (target.res.scratch.created(), target.read_back().unwrap())
        };
        let (direct, first) = paint(&doc, full);
        let (masked, second) = paint(
            &doc,
            Rect {
                left: full.left + 1,
                ..full
            },
        );
        assert!(first.bgra == second.bgra);
        assert_eq!(direct + 1, masked);
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 390.,
                top: 420.,
                right: 400.,
                bottom: 680.,
            },
        }));
        assert_eq!(paint(&doc, full).0, masked);
    }

    #[test]
    fn a_cached_blur_needs_only_the_paint_list_visible_blurs_and_results() {
        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 80, h: 64 };
        let image = r.image(&patterned_bitmap(size.w, size.h)).unwrap();
        let mut target = r.offscreen(size).unwrap();
        let mut doc = Document::new(size);
        doc.add(blur_obj(4., 7., 60., 55., BlurLook::Pixelate));
        let backing = Backing {
            image: &image,
            origin: Point { x: 0, y: 0 },
        };
        let mut frame = || {
            let mut p = target.begin().unwrap();
            p.clear([255; 4]);
            let allocations = crate::allocations::during(|| {
                paint_document(
                    &mut p,
                    Some(&backing),
                    &doc,
                    None,
                    None,
                    ViewTransform::IDENTITY,
                );
            });
            p.finish().unwrap();
            (target.read_back().unwrap(), allocations)
        };
        let (first, _) = frame();
        let (again, allocations) = frame();
        assert!(first.bgra == again.bgra);
        assert!(allocations <= 3, "{allocations} allocations");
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
            style: snip_draw::LetterStyle {
                size: 20,
                ..Default::default()
            },
            ..Default::default()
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
        let caret_x = (text.rect.left + annotation_width("  ", text.em())).floor() as u32;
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
    fn caption_with_a_larger_run_keeps_the_size_of_the_rest() {
        let plain = |text: &str, size| {
            let mut t = TextBox {
                text: text.into(),
                ..Default::default()
            };
            t.style.size = size;
            t
        };
        let small = crate::caption_size(&plain("small words ", 20), 4000.).0;
        let large = crate::caption_size(&plain("W", 80), 4000.).0;
        let mut mixed = plain("small words W", 20);
        mixed.format(12..13, |s| s.size = 80);
        let (width, height) = crate::caption_size(&mixed, 4000.);
        assert!(
            width <= small + large,
            "{width} for {small} and {large}: the small words grew with the large letter"
        );
        // The same letters without a larger one, measured right after it.
        let (again, line) = crate::caption_size(&plain("small words ", 20), 4000.);
        assert_eq!(again, small);
        assert_eq!((line, height), (28., 112.));
    }

    #[test]
    fn annotation_mixed_ink_highlight_and_rotation_survive_export() {
        let r = Renderer::new(Backend::Software).unwrap();
        let mut base = Bitmap::new(Size { w: 320, h: 180 });
        for px in base.bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let image = r.image(&base).unwrap();
        let mut target = r.offscreen(base.size).unwrap();
        let mut doc = Document::new(base.size);
        let mut t = TextBox {
            rect: RectF {
                left: 36.,
                top: 50.,
                right: 272.,
                bottom: 122.,
            },
            text: "HH HH".into(),
            angle: 0.23,
            alignment: snip_draw::Alignment::Center,
            ..Default::default()
        };
        t.style.size = 44;
        t.style.color = Color {
            r: 255,
            a: 255,
            ..Default::default()
        };
        t.format(3..5, |s| {
            s.color = Color {
                b: 255,
                a: 255,
                ..Default::default()
            };
            s.highlight = Some(Color {
                g: 255,
                a: 255,
                ..Default::default()
            });
            s.family = "Consolas";
            s.underline = true;
            s.bold = true;
            s.italic = true;
        });
        let preview = render_doc(
            &r,
            &mut target,
            &image,
            &doc,
            Some(&Object::Text(t.clone())),
            None,
        );
        for channel in 0..3 {
            assert!(
                preview
                    .bgra
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|px| px[channel] > 230
                        && px[(channel + 1) % 3] < 25
                        && px[(channel + 2) % 3] < 25)
                    .count()
                    > 20,
                "missing channel {channel}"
            );
        }
        t.caret = Some(5);
        t.selection = Some(3);
        t.handle_scale = 1.;
        doc.add(Object::Text(t));
        let out = snip_geometry::Region::Rect(Rect {
            left: 0,
            top: 0,
            right: 320,
            bottom: 180,
        });
        let flat = crate::flatten(&r, &base, &doc, Point { x: 0, y: 0 }, &out).unwrap();
        assert_eq!(flat.bgra, preview.bgra);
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
                style: snip_draw::LetterStyle {
                    size: 28,
                    ..Default::default()
                },
                ..Default::default()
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
    fn annotation_undo_and_erase_damage_covers_overhang_and_adjacent_pixelate() {
        let r = Renderer::new(Backend::Software).unwrap();
        let base = patterned_bitmap(300, 260);
        let image = r.image(&base).unwrap();
        let mut target = r.offscreen(base.size).unwrap();

        let mut doc = Document::new(base.size);
        let mut tools = snip_draw::ToolState::new(snip_draw::default_style());
        let label = TextBox {
            rect: RectF {
                left: 52.,
                top: 60.,
                right: 99.,
                bottom: 160.,
            },
            text: "f".into(),
            style: snip_draw::LetterStyle {
                family: "Georgia",
                size: 72,
                italic: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let id = doc.add(Object::Text(label));
        doc.add(Object::Blur(Blur {
            rect: RectF {
                left: 100.,
                top: 60.,
                right: 260.,
                bottom: 220.,
            },
            look: BlurLook::Pixelate,
            strength: 10,
        }));
        let before = render_doc(&r, &mut target, &image, &doc, None, None);
        assert_eq!(
            tools.set_tool(snip_draw::Tool::Eraser),
            snip_draw::Effect::None
        );
        assert_eq!(
            tools.on_input(
                &mut doc,
                snip_draw::Input::Down(PointF { x: 75., y: 110. }),
                snip_draw::Mods::default(),
            ),
            snip_draw::Effect::Changed
        );
        tools.on_input(
            &mut doc,
            snip_draw::Input::Up(PointF { x: 75., y: 110. }),
            snip_draw::Mods::default(),
        );
        assert!(doc.get(id).is_none());
        let erase_area = tools.changed_area().unwrap().grow(12.);
        let after_erase = render_doc(&r, &mut target, &image, &doc, None, None);
        assert_ne!(before.bgra, after_erase.bgra);
        for (i, (a, b)) in before
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after_erase.bgra.as_chunks::<4>().0)
            .enumerate()
        {
            if a != b {
                let (x, y) = ((i % 300) as f32, (i / 300) as f32);
                assert!(
                    x >= erase_area.left
                        && x < erase_area.right
                        && y >= erase_area.top
                        && y < erase_area.bottom,
                    "erase stale ({x},{y}) outside {erase_area:?}"
                );
            }
        }
        assert_eq!(tools.undo(&mut doc), snip_draw::Effect::Changed);
        let undo_area = tools.changed_area().unwrap().grow(12.);
        let after_undo = render_doc(&r, &mut target, &image, &doc, None, None);
        assert_eq!(before.bgra, after_undo.bgra);
        for (i, (a, b)) in after_erase
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after_undo.bgra.as_chunks::<4>().0)
            .enumerate()
        {
            if a != b {
                let (x, y) = ((i % 300) as f32, (i / 300) as f32);
                assert!(
                    x >= undo_area.left
                        && x < undo_area.right
                        && y >= undo_area.top
                        && y < undo_area.bottom,
                    "undo stale ({x},{y}) outside {undo_area:?}"
                );
            }
        }
    }

    #[test]
    fn annotation_drag_feedback_is_local_and_never_part_of_the_fading_frame() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let mut target = renderer.offscreen(Size { w: 300, h: 280 }).unwrap();
        let clip = Rect {
            left: 0,
            top: 0,
            right: 300,
            bottom: 280,
        };
        let accent = [245, 140, 38, 255];
        let mut t = TextBox {
            rect: RectF {
                left: 90.,
                top: 100.,
                right: 210.,
                bottom: 180.,
            },
            handle_scale: 1.,
            ..Default::default()
        };
        let view = ViewTransform::IDENTITY;
        let mut render = |text: &TextBox, dark, opacity, closing| {
            let mut p = target.begin().unwrap();
            p.clear([0; 4]);
            if closing {
                paint_caption_frame(&mut p, text, view, accent, dark, opacity);
            } else {
                draw_caption_frame(&mut p, text, view, accent, dark, opacity, text.feedback);
            }
            p.finish().unwrap();
            target.read_back().unwrap()
        };
        let light = render(&t, false, 1., false);
        let dark = render(&t, true, 1., false);
        assert_ne!(light.pixel(145, 72), dark.pixel(145, 72));
        // The floating control follows the theme. The frame over the picture
        // stays the same, with clear space above its top grip.
        for image in [&light, &dark] {
            assert_eq!(image.pixel(150, 86), Some([0; 4]));
            assert_eq!(image.pixel(82, 92), Some([255; 4]));
        }
        assert_eq!(light.pixel(110, 92), dark.pixel(110, 92));
        for (feedback, sample) in [
            (
                TextFeedback::Moving {
                    x: Some(150.),
                    y: Some(140.),
                },
                (60, 140),
            ),
            (TextFeedback::Rotating { clip }, (150, 205)),
            // Sample the stroke, away from the unchanged grip fill.
            (TextFeedback::Resizing, (110, 92)),
        ] {
            t.feedback = feedback;
            let live = render(&t, false, 1., false);
            assert_ne!(
                live.pixel(sample.0, sample.1),
                light.pixel(sample.0, sample.1),
                "{feedback:?}"
            );
            let damage = view.to_target(t.edit_bounds());
            for (i, pixel) in live.bgra.as_chunks::<4>().0.iter().enumerate() {
                if pixel[3] != 0 {
                    assert!(damage.contains(Point {
                        x: (i % 300) as i32,
                        y: (i / 300) as i32
                    }));
                }
            }
            assert_eq!(render(&t, false, 1., true).bgra, light.bgra);
        }
        assert!(render(&t, true, 0., true).bgra.iter().all(|&b| b == 0));
    }

    #[test]
    fn annotation_edit_grips_scale_with_display_density_but_not_picture_zoom() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let mut target = renderer.offscreen(Size { w: 300, h: 240 }).unwrap();
        for zoom in [0.5, 1., 2.] {
            for density in [1., 2.] {
                let text = TextBox {
                    rect: RectF {
                        left: 60. / zoom,
                        top: 110. / zoom,
                        right: 220. / zoom,
                        bottom: 170. / zoom,
                    },
                    handle_scale: density / zoom,
                    ..Default::default()
                };
                let view = ViewTransform {
                    scale: zoom,
                    offset: PointF::default(),
                };
                let mut p = target.begin().unwrap();
                p.clear([0; 4]);
                let caption = p.make_caption(&text).unwrap();
                paint_text_edit(
                    &mut p,
                    &text,
                    0,
                    view,
                    [245, 140, 38, 255],
                    false,
                    1.,
                    Some(&caption),
                );
                p.finish().unwrap();
                let image = target.read_back().unwrap();
                let pad = (8. * density) as u32;
                let (x, y) = (60 - pad, 110 - pad);
                // Six pixels out from the corner and four from the side grip
                // should hit only the larger set of handles.
                let ink = |x, y| image.pixel(x, y).unwrap()[3] > 100;
                assert_eq!(ink(x - 6, y), density == 2.);
                assert_eq!(ink(x - 4, 140), density == 2.);
                // Sample the ends of the top and bottom grips.
                for edge in [y, 170 + pad] {
                    assert!(ink(144, edge + 2), "missing vertical grip at {edge}");
                }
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

    /// A pixelation over a 4K view takes few drawings at any zoom.
    #[test]
    fn a_zoomed_pixelation_takes_few_drawings() {
        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 3840, h: 2160 };
        let bg = Bitmap::new(size);
        let image = r.image(&bg).unwrap();
        let backing = Backing {
            image: &image,
            origin: Point { x: 0, y: 0 },
        };
        let mut target = r.offscreen(size).unwrap();
        for strength in [1, 6, 10] {
            let mut doc = Document::new(size);
            doc.add(Object::Blur(Blur {
                rect: RectF {
                    left: 21.0,
                    top: 40.0,
                    right: 3820.0,
                    bottom: 2140.0,
                },
                look: BlurLook::Pixelate,
                strength,
            }));
            for (zoom, most) in [
                (1.0, 12),
                (0.637, 120),
                (1.01, 120),
                (1.33, 120),
                (2.5, 120),
                (4.0, 120),
                (8.0, 120),
            ] {
                let part = if zoom == 1.0 { 0.0 } else { 0.13 };
                let view = ViewTransform {
                    scale: zoom,
                    offset: PointF { x: part, y: part },
                };
                let before = target.res.scratch.blown_up();
                let mut p = target.begin().unwrap();
                paint_document(&mut p, Some(&backing), &doc, None, None, view);
                p.finish().unwrap();
                let drawings = target.res.scratch.blown_up() - before;
                assert!(
                    (1..=most).contains(&drawings),
                    "strength {strength} at {zoom}: {drawings} drawings"
                );
            }
        }
    }

    /// `doc` painted with its pixelations by way of the strip, and with a drawing for each two
    /// spans.
    fn both_ways(
        target: &mut Target,
        image: &Image,
        doc: &Document,
        v: ViewTransform,
    ) -> [Bitmap; 2] {
        let backing = Backing {
            image,
            origin: Point { x: 0, y: 0 },
        };
        [true, false].map(|strip| {
            target.res.scratch.by_strip = Some(strip);
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 255]);
            let size = image.size();
            let to = RectF {
                left: v.offset.x,
                top: v.offset.y,
                right: v.offset.x + size.w as f32 * v.scale,
                bottom: v.offset.y + size.h as f32 * v.scale,
            };
            let all = Rect {
                left: 0,
                top: 0,
                right: size.w as i32,
                bottom: size.h as i32,
            };
            p.bitmap_quick(image, all, to);
            paint_document(&mut p, Some(&backing), doc, None, None, v);
            p.finish().unwrap();
            target.read_back().unwrap()
        })
    }

    /// The first pixel two paintings of one size differ in.
    fn first_difference([a, b]: &[Bitmap; 2]) -> Option<usize> {
        let (a, b) = (a.bgra.as_chunks::<4>().0, b.bgra.as_chunks::<4>().0);
        a.iter().zip(b).position(|(a, b)| a != b)
    }

    /// A pixelation's outer column is covered where the box's edge falls on the middle of a
    /// pixel, at a place where rounding once left the picture there.
    #[test]
    fn a_pixelations_outer_column_is_covered_at_a_zoom() {
        let size = Size { w: 2200, h: 1400 };
        let mut picture = Bitmap::new(size);
        for (i, px) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % size.w, i as u32 / size.w);
            let inside = (21..621).contains(&x) && (20..1320).contains(&y);
            let edge = inside && (x == 21 || x == 620 || y == 20 || y == 1319);
            *px = match (inside, edge) {
                (_, true) => [0, 0, 255, 255],
                (true, _) => [20, 20, 20, 255],
                _ => [255, 0, 0, 255],
            };
        }
        let mut doc = Document::new(size);
        doc.add(pixelate((21.0, 20.0, 621.0, 1320.0), 1));
        for backend in [Backend::Hardware, Backend::Software] {
            let r = Renderer::new(backend).unwrap();
            let image = r.image(&picture).unwrap();
            let mut target = r.offscreen(Size { w: 2000, h: 1200 }).unwrap();
            for (left, column) in [(472.57, 500usize), (972.57, 1000)] {
                let view = ViewTransform {
                    scale: 1.33,
                    offset: PointF { x: left, y: 0.13 },
                };
                let ways = both_ways(&mut target, &image, &doc, view);
                // The blocks' means are nearly the box's dark inside; the picture there is a
                // red line half covered by blue.
                for y in 27..1200usize {
                    let px = &ways[0].bgra[(y * 2000 + column) * 4..][..3];
                    let dark = px.iter().all(|c| *c < 60);
                    assert!(dark, "{backend:?} at {left}: {px:?} at {column},{y}");
                }
                assert_eq!(first_difference(&ways), None, "{backend:?} at {left}");
            }
        }
    }

    /// The strip shows what a drawing for each two spans shows, to the last pixel, wherever
    /// the box's edges fall: on the middle of a pixel, a rounding beside it, and anywhere.
    #[test]
    fn a_pixelation_by_way_of_the_strip_is_as_drawn_directly() {
        let size = Size { w: 640, h: 130 };
        let mut picture = Bitmap::new(size);
        for (i, px) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % size.w, i as u32 / size.w);
            let white = ((x + y) % 2) as u8 * 200;
            *px = [white + (y / 3) as u8, white + (x / 12) as u8, white, 255];
        }
        let (across, down) = ([21.0f32, 621.0], [20.0f32, 116.0]);
        let view = Size { w: 1100, h: 260 };
        let mut views = Vec::new();
        for scale in [0.37f32, 1.0, 1.33, 2.7, 7.9] {
            for (at, pixel) in [3.0f32, 500.0, 1000.0].into_iter().enumerate() {
                for edge in 0..2 {
                    for ulps in -1..=1 {
                        let put = |pixel: f32, edge: f32| {
                            let offset = pixel + 0.5 - edge * scale;
                            f32::from_bits(offset.to_bits().wrapping_add_signed(ulps))
                        };
                        let row = [2.0, 130.0, 250.0][at];
                        let offset = PointF {
                            x: put(pixel, across[edge]),
                            y: put(row, down[edge]),
                        };
                        views.push(ViewTransform { scale, offset });
                    }
                }
            }
        }
        // A fixed run of pseudo-random numbers in 0..1.
        let mut seed = 0x9e37_79b9_u32;
        let mut any = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 8) as f32 / 16_777_216.0
        };
        for _ in 0..24 {
            let scale = 0.2 + 7.8 * any() * any();
            let offset = PointF {
                x: 1100.0 * any() - 300.0 * scale * any(),
                y: 260.0 * any() - 60.0 * scale * any(),
            };
            views.push(ViewTransform { scale, offset });
        }
        let hw = Renderer::new(Backend::Hardware)
            .map(|r| r.backend())
            .unwrap_or(Backend::Software);
        let backends: &[Backend] = if hw == Backend::Software {
            &[Backend::Hardware]
        } else {
            &[Backend::Hardware, Backend::Software]
        };
        for &backend in backends {
            let r = Renderer::new(backend).unwrap();
            let image = r.image(&picture).unwrap();
            let mut target = r.offscreen(view).unwrap();
            let docs = [1, 10].map(|strength| {
                let mut doc = Document::new(size);
                doc.add(pixelate((across[0], down[0], across[1], down[1]), strength));
                doc
            });
            for (v, doc) in views.iter().zip(docs.iter().cycle()) {
                let differs = first_difference(&both_ways(&mut target, &image, doc, *v));
                let at = differs.map(|i| (i % view.w as usize, i / view.w as usize));
                assert_eq!(at, None, "{backend:?} at {v:?}");
            }
        }
    }

    fn pixelate((left, top, right, bottom): (f32, f32, f32, f32), strength: u8) -> Object {
        Object::Blur(Blur {
            rect: RectF {
                left,
                top,
                right,
                bottom,
            },
            look: BlurLook::Pixelate,
            strength,
        })
    }

    #[test]
    fn panning_across_a_blur_feather_matches_a_fresh_view() {
        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 156, h: 88 };
        let image = r.image(&patterned_bitmap(size.w, size.h)).unwrap();
        let backing = Backing {
            image: &image,
            origin: Point::default(),
        };
        for masked in [false, true] {
            let mut doc = Document::new(size);
            doc.add(blur_obj(107., 10., 142., 68., BlurLook::Blur));
            if masked {
                doc.add(Object::Redaction(snip_draw::Redaction {
                    rect: RectF {
                        left: 78.,
                        top: 12.,
                        right: 102.,
                        bottom: 76.,
                    },
                }));
            }
            let paint = |target: &mut Target, view| {
                let mut p = target.begin().unwrap();
                p.clear([0; 4]);
                paint_document(&mut p, Some(&backing), &doc, None, None, view);
                p.finish().unwrap();
                target.read_back().unwrap()
            };
            let mut kept = r.offscreen(size).unwrap();
            paint(&mut kept, ViewTransform::IDENTITY);
            for (scale, x, y) in [(1.5, -39., -8.), (2., -118., -52.), (4., -320., -188.)] {
                let view = ViewTransform {
                    scale,
                    offset: PointF { x, y },
                };
                let warm = paint(&mut kept, view);
                let cold = paint(&mut r.offscreen(size).unwrap(), view);
                let peak = warm
                    .bgra
                    .iter()
                    .zip(&cold.bgra)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap();
                assert!(peak <= 1, "{view:?}, masked={masked}, peak={peak}");
                assert_eq!(kept.res.scratch.made(), 1);
            }
        }
    }

    #[test]
    fn resizing_a_distant_selection_keeps_the_blur() {
        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 640, h: 128 };
        let image = r.image(&patterned_bitmap(size.w, size.h)).unwrap();
        let backing = Backing {
            image: &image,
            origin: Point::default(),
        };
        for before in [false, true] {
            let mut target = r.offscreen(size).unwrap();
            let mut doc = Document::new(size);
            let mask = |x| {
                Object::Redaction(snip_draw::Redaction {
                    rect: RectF {
                        left: x,
                        top: 25.,
                        right: x + 25.,
                        bottom: 70.,
                    },
                })
            };
            let hidden = before.then(|| doc.add(mask(405.)));
            doc.add(blur_obj(20., 20., 120., 100., BlurLook::Blur));
            for right in [640, 639, 480] {
                let clip = Rect {
                    left: 0,
                    top: 0,
                    right,
                    bottom: 128,
                };
                let mut p = target.begin().unwrap();
                p.clear([0; 4]);
                let draft = mask(right as f32 - 40.);
                let list = paint_list(&doc, before.then_some(&draft), hidden).within(clip);
                paint_document_list(
                    &mut p,
                    Some(&backing),
                    &list,
                    ViewTransform::IDENTITY,
                    None,
                    [0; 4],
                    false,
                    1.,
                );
                p.finish().unwrap();
                assert_eq!(
                    target.res.scratch.made(),
                    1,
                    "right {right}, earlier box {before}"
                );
            }
        }
    }

    #[test]
    fn crop_and_draft_box_changes_reach_through_a_chain_of_filters() {
        let r = Renderer::new(Backend::Software).unwrap();
        let size = Size { w: 256, h: 64 };
        let mut src = Bitmap::new(size);
        for (i, p) in src.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [
                0,
                0,
                if (120..135).contains(&(i % 256)) {
                    255
                } else {
                    0
                },
                255,
            ];
        }
        let image = r.image(&src).unwrap();
        let backing = Backing {
            image: &image,
            origin: Point::default(),
        };
        let mut doc = Document::new(size);
        // Each block reads half of the previous block. Only the first
        // touches the secret, and the third never touches the first.
        for x in [120., 135., 150.] {
            doc.add(blur_obj(x, 10., x + 30., 40., BlurLook::Pixelate));
        }
        for boxed in [false, true] {
            let mut target = r.offscreen(size).unwrap();
            for left in [10, 11, 135, 12, 135] {
                let clip = Rect {
                    left: if boxed { 0 } else { left },
                    top: 0,
                    right: 256,
                    bottom: 64,
                };
                let mask = Object::Redaction(snip_draw::Redaction {
                    rect: Rect {
                        left: 0,
                        right: left,
                        ..clip
                    }
                    .into(),
                });
                let list = paint_list(&doc, boxed.then_some(&mask), None).within(clip);
                let paint = |target: &mut Target| {
                    let mut p = target.begin().unwrap();
                    p.clear([0; 4]);
                    paint_document_list(
                        &mut p,
                        Some(&backing),
                        &list,
                        ViewTransform::IDENTITY,
                        None,
                        [0; 4],
                        false,
                        1.,
                    );
                    p.finish().unwrap();
                    target.read_back().unwrap()
                };
                let result = paint(&mut target);
                assert_eq!(
                    result,
                    paint(&mut r.offscreen(size).unwrap()),
                    "left {left}, box {boxed}"
                );
                assert_eq!(result.pixel(165, 25).unwrap()[2] == 0, left == 135);
                assert_eq!(target.res.scratch.made(), if left < 12 { 3 } else { 6 });
            }
        }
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

        // Frame 1: two disjoint blurs over plain backing. Each blur keeps its own output
        // bitmap; the picture's block means and the two bitmaps they pass through are shared (5
        // total), with zero union scratch bitmap.
        let frame1 = render_doc(&r, &mut target, &bg_img, &doc, None, None);
        assert_eq!(target.res.scratch.made(), 2);
        assert_eq!(target.res.scratch.created(), 5);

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

    /// The picture's block means are kept while the drawing has a blur, on show or not, and
    /// go with the last one.
    #[test]
    fn the_block_means_go_with_the_last_blur() {
        let r = Renderer::new(Backend::Software).unwrap();
        let bg = patterned_bitmap(320, 240);
        let bg_img = r.image(&bg).unwrap();
        let mut target = r.offscreen(bg.size).unwrap();
        let mut doc = Document::new(bg.size);
        let blur = doc.add(blur_obj(20.0, 20.0, 120.0, 100.0, BlurLook::Blur));
        render_doc(&r, &mut target, &bg_img, &doc, None, None);
        assert_eq!(target.res.scratch.means_kept(), 1);
        let away = blur_obj(900.0, 900.0, 990.0, 990.0, BlurLook::Blur);
        render_doc(&r, &mut target, &bg_img, &doc, Some(&away), Some(blur));
        assert_eq!(target.res.scratch.means_kept(), 1, "dragged out of view");
        doc.remove(blur);
        render_doc(&r, &mut target, &bg_img, &doc, None, None);
        assert_eq!(target.res.scratch.means_kept(), 0);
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

    #[test]
    fn a_blur_dragged_shows_what_one_made_afresh_there_shows() {
        let r = Renderer::new(Backend::Software).unwrap();
        let bg = patterned_bitmap(640, 480);
        let bg_img = r.image(&bg).unwrap();
        let mut target = r.offscreen(bg.size).unwrap();
        let line = |y: f32| {
            Object::Stroke(Stroke {
                points: vec![
                    PointF { x: 0.0, y },
                    PointF {
                        x: 639.0,
                        y: y + 60.0,
                    },
                ]
                .into(),
                color: Color {
                    r: 230,
                    g: 40,
                    b: 30,
                    a: 255,
                },
                width: 12.0,
                highlighter: false,
            })
        };
        // Over the plain picture, over a finished mark, over that and another blur; past the
        // picture's edge and back over where it was. A mark's smoothed edge may come out a
        // level different by where in a bitmap it is drawn; the picture itself may not.
        let plain = Document::new(bg.size);
        let mut marked = Document::new(bg.size);
        let _ = marked.add(line(150.0));
        let mut hidden = marked.clone();
        let _ = hidden.add(blur_obj(300.0, 180.0, 420.0, 260.0, BlurLook::Blur));
        for (name, doc, at_most) in [
            ("plain", plain, 0),
            ("marked", marked, 1),
            ("hidden", hidden, 1),
        ] {
            for x in [-30.0, 60.0, 71.0, 260.0, 330.0, 565.0, 90.0] {
                let b = blur_obj(
                    x,
                    120.0 + x / 4.0,
                    x + 110.0,
                    230.0 + x / 4.0,
                    BlurLook::Blur,
                );
                let kept = render_doc(&r, &mut target, &bg_img, &doc, Some(&b), None);
                let mut fresh = r.offscreen(bg.size).unwrap();
                let afresh = render_doc(&r, &mut fresh, &bg_img, &doc, Some(&b), None);
                let worst = |a: &Bitmap, b: &Bitmap| {
                    let off = a.bgra.iter().zip(&b.bgra).map(|(a, b)| a.abs_diff(*b));
                    off.max().unwrap_or(0)
                };
                let off = worst(&kept, &afresh);
                assert!(off <= at_most, "{name}: a blur at {x} is off by {off}");
                // And let go there, it is the same picture.
                let mut done = doc.clone();
                let _ = done.add(b);
                let finished = render_doc(&r, &mut fresh, &bg_img, &done, None, None);
                let off = worst(&kept, &finished);
                assert!(off <= at_most, "{name}: let go at {x}, off by {off}");
            }
        }
    }
}
