//! Flattening: the captured picture with its drawings, as one bitmap for the clipboard and
//! the file.

use snip_draw::{Document, Object, PictureChange};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use std::collections::VecDeque;
use std::sync::Arc;

use snip_win::{CopyJob, Taken, Wake, WinError, copy_off_thread};

use crate::draw::{Backing, ViewTransform, paint_document};
use crate::renderer::{BandRows, Image, ReadBack, Renderer, Target, copy_rows_into};

/// The picture `base`, whose top-left pixel sits at `origin` in drawing coordinates, with
/// `doc`'s objects painted over it, cut to `out` (in drawing coordinates).
///
/// The result has the size of `out`'s bounds, with premultiplied alpha. Parts of `out` that
/// `base` does not cover are transparent; with a [`Region::Path`] the pixels outside the
/// shape are transparent too, drawings included. A drawing with no objects is copied on the
/// CPU without the graphics card, so a plain capture costs nothing extra.
pub fn flatten(
    r: &Renderer,
    base: &Bitmap,
    doc: &Document,
    origin: Point,
    out: &Region,
) -> Result<Bitmap, WinError> {
    flatten_with(r, base, None, doc, origin, out)
}

/// [`flatten`] with `base` already on the graphics card as `image` (the editor's picture),
/// so it is not uploaded again; `image` must hold exactly `base`'s pixels.
pub fn flatten_image(
    r: &Renderer,
    base: &Bitmap,
    image: &Image,
    doc: &Document,
    origin: Point,
    out: &Region,
) -> Result<Bitmap, WinError> {
    flatten_with(r, base, Some(image), doc, origin, out)
}

/// A drawing lent by the editor or a snapshot already taken for a pin.
/// [`start_flatten_image`] only needs to own one for work that spans several turns.
pub trait FlattenDrawing: std::borrow::Borrow<Document> {
    /// Returns the supplied snapshot, or takes one without copying undo history.
    fn into_snapshot(self) -> Document;
}

impl FlattenDrawing for &Document {
    fn into_snapshot(self) -> Document {
        self.copy_for_painting()
    }
}

impl FlattenDrawing for Document {
    fn into_snapshot(self) -> Document {
        self
    }
}

/// [`flatten_image`] without waiting for the graphics card: the drawing is painted now and
/// [`Flattening::poll`] takes the result on a later turn, once the card has copied it
/// back. `keep`, an earlier flattening's read-back ([`Flattening::into_kept`]), lends its
/// staging texture when it fits. A drawing with no objects is copied on the processor at
/// once, as [`flatten_image`] does. Pass a live drawing by reference, or hand over
/// a [`Document::copy_for_painting`] snapshot by value to reuse it across turns.
pub fn start_flatten_image(
    r: &Renderer,
    base: &Bitmap,
    image: &Image,
    doc: impl FlattenDrawing,
    origin: Point,
    out: &Region,
    keep: Option<ReadBack>,
) -> Result<Flattening, WinError> {
    let bounds = bounds_of(out);
    let size = bounds.size();
    let (ready, reading) = if size.w == 0 || size.h == 0 {
        (Some(Bitmap::new(size)), None)
    } else if doc.borrow().picture_change() != PictureChange::Paint {
        (Some(copy_part(base, origin, bounds)), None)
    } else if needs_bands(size) {
        // Larger than one target can be: painted and read back band by band, one band a
        // turn, never all of it on this one ([`Bands`]).
        let bands = Bands::start(
            r,
            base.size,
            Some(image),
            doc.into_snapshot(),
            origin,
            bounds,
            BANDS,
        )?;
        return Ok(Flattening {
            ready: None,
            reading: None,
            bands: Some(Box::new(bands)),
            out: out.clone(),
        });
    } else {
        let target = paint_into(r, base.size, Some(image), doc.borrow(), origin, bounds)?;
        (None, Some(target.start_read_back(keep)?))
    };
    Ok(Flattening {
        ready,
        reading,
        bands: None,
        out: out.clone(),
    })
}

/// A flattened picture on its way ([`start_flatten_image`]).
pub struct Flattening {
    /// Made on the processor, not taken yet.
    ready: Option<Bitmap>,
    /// Coming back from the graphics card, premultiplied; kept once taken, for its staging
    /// texture.
    reading: Option<ReadBack>,
    /// Painted and read back band by band, a flattening larger than one target can be.
    bands: Option<Box<Bands<Document>>>,
    out: Region,
}

impl Flattening {
    /// The picture, as [`flatten_image`] makes it, once it is there, else `None` (ask again
    /// on a later turn). Never waits for the graphics card. Once it has given the picture,
    /// `None`.
    pub fn poll(&mut self) -> Result<Option<Bitmap>, WinError> {
        self.take(false)
    }

    /// [`Flattening::poll`], waiting for the graphics card when it is not done yet.
    pub fn wait(&mut self) -> Result<Option<Bitmap>, WinError> {
        self.take(true)
    }

    /// [`Flattening::poll`], waiting for the graphics card when it is not done yet, but only
    /// for the next band of a picture made in bands: a card that has gone reports it here,
    /// and one that is only slow holds the caller for one band, not for the rest of them.
    pub fn wait_next(&mut self) -> Result<Option<Bitmap>, WinError> {
        let Some(bands) = &mut self.bands else {
            return self.take(true);
        };
        if let Err(e) = bands.wait_for_one() {
            self.bands = None;
            return Err(e);
        }
        self.take(false)
    }

    /// How many bands have reached the copy thread, for a picture made in bands
    /// (0 for any other): while this grows, the flattening is making progress.
    pub fn arrived(&self) -> usize {
        self.bands.as_ref().map_or(0, |b| b.arrived)
    }

    /// From now on the graphics card gives no band back, for tests: as one that hangs, whose
    /// Map says so once Windows has reset it.
    #[cfg(feature = "test-support")]
    pub fn hang_for_tests(&mut self) {
        if let Some(bands) = &mut self.bands {
            bands.hangs = true;
        }
    }

    /// Has `wake` called (on the copy thread) once a large picture has been copied out of
    /// the graphics card's memory there ([`ReadBack::wake_with`]), so a window that waits
    /// for messages takes it at once.
    pub fn wake_with(&mut self, wake: snip_win::Wake) {
        if let Some(bands) = &mut self.bands {
            bands.wake = Some(wake);
        } else if let Some(rb) = &mut self.reading {
            rb.wake_with(wake);
        }
    }

    /// Whether the picture was made on the processor and is there already.
    pub fn is_ready(&self) -> bool {
        self.ready.is_some()
    }

    /// The read-back's staging texture, for the next [`start_flatten_image`]; a picture
    /// not taken yet never comes.
    pub fn into_kept(self) -> Option<ReadBack> {
        self.reading
    }

    fn take(&mut self, wait: bool) -> Result<Option<Bitmap>, WinError> {
        let mut flat = if let Some(b) = self.ready.take() {
            b
        } else if let Some(bands) = &mut self.bands {
            match bands.step(wait) {
                Ok(Some(b)) => {
                    self.bands = None;
                    b
                }
                Ok(None) => return Ok(None),
                Err(e) => {
                    self.bands = None;
                    return Err(e);
                }
            }
        } else if let Some(rb) = &mut self.reading {
            match rb.take(wait) {
                Ok(Some(b)) => b,
                Ok(None) => return Ok(None),
                Err(e) => {
                    self.reading = None;
                    return Err(e);
                }
            }
        } else {
            return Ok(None);
        };
        cut_to(&self.out, &mut flat);
        Ok(Some(flat))
    }
}

/// [`flatten_parts`] without waiting for the graphics card: paints the drawing over `parts`
/// now and returns a [`Flattening`] whose [`Flattening::poll`] takes the pixels once the GPU
/// copy finishes. Skips the intermediate joined off-screen target whenever `parts` has a
/// single monitor or `doc` contains no [`Object::Blur`].
pub fn start_flatten_parts(
    r: &Renderer,
    parts: &[(&Image, Point)],
    doc: &Document,
    out: &Region,
    keep: Option<ReadBack>,
) -> Result<Flattening, WinError> {
    let bounds = bounds_of(out);
    let size = bounds.size();
    let (ready, reading) = if size.w == 0 || size.h == 0 {
        (Some(Bitmap::new(size)), None)
    } else {
        let target = paint_parts_into(r, parts, doc, bounds)?;
        (None, Some(target.start_read_back(keep)?))
    };
    Ok(Flattening {
        ready,
        reading,
        bands: None,
        out: out.clone(),
    })
}

/// [`flatten`] of a picture the graphics card already holds as `parts`, each an image and
/// where its top-left pixel is in drawing coordinates, drawn opaque (the frozen monitors,
/// [`Renderer::texture_image`]). The parts are put together, painted over and read back on
/// the card once, so the picture makes no trip to the processor and back first. Pixels no
/// part covers are transparent: the pixels [`flatten`] gives for the picture the parts read
/// back as.
pub fn flatten_parts(
    r: &Renderer,
    parts: &[(&Image, Point)],
    doc: &Document,
    out: &Region,
) -> Result<Bitmap, WinError> {
    let bounds = bounds_of(out);
    let mut work = start_flatten_parts(r, parts, doc, out, None)?;
    Ok(work.wait()?.unwrap_or_else(|| Bitmap::new(bounds.size())))
}

/// Paints `parts` + `doc` into one off-screen target covering `bounds`. Only allocates an
/// intermediate `joined` target when multiple monitor textures must be stitched under a blur.
fn paint_parts_into(
    r: &Renderer,
    parts: &[(&Image, Point)],
    doc: &Document,
    bounds: Rect,
) -> Result<Target, WinError> {
    if let &[(image, origin)] = parts {
        return paint_into(r, image.size(), Some(image), doc, origin, bounds);
    }
    let has_blur = doc.objects().any(|(_, o)| matches!(o, Object::Blur(_)));
    if !has_blur {
        let mut target = r.offscreen(bounds.size())?;
        let mut p = target.begin()?;
        p.clear([0, 0, 0, 0]);
        for &(image, at) in parts {
            let s = image.size();
            let left = (at.x - bounds.left) as f32;
            let top = (at.y - bounds.top) as f32;
            p.bitmap(
                image,
                Rect {
                    left: 0,
                    top: 0,
                    right: s.w as i32,
                    bottom: s.h as i32,
                },
                RectF {
                    left,
                    top,
                    right: left + s.w as f32,
                    bottom: top + s.h as f32,
                },
            );
        }
        let view = ViewTransform {
            scale: 1.0,
            offset: PointF {
                x: -bounds.left as f32,
                y: -bounds.top as f32,
            },
        };
        paint_document(&mut p, None, doc, None, None, view);
        p.finish()?;
        return Ok(target);
    }
    let size = bounds.size();
    let mut joined = r.offscreen(size)?;
    let mut p = joined.begin()?;
    p.clear([0, 0, 0, 0]);
    for &(image, at) in parts {
        let s = image.size();
        let left = (at.x - bounds.left) as f32;
        let top = (at.y - bounds.top) as f32;
        p.bitmap(
            image,
            Rect {
                left: 0,
                top: 0,
                right: s.w as i32,
                bottom: s.h as i32,
            },
            RectF {
                left,
                top,
                right: left + s.w as f32,
                bottom: top + s.h as f32,
            },
        );
    }
    p.finish()?;
    let picture = joined.image();
    let origin = Point {
        x: bounds.left,
        y: bounds.top,
    };
    paint_into(r, size, Some(&picture), doc, origin, bounds)
}

