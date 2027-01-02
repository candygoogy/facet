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
use snip_geometry::{ClosedPath, Point, PointF, Rect, RectF, Region};
use windows::Win32::Graphics::Direct2D::ID2D1Image;
use windows::core::Interface;

use crate::controls::paint::{fade, paint_passing_label, theme};
use crate::painter::{
    Averaged, Caption, Obscured, Painter, TextAlign, TextStyle, cells_around, fits_one_bitmap,
    input_area, paint_obscured, paint_rect, pieces, pixel_rect,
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
    path: Option<&'a ClosedPath>,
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
        path: None,
        objects: in_order(doc, in_progress, hidden),
        editing,
    }
}

impl<'a> PaintList<'a> {
    pub(crate) fn selection(mut self, region: Option<&'a Region>) -> Self {
        if let Some(Region::Path(path)) = region {
            self.path = Some(path);
        }
        self
    }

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
            path: None,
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
pub(crate) fn paint_document_list(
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
        && list.path.is_none()
        && (list.crop.is_none() || full_selection)
        && list.boxes().next().is_none()
    {
        // Fast path: any missing blur over plain backing with no prior object (or earlier
        // blur) touching its input area reads directly from the backing bitmap, avoiding a
        // scratch bitmap allocation, clear, and copy. A picture in tiles is read from the
        // tile holding all of the blur's input; a blur reading across a tile edge takes the
        // first pass, which draws the picture.
        if let Some(b) = backing {
            let tiled = b.image.is_tiled();
            let mut backing_img: Option<ID2D1Image> = None;
            // Keep the selection's existing grid. Cached means round differently.
            let plain =
                (!tiled && !full_selection).then(|| Averaged::plain(&b.image.bitmap, b.origin));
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
                let tile_img;
                let tile_grid;
                let (img, at, grid) = if tiled {
                    let input = s.input.translate(-b.origin.x, -b.origin.y);
                    let (tile, at) = match b.image.tile_holding(input) {
                        Ok(Some(t)) => t,
                        Ok(None) => continue,
                        Err(e) => {
                            p.fail(e);
                            break;
                        }
                    };
                    tile_img = match tile.cast::<ID2D1Image>() {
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
                    tile_grid = Averaged::plain(&tile, at);
                    (&tile_img, at, Some(&tile_grid))
                } else {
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
                    (img, b.origin, plain.as_ref())
                };
                results[j].bitmap =
                    paint_obscured(p, Some(img), at, blur, (s.out, results[j].keep()), grid)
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
            covers: placed.grow(past),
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
            paint_backing(p, b, area, None);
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
pub(crate) fn paint_backing(
    p: &mut Painter<'_>,
    b: &Backing<'_>,
    area: Rect,
    path: Option<&ClosedPath>,
) {
    let Some(part) = placed(b).intersect(&area) else {
        return;
    };
    let mut copy = |part: Rect| {
        p.bitmap(
            b.image,
            part.translate(-b.origin.x, -b.origin.y),
            RectF::from(part),
        );
    };
    if let Some(path) = path {
        // Use the very same pixel centres as the final CPU cut, even on a diagonal.
        let bounds = path.bounds();
        path.for_each_span(|row, from, to| {
            let top = bounds.top + row as i32;
            let run = Rect {
                left: bounds.left + from as i32,
                right: bounds.left + to as i32,
                top,
                bottom: top + 1,
            };
            if let Some(inside) = run.intersect(&part) {
                copy(inside);
            }
        });
    } else {
        copy(part);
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
    if let Some(path) = list.path {
        path.points().hash(&mut h);
    }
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
            paint_backing(p, b, visible, list.path);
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
            let frame = r.grow(g);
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
mod tests;