fn bounds_of(out: &Region) -> Rect {
    match out {
        Region::Rect(rc) => *rc,
        Region::Path(path) => path.bounds(),
    }
}

/// Copy the source while the graphics card finishes its painting. Read
/// only the painted part back, without changing its transform or clip.
fn read_marked(target: &Target, base: &Bitmap, bounds: Rect, area: Rect) -> Option<Bitmap> {
    let patch = area.translate(-bounds.left, -bounds.top);
    let mut read = target.start_read_rect(patch, None).ok()?;
    let stride = bounds.width() as usize * 4;
    let mut flat = Bitmap::new(bounds.size());
    // SAFETY: this copies the borrowed source. The picture outlives all workers.
    if !unsafe {
        copy_rows_into(
            BandRows::Picture(base, bounds),
            &mut flat.bgra,
            stride,
            &|| false,
        )
    } {
        return None;
    }
    let at = patch.top as usize * stride + patch.left as usize * 4;
    let dst = flat.bgra.get_mut(at..)?;
    let rows = read.map_rows(true).ok()??;
    // SAFETY: all workers finish before the texture is unmapped below.
    let copied = unsafe { copy_rows_into(BandRows::Mapped(rows), dst, stride, &|| false) };
    read.unmap_rows();
    copied.then_some(flat)
}

fn flatten_with(
    r: &Renderer,
    base: &Bitmap,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    out: &Region,
) -> Result<Bitmap, WinError> {
    let bounds = bounds_of(out);
    let size = bounds.size();
    if size.w == 0 || size.h == 0 {
        return Ok(Bitmap::new(size));
    }
    let mut flat = if doc.picture_change() != PictureChange::Paint {
        copy_part(base, origin, bounds)
    } else {
        let made;
        let image = match image {
            Some(i) => Some(i),
            None if base.size.w > 0 && base.size.h > 0 => {
                made = r.image(base)?;
                Some(&made)
            }
            None => None,
        };
        if !needs_bands(size)
            && u64::from(size.w) * u64::from(size.h) >= 256 * 1024
            && let Some(image) = image
            && image.tiles.is_none()
            && image.size() == base.size
            && let Some(areas) = painted_areas(base, doc, origin, bounds, &[bounds])
            && let [area] = areas.as_slice()
            && !area.is_empty()
        {
            let target = paint_into(r, base.size, Some(image), doc, origin, bounds)?;
            match read_marked(&target, base, bounds, *area) {
                Some(flat) => flat,
                None => target.read_back()?,
            }
        } else {
            paint(r, base.size, image, doc, origin, bounds)?
        }
    };
    cut_to(out, &mut flat);
    Ok(flat)
}

/// With a [`Region::Path`], clears the pixels of `flat` (its bounds) outside the shape:
/// the runs outside are zeroed whole, with no mask the size of the picture made first and
/// no look at each pixel.
fn cut_to(out: &Region, flat: &mut Bitmap) {
    if let Region::Path(path) = out {
        path.clear_outside(&mut flat.bgra);
    }
}

/// The part of `base` under `bounds`, transparent where `base` does not reach.
fn copy_part(base: &Bitmap, origin: Point, bounds: Rect) -> Bitmap {
    let size = bounds.size();
    let base_rect = Rect {
        left: origin.x,
        top: origin.y,
        right: origin.x + base.size.w as i32,
        bottom: origin.y + base.size.h as i32,
    };
    if base_rect == bounds {
        return base.clone();
    }
    // A part wholly inside the picture (a crop) is copied row by row into a new buffer,
    // without first zeroing one the size of the part only to write over all of it.
    if base_rect.intersect(&bounds) == Some(bounds)
        && let Some(part) = base.crop(bounds.translate(-origin.x, -origin.y))
    {
        return part;
    }
    let mut out = Bitmap::new(size);
    let Some(common) = base_rect.intersect(&bounds) else {
        return out;
    };
    let row = common.width() as usize * 4;
    for y in common.top..common.bottom {
        let src = ((y - origin.y) as usize * base.size.w as usize
            + (common.left - origin.x) as usize)
            * 4;
        let dst = ((y - bounds.top) as usize * size.w as usize
            + (common.left - bounds.left) as usize)
            * 4;
        if let (Some(s), Some(d)) = (
            base.bgra.get(src..src + row),
            out.bgra.get_mut(dst..dst + row),
        ) {
            d.copy_from_slice(s);
        }
    }
    out
}

/// How a flattening larger than one target can be ([`needs_bands`]) is cut: into bands of
/// 4096 pixels (a quarter of the largest side keeps the target and each read-back small next
/// to the picture) along each side longer than [`crate::renderer::tiles::MAX_SIDE`].
const BANDS: (u32, u32) = (4096, crate::renderer::tiles::MAX_SIDE);

/// Whether a flattening of `size` is larger than one target (one bitmap of the graphics
/// card) can be, either way.
fn needs_bands(size: Size) -> bool {
    size.w > crate::renderer::tiles::MAX_SIDE || size.h > crate::renderer::tiles::MAX_SIDE
}

/// `image` (`base` pixels, its top-left at `origin`) with `doc` painted over it, cut to
/// `bounds`, keeping the premultiplied pixels the encoders expect.
fn paint(
    r: &Renderer,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    bounds: Rect,
) -> Result<Bitmap, WinError> {
    if needs_bands(bounds.size()) {
        return paint_in_bands(r, base, image, doc, origin, bounds, BANDS);
    }
    let target = paint_into(r, base, image, doc, origin, bounds)?;
    target.read_back()
}

/// [`paint`] of `bounds` in bands ([`Bands`]), waiting for each.
fn paint_in_bands(
    r: &Renderer,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    bounds: Rect,
    bands: (u32, u32),
) -> Result<Bitmap, WinError> {
    let mut work = Bands::start(r, base, image, doc, origin, bounds, bands)?;
    loop {
        if let Some(b) = work.step(true)? {
            return Ok(b);
        }
    }
}

/// Bands painted ahead of the one being copied out: the graphics card paints and copies one
/// while the copy thread takes the pixels of the one before.
const AHEAD: usize = 2;

/// A flattening of `bounds` painted in bands, `bands` being a band's side and the longest
/// side not cut ([`BANDS`]: only a side longer than one target can be is cut), each painted
/// as the part of one painting it is: the same transform moved by whole pixels, blurs
/// reading round their band as on the screen, which paints parts too. One target serves
/// every band.
///
/// [`Bands::step`] moves it on without waiting: it paints the next band and starts its read
/// back, and once a band's pixels are back, the copy thread copies them straight into the
/// picture while the card paints the next. The calling thread only paints
/// and maps, a band at a time, so a picture of any size never holds it for long.
///
/// A blocking save borrows its drawing. A job that continues on later turns
/// owns a snapshot, since the editor may change before the last band paints.
struct Bands<D> {
    // Declared first, so dropped first: the copy thread stops reading the mapped rows of
    // its band's read-back before that read-back is unmapped and dropped.
    copying: Option<BandCopy>,
    target: Target,
    image: Option<Image>,
    doc: D,
    base: Size,
    origin: Point,
    bounds: Rect,
    /// Every band, in drawing coordinates, in the order they are painted.
    parts: Vec<Rect>,
    /// The next band to paint.
    next: usize,
    /// For a tiled picture still in memory, the rectangle to read back per band.
    marks: Option<(Arc<Bitmap>, Vec<Rect>)>,
    /// Bands on their way, oldest first. A band outside the marks needs no read-back.
    flying: VecDeque<(Rect, Option<ReadBack>)>,
    /// Read-backs done with, lent to the next bands.
    spare: Vec<ReadBack>,
    /// The picture's pixels; lent to the copy thread while it copies a band.
    flat: Option<Vec<u8>>,
    /// Bands given to the copy thread.
    arrived: usize,
    /// Bands copied into `flat`.
    done: usize,
    /// Called on the copy thread when a band is copied.
    wake: Option<Wake>,
    /// See [`Flattening::hang_for_tests`].
    #[cfg(feature = "test-support")]
    hangs: bool,
}

/// A band's pixels being copied into the picture on the copy thread.
struct BandCopy {
    // Declared first, so dropped first: dropping the job stops and waits for it.
    job: CopyJob<Option<Vec<u8>>>,
    rb: Option<ReadBack>,
}

/// At 1:1 the unpainted part of each band matches the premultiplied source.
/// Keep the entire painting for text (glyph overhang), translated or extended
/// pictures and questionable bounds. Two pixels allow for smoothed edges.
fn painted_areas(
    base: &Bitmap,
    doc: &Document,
    origin: Point,
    bounds: Rect,
    parts: &[Rect],
) -> Option<Vec<Rect>> {
    if doc.spotlight().is_some() {
        return None;
    }
    if origin.x != 0
        || origin.y != 0
        || bounds.left < 0
        || bounds.top < 0
        || bounds.right as u32 > base.size.w
        || bounds.bottom as u32 > base.size.h
        || (base.size.w as usize)
            .checked_mul(base.size.h as usize)?
            .checked_mul(4)?
            != base.bgra.len()
    {
        return None;
    }
    // An empty area needs no read-back. If the marks reach more than
    // a quarter of a band, take it whole to avoid copying most of it twice.
    let mut marked = vec![Rect::default(); parts.len()];
    let objects = match doc.picture_change() {
        PictureChange::Original | PictureChange::Crop => return Some(marked),
        PictureChange::Paint => doc.objects(),
    };
    let pixels = |r: &Rect| u64::from(r.width()) * u64::from(r.height());
    let mut remaining = parts.len();
    for (_, object) in objects {
        if matches!(object, Object::Text(_)) {
            return None;
        }
        let b = snip_draw::bounds(object);
        if !b.top.is_finite()
            || !b.bottom.is_finite()
            || !b.left.is_finite()
            || !b.right.is_finite()
            || b.top > b.bottom
            || b.left > b.right
        {
            return None;
        }
        // Parts are in row order, also when the picture is cut into columns.
        let area = b.grow(2.0).whole_pixels();
        let first = parts.partition_point(|part| part.bottom <= area.top);
        for (part, paint) in parts[first..].iter().zip(&mut marked[first..]) {
            if part.top >= area.bottom {
                break;
            }
            if *paint != *part
                && let Some(overlap) = part.intersect(&area)
            {
                *paint = paint.union(&overlap);
                if pixels(paint) * 4 > pixels(part) {
                    *paint = *part;
                    remaining -= 1;
                    if remaining == 0 {
                        return None;
                    }
                }
            }
        }
    }
    Some(marked)
}

fn marked_bands(
    r: &Renderer,
    image: &Image,
    doc: &Document,
    origin: Point,
    bounds: Rect,
    parts: &[Rect],
) -> Option<(Arc<Bitmap>, Vec<Rect>)> {
    let source = image.tiles.as_ref()?.source()?;
    if !std::rc::Rc::ptr_eq(&r.dev(), &image.dev) {
        return None;
    }
    let marked = painted_areas(&source, doc, origin, bounds, parts)?;
    Some((source, marked))
}

/// The same cuts on every pass, including the short last row or column.
fn band_parts(bounds: Rect, bands: (u32, u32)) -> Vec<Rect> {
    let size = bounds.size();
    let (band, whole) = bands;
    let band = band.clamp(1, crate::renderer::tiles::MAX_SIDE);
    let cut = |len: u32| -> Vec<(u32, u32)> {
        if len <= whole {
            return vec![(0, len)];
        }
        (0..len.div_ceil(band))
            .map(|k| (k * band, ((k + 1) * band).min(len)))
            .collect()
    };
    let (cols, rows) = (cut(size.w), cut(size.h));
    let mut parts = Vec::with_capacity(cols.len() * rows.len());
    for &(y0, y1) in &rows {
        for &(x0, x1) in &cols {
            parts.push(Rect {
                left: bounds.left + x0 as i32,
                top: bounds.top + y0 as i32,
                right: bounds.left + x1 as i32,
                bottom: bounds.top + y1 as i32,
            });
        }
    }
    parts
}

/// For a save with few marks, return just the painted rows of the crop,
/// in picture coordinates. Each strip includes the full width of the crop.
/// The encoder can read every other row straight from `base`.
///
/// As in [`flatten_image`], `image` must hold the pixels of `base`. Use the
/// ordinary flattening on `None`, including if any band could not be read.
pub fn painted_rows(
    r: &Renderer,
    base: &Bitmap,
    image: &Image,
    doc: &Document,
    bounds: Rect,
) -> Option<Vec<(Rect, Bitmap)>> {
    collect_rows(r, base, image, doc, bounds, None)
}

/// For an automatic copy, take only rows that need no wait on the graphics
/// card. Leave a large amount of copying or painting to the usual read-back.
pub fn ready_rows(
    r: &Renderer,
    base: &Bitmap,
    image: &Image,
    doc: &Document,
    bounds: Rect,
) -> Option<Vec<(Rect, Bitmap)>> {
    // At most 2 MiB of row copies and black fills on the window thread.
    collect_rows(r, base, image, doc, bounds, Some(512 * 1024))
}

fn collect_rows(
    r: &Renderer,
    base: &Bitmap,
    image: &Image,
    doc: &Document,
    bounds: Rect,
    mut budget: Option<usize>,
) -> Option<Vec<(Rect, Bitmap)>> {
    let marked = row_areas(r, base, image, doc, bounds)?;
    let boxes = doc
        .objects()
        .map(|(_, object)| match object {
            Object::Redaction(r) => Some(r.rect.whole_pixels()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>();
    if budget.is_some() && boxes.is_none() {
        return None;
    }
    let mut rows = Vec::new();
    let mut surface = None;
    for (part, area) in marked {
        if let Some(boxes) = &boxes {
            let strip = Rect {
                top: area.top,
                bottom: area.bottom,
                ..part
            };
            rows.push((strip, redacted_strip(base, strip, boxes, &mut budget)?));
        } else {
            let (strip, mut read) = start_strip(r, image, doc, bounds, part, area, &mut surface)?;
            rows.push((strip, read.wait().ok()??));
        }
    }
    Some(rows)
}

/// At 1:1 the painter fills a redaction's whole pixels with opaque black.
/// Only a drawing made entirely of those boxes can skip the graphics pass.
fn redacted_strip(
    base: &Bitmap,
    strip: Rect,
    boxes: &[Rect],
    budget: &mut Option<usize>,
) -> Option<Bitmap> {
    let mut charge = |rect: Rect| -> Option<()> {
        if let Some(remaining) = budget.as_mut() {
            *remaining = remaining.checked_sub(rect.width() as usize * rect.height() as usize)?;
        }
        Some(())
    };
    charge(strip)?;
    let mut out = base.crop(strip)?;
    let width = strip.width() as usize;
    let pixels = out.bgra.as_chunks_mut::<4>().0;
    for area in boxes.iter().filter_map(|b| strip.intersect(b)) {
        charge(area)?;
        let left = (area.left - strip.left) as usize;
        let right = (area.right - strip.left) as usize;
        for y in area.top..area.bottom {
            let start = (y - strip.top) as usize * width;
            pixels[start + left..start + right].fill([0, 0, 0, 255]);
        }
    }
    Some(out)
}

/// Starts reading the marked rows of a large pin when a single band
/// covers the changes. The worker fits those rows and the original crop.
/// Use a normal flattening when there is no such band or a read fails.
pub fn start_painted_strip(
    r: &Renderer,
    base: &Bitmap,
    image: &Image,
    doc: &Document,
    bounds: Rect,
) -> Option<(Rect, Flattening)> {
    let mut marked = row_areas(r, base, image, doc, bounds)?;
    let (part, area) = marked.next()?;
    if marked.next().is_some() {
        return None;
    }
    let (strip, read) = start_strip(r, image, doc, bounds, part, area, &mut None)?;
    Some((
        strip,
        Flattening {
            ready: None,
            reading: Some(read),
            bands: None,
            out: Region::Rect(strip),
        },
    ))
}

fn row_areas(
    r: &Renderer,
    base: &Bitmap,
    image: &Image,
    doc: &Document,
    bounds: Rect,
) -> Option<impl Iterator<Item = (Rect, Rect)>> {
    let size = bounds.size();
    if bounds.top < 0
        || bounds.bottom as u32 > base.size.h
        || size.w == 0
        || size.w > crate::renderer::tiles::MAX_SIDE
        || size.h < 64
        || u64::from(size.w) * u64::from(size.h) < 256 * 1024
        || image.size() != base.size
        || !std::rc::Rc::ptr_eq(&r.dev(), &image.dev)
    {
        return None;
    }
    image.dev.check().ok()?;
    let origin = Point::default();
    let banded = needs_bands(size);
    let parts = if banded {
        band_parts(bounds, BANDS)
    } else {
        vec![bounds]
    };
    let areas = painted_areas(base, doc, origin, bounds, &parts)?;
    // A wide spread of marks is better served by the usual pipeline.
    if areas.iter().map(Rect::height).sum::<u32>() > size.h / 4 {
        return None;
    }
    Some(
        parts
            .into_iter()
            .zip(areas)
            .filter(|(_, area)| !area.is_empty()),
    )
}

fn start_strip(
    r: &Renderer,
    image: &Image,
    doc: &Document,
    bounds: Rect,
    part: Rect,
    area: Rect,
    surface: &mut Option<Target>,
) -> Option<(Rect, ReadBack)> {
    let target = match surface.as_mut() {
        Some(t) => t,
        None => surface.insert(r.offscreen(part.size()).ok()?),
    };
    // Changing the origin of the drawing to fit a smaller target can
    // change a smoothed edge by a byte. Only reduce the read-back.
    target.resize(part.size()).ok()?;
    let strip = Rect {
        top: area.top,
        bottom: area.bottom,
        ..part
    };
    // A blur may sample rows outside the area that changes.
    let small =
        if image.tiles.is_some() && !doc.objects().any(|(_, o)| matches!(o, Object::Blur(_))) {
            image.for_strip(part, strip)
        } else {
            None
        };
    let (source, at) = match &small {
        Some(part) => (
            part,
            Point {
                x: strip.left,
                y: strip.top,
            },
        ),
        None => (image, Point::default()),
    };
    paint_band(
        target,
        source.size(),
        Some(source),
        doc,
        at,
        part,
        needs_bands(bounds.size()).then_some(bounds),
    )
    .ok()?;
    let local = strip.translate(-part.left, -part.top);
    let read = target.start_read_rect(local, None).ok()?;
    Some((strip, read))
}

impl<D: std::borrow::Borrow<Document>> Bands<D> {
    /// Cuts `bounds` into bands and paints the first.
    fn start(
        r: &Renderer,
        base: Size,
        image: Option<&Image>,
        doc: D,
        origin: Point,
        bounds: Rect,
        bands: (u32, u32),
    ) -> Result<Self, WinError> {
        let size = bounds.size();
        let parts = band_parts(bounds, bands);
        let marks = image
            .filter(|i| i.size() == base)
            .and_then(|i| marked_bands(r, i, doc.borrow(), origin, bounds, &parts));
        // A mark near the end may need only the short last band. Use
        // the smallest target for device checks when no mark reaches the crop.
        let first = parts
            .iter()
            .enumerate()
            .find(|(i, _)| {
                marks
                    .as_ref()
                    .is_none_or(|(_, marked)| !marked[*i].is_empty())
            })
            .map_or(Size { w: 1, h: 1 }, |(_, part)| part.size());
        let target = r.offscreen(first)?;
        let mut work = Bands {
            copying: None,
            target,
            marks,
            image: image.cloned(),
            doc,
            base,
            origin,
            bounds,
            parts,
            next: 0,
            flying: VecDeque::new(),
            spare: Vec::new(),
            // Demand-zero pages: each is touched first by the copy that writes it.
            flat: Some(vec![0; size.w as usize * size.h as usize * 4]),
            arrived: 0,
            done: 0,
            wake: None,
            #[cfg(feature = "test-support")]
            hangs: false,
        };
        work.paint_next()?;
        Ok(work)
    }

    /// Paints the next band and starts its read-back.
    fn paint_next(&mut self) -> Result<(), WinError> {
        let Some(&part) = self.parts.get(self.next) else {
            return Ok(());
        };
        if let Some((_, marked)) = &self.marks
            && marked[self.next].is_empty()
        {
            self.flying.push_back((part, None));
            self.next += 1;
            return Ok(());
        }
        self.target.resize(part.size())?;
        paint_band(
            &mut self.target,
            self.base,
            self.image.as_ref(),
            self.doc.borrow(),
            self.origin,
            part,
            Some(self.bounds),
        )?;
        let keep = self.spare.pop();
        let rb = if let Some((_, marked)) = &mut self.marks
            && marked[self.next] != part
        {
            // Keep the transform, clip and blur backing of the full band.
            // Only the rectangle coming back to the processor changes.
            let rect = marked[self.next].translate(-part.left, -part.top);
            match self.target.start_read_rect(rect, keep) {
                Ok(rb) => rb,
                Err(_) => {
                    marked[self.next] = part;
                    self.target.start_read_back(None)?
                }
            }
        } else {
            self.target.start_read_back(keep)?
        };
        self.flying.push_back((part, Some(rb)));
        self.next += 1;
        Ok(())
    }

    /// Moves the flattening on: the picture once every band is in it, else `None` (ask
    /// again on a later turn). Never waits, unless `wait`, then only when nothing else can
    /// move. Paints at most one band a call that does not wait.
    fn step(&mut self, wait: bool) -> Result<Option<Bitmap>, WinError> {
        let mut painted = false;
        loop {
            let mut moved = false;
            // A band's copy into the picture ended.
            if let Some(c) = &mut self.copying {
                match c.job.try_take() {
                    Taken::Running => {}
                    Taken::Done(got) => {
                        self.band_copied(got)?;
                        moved = true;
                    }
                    Taken::Lost => self.band_copied(None)?,
                }
            }
            if self.done == self.parts.len() {
                let size = self.bounds.size();
                let bgra = self.flat.take().unwrap_or_default();
                return Ok(Some(Bitmap { size, bgra }));
            }
            // The card paints ahead while the copy thread copies.
            if self.next < self.parts.len()
                && self.flying.len() + usize::from(self.copying.is_some()) < AHEAD
                && (wait || !painted)
            {
                self.paint_next()?;
                painted = true;
                moved = true;
            }
            // The oldest band's pixels are back: the copy thread copies them in.
            if self.copying.is_none() && self.copy_front(false)? {
                moved = true;
            }
            if moved {
                continue;
            }
            if !wait {
                return Ok(None);
            }
            // Nothing else can move: wait for the copy, or else for the card.
            if let Some(BandCopy { job, rb }) = self.copying.take() {
                // The job has ended once `wait` returns: its read-back may be unmapped.
                let got = job.wait().flatten();
                self.copied(rb, got)?;
            } else if !self.copy_front(true)? {
                return Err(WinError::new("render: banded flattening stalled", 0));
            }
        }
    }

    /// Waits for the graphics card to give the oldest painted band back; not while the copy
    /// thread still copies the one before, which the card is not to blame for.
    fn wait_for_one(&mut self) -> Result<(), WinError> {
        if self.copying.is_none() {
            self.copy_front(true)?;
        }
        Ok(())
    }

    /// Hands the oldest painted band to the copy thread once its pixels are back (`wait`:
    /// waiting for the card); whether it did.
    fn copy_front(&mut self, wait: bool) -> Result<bool, WinError> {
        let Some((part, rb)) = self.flying.front_mut() else {
            return Ok(false);
        };
        let part = *part;
        #[cfg(feature = "test-support")]
        if self.hangs {
            return if wait {
                Err(crate::renderer::lost())
            } else {
                Ok(false)
            };
        }
        let patch = if let Some(rb) = rb {
            let Some(rows) = rb.map_rows(wait)? else {
                return Ok(false);
            };
            Some(rows)
        } else {
            self.target.dev.check()?;
            None
        };
        let (area, original) = match &self.marks {
            Some((picture, areas)) if areas[self.arrived] != part => {
                (areas[self.arrived], Some(Arc::clone(picture)))
            }
            _ => (part, None),
        };
        if patch.is_none() != area.is_empty() {
            return Err(WinError::new("render: missing painted pixels", 0));
        }
        self.arrived += 1;
        let Some((_, rb)) = self.flying.pop_front() else {
            return Ok(false);
        };
        let Some(mut flat) = self.flat.take() else {
            return Err(WinError::new(
                "render: banded flattening lost its picture",
                0,
            ));
        };
        let bounds = self.bounds;
        let stride = bounds.width() as usize * 4;
        let job = copy_off_thread(
            move |stop: &std::sync::atomic::AtomicBool| {
                let mut copy = |rows, rect: Rect| {
                    let at = (rect.top - bounds.top) as usize * stride
                        + (rect.left - bounds.left) as usize * 4;
                    let dst = flat.get_mut(at..).unwrap_or_default();
                    // SAFETY: `rb` stays mapped until the job ends. Taking its
                    // result or dropping the job finishes every read before
                    // the staging texture is unmapped.
                    unsafe {
                        copy_rows_into(rows, dst, stride, &|| {
                            stop.load(std::sync::atomic::Ordering::Acquire)
                        })
                    }
                };
                // Unmarked band, complete read-back, or original plus a
                // small patch. Both passes honour the same cancellation.
                let whole = original
                    .as_ref()
                    .is_none_or(|b| copy(BandRows::Picture(b, part), part))
                    && patch.is_none_or(|rows| copy(BandRows::Mapped(rows), area));
                whole.then_some(flat)
            },
            self.wake.clone(),
        );
        self.copying = Some(BandCopy { job, rb });
        Ok(true)
    }

    /// The band being copied, whose job has ended with `got`: the picture with the band in
    /// it (`None`: lost).
    fn band_copied(&mut self, got: Option<Vec<u8>>) -> Result<(), WinError> {
        match self.copying.take() {
            Some(BandCopy { job, rb }) => {
                drop(job);
                self.copied(rb, got)
            }
            None => Ok(()),
        }
    }

    /// A band's copy into the picture is over (its job ended) with `got`.
    fn copied(&mut self, rb: Option<ReadBack>, got: Option<Vec<u8>>) -> Result<(), WinError> {
        if let Some(mut rb) = rb {
            rb.unmap_rows();
            self.spare.push(rb);
        }
        let flat = got.ok_or(WinError::new("render: read-back copy", 0))?;
        self.flat = Some(flat);
        self.done += 1;
        Ok(())
    }
}

/// An off-screen target holding [`paint`]'s picture, premultiplied, not read back yet.
fn paint_into(
    r: &Renderer,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    bounds: Rect,
) -> Result<Target, WinError> {
    let mut target = r.offscreen(bounds.size())?;
    paint_band(&mut target, base, image, doc, origin, bounds, None)?;
    Ok(target)
}

/// A native foreground sample. Limit both the read-back and Spotlight's
/// working area. Ordinary filters keep their picture-space block origins.
pub fn sample_picture(
    r: &Renderer,
    image: &Image,
    doc: &Document,
    crop: Rect,
    area: Rect,
) -> Option<Bitmap> {
    if area.width() > 128 || area.height() > 128 || crop.intersect(&area) != Some(area) {
        return None;
    }
    let mut target = r.offscreen(area.size()).ok()?;
    paint_region(
        &mut target,
        image.size(),
        Some(image),
        doc,
        Point::default(),
        area,
        Extent::Sample(crop),
    )
    .ok()?;
    target.read_back().ok()
}

enum Extent {
    Whole,
    Band(Rect),
    Sample(Rect),
}

/// Paints [`paint`]'s picture of `bounds` into `target`, which has its size: all of it, or
/// (`band_of`) the part of the painting of `band_of` that `bounds` is.
fn paint_band(
    target: &mut Target,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    bounds: Rect,
    band_of: Option<Rect>,
) -> Result<(), WinError> {
    paint_region(
        target,
        base,
        image,
        doc,
        origin,
        bounds,
        band_of.map_or(Extent::Whole, Extent::Band),
    )
}

fn paint_region(
    target: &mut Target,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    bounds: Rect,
    extent: Extent,
) -> Result<(), WinError> {
    let mut p = target.begin()?;
    let crop = match extent {
        Extent::Whole => bounds,
        Extent::Band(whole) => {
            p.set_band_of(whole);
            whole
        }
        Extent::Sample(crop) => crop,
    };
    p.clear([0, 0, 0, 0]);
    if let Some(image) = image {
        let left = (origin.x - bounds.left) as f32;
        let top = (origin.y - bounds.top) as f32;
        if let Some(spot) = doc.spotlight() {
            let crop = if matches!(extent, Extent::Sample(_)) {
                // Keep the 64-pixel filter border and align its origin to
                // the same reduction grid as a full Spotlight tile.
                let halo = if spot.blur > 0 { 64 } else { 0 };
                Rect {
                    left: crop
                        .left
                        .max(crop.left + ((bounds.left - crop.left) / 16) * 16 - halo),
                    top: crop
                        .top
                        .max(crop.top + ((bounds.top - crop.top) / 16) * 16 - halo),
                    right: crop.right.min(bounds.right + halo),
                    bottom: crop.bottom.min(bounds.bottom + halo),
                }
            } else {
                crop
            };
            let mut layer = crate::SpotlightLayer::default();
            layer.prepare(&mut p, image, doc, crop, bounds, spot.dim, spot.blur, None);
            let holes: Vec<_> = spot
                .lights
                .iter()
                .map(|l| (RectF::from(l.rect), 1.))
                .collect();
            layer.paint(
                &mut p,
                image,
                bounds,
                bounds.translate(-bounds.left, -bounds.top).into(),
                &holes,
                1.,
            );
        } else {
            p.bitmap(
                image,
                Rect {
                    left: 0,
                    top: 0,
                    right: base.w as i32,
                    bottom: base.h as i32,
                },
                RectF {
                    left,
                    top,
                    right: left + base.w as f32,
                    bottom: top + base.h as f32,
                },
            );
        }
    }
    let view = ViewTransform {
        scale: 1.0,
        offset: PointF {
            x: -bounds.left as f32,
            y: -bounds.top as f32,
        },
    };
    let backing = image.map(|image| Backing { image, origin });
    let mut list = crate::paint_list(doc, None, None);
    if crop.left > origin.x
        || crop.top > origin.y
        || crop.right < origin.x.saturating_add(base.w as i32)
        || crop.bottom < origin.y.saturating_add(base.h as i32)
    {
        list = list.within(crop);
    }
    crate::paint_document_list(
        &mut p,
        backing.as_ref(),
        &list,
        view,
        matches!(extent, Extent::Sample(_)).then(|| bounds.into()),
        [245, 140, 38, 255],
        false,
        1.,
    );
    p.finish()
}

/// Paints what a capture of `out` (drawing coordinates) shows into `target`, a target the
/// size of `out`'s bounds (a pin's picture): `parts`, each an image and where its top-left
/// pixel is in drawing coordinates (the frozen monitors), with `doc`'s objects painted over
/// them, cut to `out`; pixels nothing covers are transparent. All of it on the graphics
/// card, so no pixel makes a trip to the processor: the pixels [`flatten_parts`] reads back.
/// The painting is shown by the target's next present.
pub fn paint_capture(
    r: &Renderer,
    target: &mut Target,
    parts: &[(&Image, Point)],
    doc: Option<&Document>,
    out: &Region,
) -> Result<(), WinError> {
    let bounds = bounds_of(out);
    // With a drawing, the flattening's own painting (blurs read what is under them), then
    // one copy of it; without, each part is copied straight in.
    let flat = match doc.filter(|d| d.picture_change() == PictureChange::Paint) {
        Some(doc) => Some(paint_parts_into(r, parts, doc, bounds)?),
        None => None,
    };
    let flat_image = flat.as_ref().map(Target::as_image);
    let placed: Vec<(&Image, Point)> = match &flat_image {
        Some(image) => vec![(
            image,
            Point {
                x: bounds.left,
                y: bounds.top,
            },
        )],
        None => parts.to_vec(),
    };
    let mut p = target.begin()?;
    p.clear([0, 0, 0, 0]);
    match out {
        Region::Path(path) => {
            let shape: Vec<PointF> = path
                .points()
                .iter()
                .map(|q| PointF {
                    x: (q.x - bounds.left) as f32,
                    y: (q.y - bounds.top) as f32,
                })
                .collect();
            p.clip_polygon(&shape, |p| copy_parts(p, &placed, bounds));
        }
        Region::Rect(_) => copy_parts(&mut p, &placed, bounds),
    }
    p.finish()
}

/// Copies the part of each image of `parts` (placed at its point) that falls in `bounds`,
/// pixel for pixel, into a painting whose origin is `bounds`' top-left corner.
fn copy_parts(p: &mut crate::Painter<'_>, parts: &[(&Image, Point)], bounds: Rect) {
    for &(image, at) in parts {
        let s = image.size();
        let placed = Rect {
            left: at.x,
            top: at.y,
            right: at.x + s.w as i32,
            bottom: at.y + s.h as i32,
        };
        let Some(part) = placed.intersect(&bounds) else {
            continue;
        };
        let src = part.translate(-at.x, -at.y);
        let dest = part.translate(-bounds.left, -bounds.top);
        p.bitmap(
            image,
            src,
            RectF {
                left: dest.left as f32,
                top: dest.top as f32,
                right: dest.right as f32,
                bottom: dest.bottom as f32,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture with a different colour in every pixel, so any shift shows.
    fn varied(size: Size) -> Bitmap {
        let mut b = Bitmap::new(size);
        for y in 0..size.h {
            for x in 0..size.w {
                let at = ((y * size.w + x) * 4) as usize;
                b.bgra[at..at + 4].copy_from_slice(&[
                    (x * 7 + y * 3) as u8,
                    (y * 5) as u8,
                    (x * 11) as u8,
                    255,
                ]);
            }
        }
        b
    }

    #[test]
    fn saved_and_undone_edits_choose_the_same_pixels_for_copies_rows_and_pins() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 640, h: 512 };
        let base = varied(size);
        let image = r.image(&base).unwrap();
        let mut doc = Document::new(size);
        let full = Rect {
            left: 0,
            top: 0,
            right: 640,
            bottom: 512,
        };
        let crop = Rect {
            left: 19,
            top: 11,
            right: 615,
            bottom: 480,
        };
        let check = |doc: &Document, bounds: Rect, marked: bool| {
            let out = Region::Rect(bounds);
            let origin = Point::default();
            let copy = flatten_image(&r, &base, &image, doc, origin, &out).unwrap();
            let snapshot = doc.copy_for_painting();
            let mut work =
                start_flatten_image(&r, &base, &image, &snapshot, origin, &out, None).unwrap();
            assert_eq!(work.wait().unwrap().unwrap(), copy);
            let mut pin = r.offscreen(bounds.size()).unwrap();
            paint_capture(&r, &mut pin, &[(&image, origin)], Some(&snapshot), &out).unwrap();
            assert_eq!(pin.read_back().unwrap(), copy);
            let rows = painted_rows(&r, &base, &image, &snapshot, bounds).unwrap();
            if marked {
                assert_eq!(
                    copy.pixel(40 - bounds.left as u32, 40 - bounds.top as u32),
                    Some([0, 0, 0, 255])
                );
                assert_eq!(rows.len(), 1);
                let (strip, pixels) = &rows[0];
                assert_eq!(
                    &copy
                        .crop(strip.translate(-bounds.left, -bounds.top))
                        .unwrap(),
                    pixels
                );
            } else {
                assert_eq!(copy, base.crop(bounds).unwrap());
                assert!(rows.is_empty());
            }
        };
        check(&doc, full, false);
        assert!(doc.set_crop(Some(crop)));
        doc.mark_saved();
        check(&doc, crop, false);
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 30.,
                top: 30.,
                right: 60.,
                bottom: 50.,
            },
        }));
        doc.mark_saved();
        check(&doc, crop, true);
        assert!(doc.undo());
        check(&doc, crop, false);
        assert!(doc.undo());
        check(&doc, full, false);
    }

    #[test]
    fn saving_a_mark_out_of_view_leaves_the_other_tiles_unmade() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 97, h: 22_003 };
        let base = Arc::new(varied(size));
        let crop = Rect {
            left: 4,
            top: 24,
            right: 88,
            bottom: 21_980,
        };
        let image = r.image_of(&base).unwrap();
        let tiles = image.tiles.as_ref().unwrap();
        let first = tiles.bitmap(&image.dev, 0, 0).unwrap();
        let mut doc = Document::new(size);
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 16.5,
                top: 21_871.5,
                right: 71.,
                bottom: 21_956.75,
            },
        }));
        let rows = painted_rows(&r, &base, &image, &doc, crop).unwrap();
        assert_eq!(tiles.made(), 1);
        assert!(first == tiles.bitmap(&image.dev, 0, 0).unwrap());
        assert_eq!(rows.len(), 1);
        let (strip, pixels) = &rows[0];
        let full = bands_one_at_a_time(&r, size, Some(&image), &doc, crop, BANDS.0);
        let expected = full.crop(strip.translate(-crop.left, -crop.top)).unwrap();
        assert_eq!(pixels, &expected);
        assert!(tiles.made() > 1);
        assert_eq!(painted_rows(&r, &base, &image, &doc, crop).unwrap(), rows);
    }

    #[test]
    fn fitting_a_single_pin_strip_matches_drawing_the_complete_crop() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 109, h: 21_511 };
        let base = Arc::new(varied(size));
        let crop = Rect {
            left: 7,
            top: 203,
            right: 94,
            bottom: 20_919,
        };
        let image = r.image_of(&base).unwrap();
        let mut doc = Document::new(size);
        let mark = |top| {
            Object::Redaction(snip_draw::Redaction {
                rect: RectF {
                    left: 21.25,
                    top,
                    right: 61.5,
                    bottom: top + 81.75,
                },
            })
        };
        doc.add(mark(650.25));
        let (strip, mut read) = start_painted_strip(&r, &base, &image, &doc, crop).unwrap();
        let rows = read.wait().unwrap().unwrap();
        assert_eq!(rows.size, strip.size());
        assert!(strip.height() < crop.height() / 4);
        assert!(read.poll().unwrap().is_none());
        let painted = bands_one_at_a_time(&r, size, Some(&image), &doc, crop, BANDS.0);
        let max = Size {
            w: 16_384,
            h: 16_384,
        };
        let actual = crate::thumbnail_with_strip(&base, crop, Some((strip, &rows)), max);
        assert!(actual == crate::thumbnail(&painted, max));
        doc.add(mark(18_530.5));
        assert!(start_painted_strip(&r, &base, &image, &doc, crop).is_none());
    }

    #[test]
    fn solid_redactions_use_whole_source_pixels_without_a_read_back() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        for size in [Size { w: 817, h: 613 }, Size { w: 141, h: 17_129 }] {
            let mut base = varied(size);
            for p in base.bgra.as_chunks_mut::<4>().0.iter_mut().step_by(5) {
                for c in p {
                    *c /= 2;
                }
            }
            let base = Arc::new(base);
            let image = r.image_of(&base).unwrap();
            let crop = Rect {
                left: 7,
                top: 9,
                right: size.w as i32 - 11,
                bottom: size.h as i32 - 8,
            };
            let mut doc = Document::new(size);
            assert!(doc.set_crop(Some(crop)));
            let cut = (crop.top
                + if needs_bands(size) {
                    BANDS.0 as i32
                } else {
                    41
                }) as f32;
            for (left, top, right, bottom) in [
                (-2.5, cut - 4.5, 41.25, cut + 10.25),
                (30., cut - 13.25, 59.5, cut + 7.),
                (87.75, cut, size.w as f32, cut + 19.5),
            ] {
                doc.add(Object::Redaction(snip_draw::Redaction {
                    rect: RectF {
                        left,
                        top,
                        right,
                        bottom,
                    },
                }));
            }
            let before = r.copies().1;
            let strips = painted_rows(&r, &base, &image, &doc, crop).unwrap();
            assert_eq!(ready_rows(&r, &base, &image, &doc, crop).unwrap(), strips);
            let reads = r.copies().1 - before;
            let mut actual = base.crop(crop).unwrap();
            for (area, rows) in strips {
                let start = (area.top - crop.top) as usize * crop.width() as usize * 4;
                actual.bgra[start..start + rows.bgra.len()].copy_from_slice(&rows.bgra);
            }
            let expected = bands_one_at_a_time(&r, size, Some(&image), &doc, crop, BANDS.0);
            assert_eq!(actual, expected);
            assert_eq!(reads, 0, "black boxes needed a graphics read-back");
        }
    }

    #[test]
    fn overlapping_boxes_count_each_fill_against_the_automatic_copy_limit() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 1024, h: 800 };
        let base = Arc::new(varied(size));
        let image = r.image_of(&base).unwrap();
        let crop = Rect {
            left: 0,
            top: 0,
            right: 1024,
            bottom: 800,
        };
        let mut doc = Document::new(size);
        let before = r.copies().1;
        for i in 0..8 {
            doc.add(Object::Redaction(snip_draw::Redaction {
                rect: RectF {
                    left: 1.0,
                    top: 50.0,
                    right: 1000.0,
                    bottom: 150.0,
                },
            }));
            if i == 0 {
                assert!(ready_rows(&r, &base, &image, &doc, crop).is_some());
            }
        }
        assert!(ready_rows(&r, &base, &image, &doc, crop).is_none());
        assert!(painted_rows(&r, &base, &image, &doc, crop).is_some());
        assert_eq!(r.copies().1, before);
    }

    #[test]
    fn saving_only_the_painted_rows_matches_a_full_cropped_drawing() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 109, h: 21_511 };
        let base = Arc::new(varied(size));
        let crop = Rect {
            left: 7,
            top: 203,
            right: 94,
            bottom: 20919,
        };
        let image = r.image_of(&base).unwrap();
        let mut doc = Document::new(size);
        assert!(
            painted_rows(&r, &base, &image, &doc, crop)
                .unwrap()
                .is_empty()
        );
        let invalid = Rect {
            top: i32::MIN,
            bottom: i32::MAX,
            ..crop
        };
        assert!(painted_rows(&r, &base, &image, &doc, invalid).is_none());
        let cut = (crop.top + BANDS.0 as i32) as f32;
        let rect = RectF {
            left: 33.5,
            top: cut - 7.,
            right: 63.,
            bottom: cut + 18.,
        };
        doc.add(Object::Redaction(snip_draw::Redaction { rect }));
        doc.add(Object::Blur(snip_draw::Blur {
            rect: RectF {
                top: 20_831.,
                bottom: 20_933.,
                ..rect
            },
            look: snip_draw::BlurLook::Blur,
            strength: 4,
        }));
        let rows = painted_rows(&r, &base, &image, &doc, crop).unwrap();
        assert_eq!(rows.len(), 3);
        let mut actual = base.crop(crop).unwrap();
        let mut next = crop.top;
        for (area, pixels) in rows {
            assert!(next <= area.top);
            assert_eq!(area.left, crop.left);
            assert_eq!(area.right, crop.right);
            assert_eq!(area.size(), pixels.size);
            let start = (area.top - crop.top) as usize * crop.width() as usize * 4;
            actual.bgra[start..start + pixels.bgra.len()].copy_from_slice(&pixels.bgra);
            next = area.bottom;
        }
        let expected = bands_one_at_a_time(&r, size, Some(&image), &doc, crop, BANDS.0);
        assert_eq!(actual, expected);
        doc.add(Object::Text(snip_draw::TextBox {
            rect,
            text: "test".into(),
            ..Default::default()
        }));
        assert!(painted_rows(&r, &base, &image, &doc, crop).is_none());
    }

    #[test]
    fn small_edits_on_a_translucent_crop_keep_the_whole_paintings_pixels() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 1000, h: 800 };
        let mut base = varied(size);
        for p in base.bgra.as_chunks_mut::<4>().0.iter_mut().step_by(7) {
            for c in p {
                *c /= 2;
            }
        }
        let image = r.image(&base).unwrap();
        let mut doc = Document::new(size);
        doc.add(Object::Shape(snip_draw::Shape {
            kind: snip_draw::ShapeKind::Arrow,
            a: PointF { x: 57.5, y: 91.25 },
            b: PointF {
                x: 115.7,
                y: 178.25,
            },
            outline: snip_draw::Color {
                r: 17,
                g: 94,
                b: 13,
                a: 175,
            },
            width: 9.5,
            fill: None,
            angle: 0.,
        }));
        let rect = RectF {
            left: 87.25,
            top: 142.5,
            right: 201.5,
            bottom: 189.75,
        };
        doc.add(Object::Blur(snip_draw::Blur {
            rect,
            look: snip_draw::BlurLook::Blur,
            strength: 7,
        }));
        let crop = Rect {
            left: 61,
            top: 73,
            right: 850,
            bottom: 699,
        };
        let origin = Point::default();
        let target = paint_into(&r, size, Some(&image), &doc, origin, crop).unwrap();
        let expected = target.read_back().unwrap();
        let areas = painted_areas(&base, &doc, origin, crop, &[crop]).unwrap();
        assert_ne!(areas[0], crop);
        assert_eq!(
            read_marked(&target, &base, crop, areas[0]).unwrap(),
            expected
        );
        assert_eq!(
            flatten_image(&r, &base, &image, &doc, origin, &Region::Rect(crop)).unwrap(),
            expected
        );
        assert!(painted_areas(&base, &doc, Point { x: 1, y: 0 }, crop, &[crop]).is_none());
        doc.add(Object::Text(snip_draw::TextBox {
            rect,
            text: "Overhang".into(),
            ..Default::default()
        }));
        assert!(painted_areas(&base, &doc, origin, crop, &[crop]).is_none());
    }

    #[test]
    fn reading_part_of_a_painting_keeps_its_offset_and_checks_every_edge() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 97, h: 71 };
        let base = varied(size);
        let image = r.image(&base).unwrap();
        let whole = Rect {
            left: 0,
            top: 0,
            right: 97,
            bottom: 71,
        };
        let target = paint_into(
            &r,
            size,
            Some(&image),
            &Document::new(size),
            Point::default(),
            whole,
        )
        .unwrap();
        let part = Rect {
            left: 11,
            top: 17,
            right: 34,
            bottom: 35,
        };
        let mut read = target.start_read_rect(part, None).unwrap();
        assert_eq!(read.wait().unwrap().unwrap(), base.crop(part).unwrap());
        let next = part.translate(63, 36);
        let mut read = target.start_read_rect(next, Some(read)).unwrap();
        assert_eq!(read.wait().unwrap().unwrap(), base.crop(next).unwrap());
        for bad in [
            Rect { left: -1, ..part },
            Rect { top: -1, ..part },
            Rect { right: 98, ..part },
            Rect { bottom: 72, ..part },
            Rect {
                right: part.left,
                ..part
            },
            Rect {
                top: part.bottom,
                ..part
            },
        ] {
            assert!(target.start_read_rect(bad, None).is_err(), "{bad:?}");
        }
        assert_eq!(target.read_back().unwrap(), base);
    }

    #[test]
    fn a_tall_crop_copies_unmarked_bands_and_paints_both_sides_of_a_cut() {
        use snip_draw::{Blur, BlurLook, Redaction};
        let size = Size { w: 69, h: 22_000 };
        let mut picture = varied(size);
        for (i, p) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let a = i as u8;
            *p = [p[0].min(a), p[1].min(a), p[2].min(a), a];
        }
        let picture = Arc::new(picture);
        let crop = Rect {
            left: 2,
            top: 37,
            right: 65,
            bottom: 21_900,
        };
        let mut doc = Document::new(size);
        doc.set_crop(Some(crop));
        let cut = (crop.top + 2 * BANDS.0 as i32) as f32;
        doc.add(Object::Redaction(Redaction {
            rect: RectF {
                left: 2.5,
                top: cut - 0.1,
                right: 24.5,
                bottom: cut + 0.1,
            },
        }));
        doc.add(Object::Blur(Blur {
            rect: RectF {
                left: 34.0,
                top: cut - 14.5,
                right: 62.0,
                bottom: cut - 0.5,
            },
            look: BlurLook::Blur,
            strength: 5,
        }));
        for backend in [crate::Backend::Hardware, crate::Backend::Software] {
            let r = Renderer::new(backend).unwrap();
            let eager = r.image(&picture).unwrap();
            let expected = bands_one_at_a_time(&r, size, Some(&eager), &doc, crop, BANDS.0);
            let lazy = r.image_of(&picture).unwrap();
            let mut f = start_flatten_image(
                &r,
                &picture,
                &lazy,
                &doc,
                Point { x: 0, y: 0 },
                &Region::Rect(crop),
                None,
            )
            .unwrap();
            assert_eq!(lazy.tiles_made(), 0, "the first band is untouched");
            let _ = f.poll().unwrap();
            let got = f.wait().unwrap().unwrap();
            assert!(lazy.tiles_made() > 0 && lazy.tiles_made() < eager.tiles_made());
            assert_eq!(got.size, expected.size);
            assert!(got.bgra == expected.bgra, "{backend:?}");
            if r.backend() == crate::Backend::Software {
                break;
            }
        }
    }

    #[test]
    fn a_tall_picture_reads_only_the_painted_patch_inside_a_cropped_band() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 103, h: 21_000 };
        let picture = Arc::new(varied(size));
        let image = r.image_of(&picture).unwrap();
        let mut doc = Document::new(size);
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 22.,
                top: 113.,
                right: 48.,
                bottom: 164.,
            },
        }));
        let crop = Rect {
            left: 3,
            top: 7,
            right: 88,
            bottom: 20_319,
        };
        let origin = Point::default();
        let expected = bands_one_at_a_time(&r, size, Some(&image), &doc, crop, BANDS.0);
        let mut work = Bands::start(&r, size, Some(&image), &doc, origin, crop, BANDS).unwrap();
        let mut first = work.flying.pop_front().unwrap().1.unwrap();
        // The redaction and a two-pixel margin, relative to the crop.
        let patch = Rect {
            left: 17,
            top: 104,
            right: 47,
            bottom: 159,
        };
        assert_eq!(
            first.wait().unwrap().unwrap(),
            expected.crop(patch).unwrap()
        );
        let got = flatten_image(&r, &picture, &image, &doc, origin, &Region::Rect(crop)).unwrap();
        assert_eq!(got, expected);
    }

    #[test]
    fn only_bands_reached_by_distant_marks_are_read_back() {
        use snip_draw::Redaction;

        for backend in [crate::Backend::Hardware, crate::Backend::Software] {
            let r = Renderer::new(backend).unwrap();
            for size in [Size { w: 69, h: 22_000 }, Size { w: 22_000, h: 69 }] {
                let mut picture = varied(size);
                for (i, p) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let a = i as u8;
                    *p = [p[0].min(a), p[1].min(a), p[2].min(a), a];
                }
                let picture = Arc::new(picture);
                let mut doc = Document::new(size);
                let bounds = Rect {
                    left: 3,
                    top: 5,
                    right: size.w as i32 - 4,
                    bottom: size.h as i32 - 8,
                };
                for (x, y) in [
                    (7., 8.),
                    (bounds.right as f32 - 21., bounds.bottom as f32 - 21.),
                ] {
                    doc.add(Object::Redaction(Redaction {
                        rect: RectF {
                            left: x,
                            top: y,
                            right: x + 17.,
                            bottom: y + 17.,
                        },
                    }));
                }
                let origin = Point { x: 0, y: 0 };
                let out = Region::Rect(bounds);
                let all = r.image(&picture).unwrap();
                let expected = flatten_image(&r, &picture, &all, &doc, origin, &out).unwrap();
                let lazy = r.image_of(&picture).unwrap();
                let before = r.copies().1;
                let got = flatten_image(&r, &picture, &lazy, &doc, origin, &out).unwrap();
                assert!(got == expected, "{backend:?} {size:?}");
                assert_eq!(r.copies().1 - before, 2, "{backend:?} {size:?}");
            }
            if r.backend() == crate::Backend::Software {
                break;
            }
        }
    }

    #[test]
    fn fully_viewed_tiles_can_still_use_the_editors_picture_without_owning_it() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 22_000, h: 69 };
        let picture = Arc::new(varied(size));
        let image = r.image_of(&picture).unwrap();
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 22_000,
            bottom: 69,
        };
        let mut t = r.offscreen(Size { w: 2_200, h: 69 }).unwrap();
        let mut p = t.begin().unwrap();
        p.bitmap(
            &image,
            bounds,
            RectF {
                left: 0.,
                top: 0.,
                right: 2_200.,
                bottom: 69.,
            },
        );
        p.finish().unwrap();
        assert_eq!(Arc::strong_count(&picture), 1, "all tiles have been made");

        let mut doc = Document::new(size);
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 33.,
                top: 4.,
                right: 48.,
                bottom: 18.,
            },
        }));
        let original = Point { x: 0, y: 0 };
        let out = Region::Rect(bounds);
        let before = r.copies().1;
        let got = flatten_image(&r, &picture, &image, &doc, original, &out).unwrap();
        let reads = r.copies().1 - before;
        let eager = r.image(&picture).unwrap();
        let expected = flatten_image(&r, &picture, &eager, &doc, original, &out).unwrap();
        assert!(got == expected);
        assert_eq!(reads, 1, "reading untouched tiles after zooming out");

        let weak = Arc::downgrade(&picture);
        drop(picture);
        assert!(weak.upgrade().is_none());
        assert!(image.tiles.as_ref().unwrap().source().is_none());
    }

    #[test]
    fn blocking_output_borrows_the_drawing_while_queued_output_keeps_its_snapshot() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 12, h: 20_000 };
        let picture = Arc::new(varied(size));
        let image = r.image_of(&picture).unwrap();
        let mut doc = Document::new(size);
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 3.,
                top: 19_960.,
                right: 9.,
                bottom: 19_987.,
            },
        }));
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 12,
            bottom: 20_000,
        };
        let origin = Point { x: 0, y: 0 };
        let mut saving = Bands::start(&r, size, Some(&image), &doc, origin, bounds, BANDS).unwrap();
        assert_eq!(
            saving.target.size(),
            Size {
                w: 12,
                h: 20_000 % BANDS.0
            },
            "only the short last band needs a target"
        );
        assert!(std::ptr::eq(
            saving.doc.objects().next().unwrap().1,
            doc.objects().next().unwrap().1
        ));
        let expected = saving.step(true).unwrap().unwrap();
        drop(saving);

        let crop = Rect {
            bottom: 18_000,
            ..bounds
        };
        let mut cropped = Bands::start(&r, size, Some(&image), &doc, origin, crop, BANDS).unwrap();
        assert_eq!(cropped.target.size(), Size { w: 1, h: 1 });
        assert!(cropped.step(true).unwrap().unwrap() == picture.crop(crop).unwrap());
        drop(cropped);

        let snapshot = doc.copy_for_painting();
        let mark = std::ptr::from_ref(snapshot.objects().next().unwrap().1);
        let mut pin = start_flatten_image(
            &r,
            &picture,
            &image,
            snapshot,
            origin,
            &Region::Rect(bounds),
            None,
        )
        .unwrap();
        let handed_over = &pin.bands.as_ref().unwrap().doc;
        assert!(std::ptr::eq(handed_over.objects().next().unwrap().1, mark));

        let mut queued = start_flatten_image(
            &r,
            &picture,
            &image,
            &doc,
            origin,
            &Region::Rect(bounds),
            None,
        )
        .unwrap();
        assert!(doc.undo());
        assert!(doc.objects().next().is_none());
        assert!(queued.wait().unwrap().unwrap() == expected);
        assert!(pin.wait().unwrap().unwrap() == expected);
    }

    #[test]
    fn unmarked_bands_release_the_picture_on_cancel_and_fail_on_device_loss() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 12, h: 20_000 };
        let picture = Arc::new(varied(size));
        let image = r.image_of(&picture).unwrap();
        let owners = Arc::strong_count(&picture);
        let mut doc = Document::new(size);
        doc.add(Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 0.,
                top: 19_500.,
                right: 12.,
                bottom: 20_000.,
            },
        }));
        let start = || {
            start_flatten_image(
                &r,
                &picture,
                &image,
                &doc,
                Point { x: 0, y: 0 },
                &Region::Rect(Rect {
                    left: 0,
                    top: 0,
                    right: 12,
                    bottom: 20_000,
                }),
                None,
            )
            .unwrap()
        };
        let mut cancelled = start();
        assert!(cancelled.poll().unwrap().is_none());
        drop(cancelled);
        // A cancelled job still in the queue drops its inputs when its turn arrives.
        assert_eq!(copy_off_thread(|_| (), None).wait(), Some(()));
        assert_eq!(Arc::strong_count(&picture), owners);
        assert_eq!(r.staging_textures(), 0);
        let mut lost = start();
        r.simulate_device_lost();
        assert!(lost.wait().is_err());
        assert_eq!(Arc::strong_count(&picture), owners);
    }

    fn painted_in_bands(look: snip_draw::BlurLook, strength: u8) -> (u8, usize) {
        use snip_draw::{Blur, Color, Object, Shape, ShapeKind};
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 300, h: 700 };
        let base = varied(size);
        let image = r.image(&base).unwrap();
        let mut doc = Document::new(size);
        // Across the band edges at 256 and 512, both ways.
        doc.add(Object::Blur(Blur {
            rect: RectF {
                left: 20.5,
                top: 200.0,
                right: 280.0,
                bottom: 300.5,
            },
            look,
            strength,
        }));
        doc.add(Object::Shape(Shape {
            kind: ShapeKind::Arrow,
            a: PointF { x: 30.0, y: 230.0 },
            b: PointF { x: 270.0, y: 540.0 },
            outline: Color {
                r: 255,
                g: 0,
                b: 0,
                a: 255,
            },
            width: 6.0,
            fill: None,
            angle: 0.0,
        }));
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 300,
            bottom: 700,
        };
        let one = paint(&r, size, Some(&image), &doc, Point { x: 0, y: 0 }, bounds).unwrap();
        let banded = paint_in_bands(
            &r,
            size,
            Some(&image),
            &doc,
            Point { x: 0, y: 0 },
            bounds,
            (256, 256),
        )
        .unwrap();
        assert_eq!(banded.size, one.size);
        banded
            .bgra
            .iter()
            .zip(&one.bgra)
            .enumerate()
            .map(|(i, (a, b))| (a.abs_diff(*b), i / 4))
            .max()
            .unwrap()
    }

    /// The flattening in bands as it was before [`Bands`]: each band painted and read back
    /// at once, then copied into the picture.
    fn bands_one_at_a_time(
        r: &Renderer,
        base: Size,
        image: Option<&Image>,
        doc: &Document,
        bounds: Rect,
        band: u32,
    ) -> Bitmap {
        let size = bounds.size();
        let mut flat = Bitmap::new(size);
        let mut target = r.offscreen(Size { w: size.w, h: band }).unwrap();
        let stride = size.w as usize * 4;
        for y0 in (0..size.h).step_by(band as usize) {
            let y1 = (y0 + band).min(size.h);
            let part = Rect {
                left: bounds.left,
                top: bounds.top + y0 as i32,
                right: bounds.right,
                bottom: bounds.top + y1 as i32,
            };
            target.resize(part.size()).unwrap();
            let origin = Point { x: 0, y: 0 };
            paint_band(&mut target, base, image, doc, origin, part, Some(bounds)).unwrap();
            let got = target.read_back().unwrap();
            let at = y0 as usize * stride;
            flat.bgra[at..at + got.bgra.len()].copy_from_slice(&got.bgra);
        }
        flat
    }

    #[test]
    fn bands_moved_on_turn_by_turn_give_exactly_the_pixels_of_bands_read_back_at_once() {
        use snip_draw::{Blur, Color, Object, Shape, ShapeKind};
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 300, h: 700 };
        let base = varied(size);
        let image = r.image(&base).unwrap();
        let mut doc = Document::new(size);
        doc.add(Object::Blur(Blur {
            rect: RectF {
                left: 20.5,
                top: 200.0,
                right: 280.0,
                bottom: 300.5,
            },
            look: snip_draw::BlurLook::Blur,
            strength: 6,
        }));
        doc.add(Object::Shape(Shape {
            kind: ShapeKind::Arrow,
            a: PointF { x: 30.0, y: 230.0 },
            b: PointF { x: 270.0, y: 540.0 },
            outline: Color {
                r: 255,
                g: 0,
                b: 0,
                a: 128,
            },
            width: 6.0,
            fill: None,
            angle: 0.0,
        }));
        // Partly transparent pixels at the bottom: the picture stops at row 650.
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 300,
            bottom: 700,
        };
        let short = Size { w: 300, h: 650 };
        let at_once = bands_one_at_a_time(&r, short, Some(&image), &doc, bounds, 128);
        let origin = Point { x: 0, y: 0 };
        let mut work =
            Bands::start(&r, short, Some(&image), &doc, origin, bounds, (128, 300)).unwrap();
        let mut turns = 0;
        let turned = loop {
            if let Some(b) = work.step(false).unwrap() {
                break b;
            }
            turns += 1;
            assert!(turns < 100_000, "never came");
            std::thread::sleep(std::time::Duration::from_micros(200));
        };
        // 6 bands, one painted a turn at most.
        assert!(turns >= 5, "came in {turns} turns");
        assert!(turned == at_once, "turn by turn");
        let waited =
            paint_in_bands(&r, short, Some(&image), &doc, origin, bounds, (128, 300)).unwrap();
        assert!(waited == at_once, "waiting");
        // Cut both ways, with no blur (whose input a band changes): the pixels of one pass,
        // each band's rows placed a whole row of the picture apart.
        let mut plain = Document::new(size);
        if let Some((_, arrow)) = doc.objects().nth(1) {
            plain.add(arrow.clone());
        }
        let one = paint(&r, short, Some(&image), &plain, origin, bounds).unwrap();
        let mut work =
            Bands::start(&r, short, Some(&image), &plain, origin, bounds, (128, 128)).unwrap();
        let both = loop {
            if let Some(b) = work.step(false).unwrap() {
                break b;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        };
        assert!(both == one, "cut both ways");
    }

    #[test]
    fn a_flattening_in_bands_gives_the_pixels_of_one_pass() {
        for (look, strength) in [
            (snip_draw::BlurLook::Blur, 6),
            (snip_draw::BlurLook::Blur, 10),
            (snip_draw::BlurLook::Pixelate, 3),
        ] {
            // Exact but at a blurred box's feathered edge, whose opacity gradient Direct2D
            // works out a level or so otherwise at another place on the target.
            let (diff, at) = painted_in_bands(look, strength);
            assert!(diff <= 3, "{look:?} {strength}: {diff} at pixel {at}");
        }
    }

    #[test]
    fn copy_part_gives_each_pixel_of_the_part_and_clear_ones_past_the_picture() {
        // A 7 x 5 picture placed at (3, -2), each pixel its own value.
        let size = Size { w: 7, h: 5 };
        let bgra = (0..size.w * size.h * 4).map(|i| (i % 251) as u8).collect();
        let base = Bitmap { size, bgra };
        let origin = Point { x: 3, y: -2 };
        let pixel = |x: i32, y: i32| {
            let (bx, by) = (x - origin.x, y - origin.y);
            if bx < 0 || by < 0 || bx >= size.w as i32 || by >= size.h as i32 {
                return [0; 4];
            }
            base.pixel(bx as u32, by as u32).unwrap()
        };
        let parts = [
            Rect {
                left: 4,
                top: -1,
                right: 8,
                bottom: 2,
            }, // inside: a crop
            Rect {
                left: 3,
                top: -2,
                right: 10,
                bottom: 3,
            }, // the whole picture
            Rect {
                left: 1,
                top: 0,
                right: 6,
                bottom: 6,
            }, // overhanging
            Rect {
                left: 20,
                top: 20,
                right: 22,
                bottom: 21,
            }, // outside
        ];
        for part in parts {
            let out = copy_part(&base, origin, part);
            assert_eq!(out.size, part.size());
            for y in part.top..part.bottom {
                for x in part.left..part.right {
                    let at = out.pixel((x - part.left) as u32, (y - part.top) as u32);
                    assert_eq!(at, Some(pixel(x, y)), "{part:?} at {x}, {y}");
                }
            }
        }
    }
}

#[cfg(test)]
mod spotlight_tests {
    use super::*;
    use snip_draw::{
        Blur, BlurLook, Redaction,
        spotlight::{Light, Spotlight},
    };
    fn rect(x: i32, w: i32) -> Rect {
        Rect {
            left: x,
            top: 14,
            right: x + w,
            bottom: 76,
        }
    }
    fn lit(size: Size, blur: u8) -> Document {
        let mut doc = Document::new(size);
        doc.set_spotlight(
            Spotlight {
                dim: 60,
                blur,
                lights: [rect(30, 40), rect(60, 40)]
                    .map(|rect| Light { rect, part: None })
                    .into(),
            },
            false,
        );
        doc
    }
    #[test]
    fn a_pixelated_area_keeps_its_mosaic_under_a_blurred_spotlight() {
        let size = Size { w: 300, h: 200 };
        let mut base = Bitmap::new(size);
        for (i, p) in base.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = 120 + (i * 37 % 60) as u8;
            *p = [v, v, v, 255];
        }
        let whole = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: 300,
            bottom: 200,
        });
        for backend in [crate::Backend::Hardware, crate::Backend::Software] {
            // A PC without a graphics card still checks the software renderer.
            let Ok(r) = Renderer::new(backend) else {
                continue;
            };
            let mosaic = |blur| {
                let mut doc = lit(size, blur);
                doc.add(Object::Blur(Blur {
                    rect: Rect {
                        left: 150,
                        top: 100,
                        right: 240,
                        bottom: 140,
                    }
                    .into(),
                    look: BlurLook::Pixelate,
                    strength: 6,
                }));
                let out = flatten(&r, &base, &doc, Point::default(), &whole).unwrap();
                out.pixel(195, 120).unwrap()[0]
            };
            let plain = mosaic(0);
            for blur in [1, 20, 100].repeat(4) {
                assert!(mosaic(blur).abs_diff(plain) <= 3, "{backend:?} blur {blur}");
            }
        }
    }
    #[test]
    fn rounded_light_corners_are_smooth_and_preserve_transparency() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 200, h: 100 };
        let mut base = Bitmap::new(size);
        base.bgra.as_chunks_mut::<4>().0.fill([100, 50, 25, 128]);
        let area = Rect {
            left: 0,
            top: 0,
            right: 200,
            bottom: 100,
        };
        for blur in [0, 100] {
            let doc = lit(size, blur);
            let b = flatten(&r, &base, &doc, Point::default(), &Region::Rect(area)).unwrap();
            let row = [30, 31, 32, 33, 34].map(|x| b.pixel(x, 14).unwrap());
            assert_eq!(row[0], [40, 20, 10, 128]);
            assert!(row.iter().all(|p| p[3] == 128), "{row:?}");
            assert!(
                row[1][0] > 40 && row[1][0] < row[2][0] && row[2][0] < 100,
                "{row:?}"
            );
            assert_eq!(row[4], [100, 50, 25, 128]);
        }
    }

    #[test]
    fn exact_edges_union_and_premultiplied_alpha_survive_a_crop() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 200, h: 100 };
        let mut base = Bitmap::new(size);
        for px in base.bgra.as_chunks_mut::<4>().0 {
            *px = [100, 50, 25, 128];
        }
        let mut doc = lit(size, 0);
        let crop = Rect {
            left: 10,
            top: 4,
            right: 180,
            bottom: 92,
        };
        doc.set_crop(Some(crop));
        let b = flatten(&r, &base, &doc, Point::default(), &Region::Rect(crop)).unwrap();
        for x in 0..170 {
            let expected = if (20..90).contains(&x) {
                [100, 50, 25, 128]
            } else {
                [40, 20, 10, 128]
            };
            assert_eq!(b.pixel(x, 14), Some(expected), "at {x}");
            // At the very top only the outer four pixels curve. The
            // overlapping join stays lit all the way across.
            let edge = b.pixel(x, 10).unwrap();
            assert_eq!(edge[3], 128);
            if !(20..24).contains(&x) && !(86..90).contains(&x) {
                assert_eq!(edge, expected, "at {x}");
            } else {
                assert!(edge[0] < 100);
                let inner = if x < 24 { x + 1 } else { x - 1 };
                assert!(edge[0] < b.pixel(inner, 10).unwrap()[0], "at {x}: {edge:?}");
            }
            assert_eq!(b.pixel(x, 9), Some([40, 20, 10, 128]));
        }
    }

    #[test]
    fn no_plain_rows_or_unprotected_samples_in_the_background() {
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 1024, h: 384 };
        let crop = Rect {
            left: 0,
            top: 0,
            right: 1024,
            bottom: 384,
        };
        let mut doc = lit(size, 90);
        let box_area = rect(270, 60);
        doc.add(Object::Redaction(Redaction {
            rect: RectF::from(box_area),
        }));
        let mut base = Bitmap::new(size);
        for (i, p) in base.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = [if i % 2 == 0 { 0 } else { 250 }, 120, 70, 255];
        }
        let image = r.image(&base).unwrap();
        assert!(painted_rows(&r, &base, &image, &doc, crop).is_none());
        let paint =
            |b: &Bitmap| flatten(&r, b, &doc, Point::default(), &Region::Rect(crop)).unwrap();
        let a = paint(&base);
        assert_eq!(a.pixel(300, 50), Some([0, 0, 0, 255]));
        assert!(a.pixel(140, 46).unwrap()[0] > 20);
        for y in 14..76 {
            for x in 270..330 {
                let i = (y * 1024 + x) * 4;
                base.bgra[i..i + 4].copy_from_slice(&[0, 255, 255, 255]);
            }
        }
        assert!(a == paint(&base));
        for look in [BlurLook::Pixelate, BlurLook::Blur] {
            let mut doc = lit(size, 90);
            doc.add(Object::Blur(Blur {
                rect: RectF::from(box_area),
                look,
                strength: 5,
            }));
            let render = |src: &Bitmap| {
                flatten(&r, src, &doc, Point::default(), &Region::Rect(crop)).unwrap()
            };
            let a = render(&base);
            let mut other = base.clone();
            for y in 14..76 {
                let i = (y * 1024 + 270) * 4;
                other.bgra[i..i + 240].fill(255);
            }
            let b = render(&other);
            for x in [254, 255, 256, 257, 260, 340, 341, 345] {
                assert_eq!(a.pixel(x, 48), b.pixel(x, 48));
            }
        }
    }

    #[test]
    fn text_and_pen_are_both_above_the_dim_and_softness() {
        use snip_draw::{Color, Stroke, TextBox};
        let r = Renderer::new(crate::Backend::Software).unwrap();
        let size = Size { w: 290, h: 140 };
        let mut b = Bitmap::new(size);
        for px in b.bgra.as_chunks_mut::<4>().0 {
            *px = [100, 100, 100, 255];
        }
        let mut doc = lit(size, 60);
        let crop = Rect {
            left: 0,
            top: 0,
            right: 290,
            bottom: 140,
        };
        let render =
            |doc: &Document| flatten(&r, &b, doc, Point::default(), &Region::Rect(crop)).unwrap();
        let base = render(&doc);
        assert_eq!(base.pixel(160, 110), Some([40, 40, 40, 255]));
        doc.add(Object::Stroke(Stroke {
            points: vec![PointF { x: 152., y: 110. }, PointF { x: 240., y: 110. }].into(),
            color: Color {
                r: 255,
                g: 0,
                b: 0,
                a: 255,
            },
            width: 5.,
            highlighter: false,
        }));
        doc.add(Object::Text(TextBox {
            rect: RectF {
                left: 138.,
                top: 4.,
                right: 280.,
                bottom: 95.,
            },
            text: "Light".into(),
            ..TextBox::default()
        }));
        let output = render(&doc);
        assert_eq!(output.pixel(160, 110), Some([0, 0, 255, 255]));
        let mut plain = doc.copy_for_painting();
        plain.set_spotlight(Spotlight::default(), false);
        let plain = render(&plain);
        assert!((4..92).any(|y| {
            (137..278).any(|x| {
                output.pixel(x, y) == plain.pixel(x, y) && output.pixel(x, y) != base.pixel(x, y)
            })
        }));
    }
}

#[cfg(test)]
mod privacy;
