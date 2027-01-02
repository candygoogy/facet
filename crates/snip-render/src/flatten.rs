//! Flattening: the captured picture with its drawings, as one bitmap for the clipboard and
//! the file.

use snip_draw::{Document, Object, PictureChange};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use std::collections::VecDeque;
use std::sync::Arc;

use snip_win::{CopyJob, Taken, Wake, WinError, copy_off_thread};

use crate::draw::{Backing, ViewTransform, paint_document};
use crate::renderer::tiles::needs_tiles;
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
    let bounds = out.bounds();
    let size = bounds.size();
    let (ready, reading) = if size.w == 0 || size.h == 0 {
        (Some(Bitmap::new(size)), None)
    } else if doc.borrow().picture_change() != PictureChange::Paint {
        (Some(copy_part(base, origin, bounds)), None)
    } else if needs_tiles(size) {
        // Larger than one target can be: painted and read back band by band, one band a
        // turn, never all of it on this one ([`Bands`]).
        let bands = Bands::start(
            r,
            base.size,
            Some(image),
            doc.into_snapshot(),
            origin,
            out,
            BANDS,
        )?;
        return Ok(Flattening {
            ready: None,
            reading: None,
            bands: Some(Box::new(bands)),
            out: out.clone(),
        });
    } else {
        let target = paint_into(r, base.size, Some(image), doc.borrow(), origin, out)?;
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

/// Paints the drawing over `parts` without waiting for the graphics card
/// and returns a [`Flattening`] whose [`Flattening::poll`] takes the pixels once the GPU
/// copy finishes. Skips the intermediate joined off-screen target whenever `parts` has a
/// single monitor or `doc` contains no [`Object::Blur`].
pub fn start_flatten_parts(
    r: &Renderer,
    parts: &[(&Image, Point)],
    doc: &Document,
    out: &Region,
    keep: Option<ReadBack>,
) -> Result<Flattening, WinError> {
    let bounds = out.bounds();
    let size = bounds.size();
    let (ready, reading) = if size.w == 0 || size.h == 0 {
        (Some(Bitmap::new(size)), None)
    } else {
        let target = paint_parts_into(r, parts, doc, out)?;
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
#[cfg(test)]
pub(crate) fn flatten_parts(
    r: &Renderer,
    parts: &[(&Image, Point)],
    doc: &Document,
    out: &Region,
) -> Result<Bitmap, WinError> {
    let bounds = out.bounds();
    let mut work = start_flatten_parts(r, parts, doc, out, None)?;
    Ok(work.wait()?.unwrap_or_else(|| Bitmap::new(bounds.size())))
}

/// Paints `parts` + `doc` into one off-screen target covering `bounds`. Only allocates an
/// intermediate `joined` target when multiple monitor textures must be stitched under a blur.
fn paint_parts_into(
    r: &Renderer,
    parts: &[(&Image, Point)],
    doc: &Document,
    out: &Region,
) -> Result<Target, WinError> {
    let bounds = out.bounds();
    if let &[(image, origin)] = parts {
        return paint_into(r, image.size(), Some(image), doc, origin, out);
    }
    let has_blur = doc.objects().any(|(_, o)| matches!(o, Object::Blur(_)));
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
    if !has_blur && doc.spotlight().is_none_or(|s| s.blur == 0) {
        let view = ViewTransform {
            scale: 1.0,
            offset: PointF {
                x: -bounds.left as f32,
                y: -bounds.top as f32,
            },
        };
        paint_document(&mut p, None, doc, None, None, view);
        p.finish()?;
        return Ok(joined);
    }
    p.finish()?;
    let picture = joined.as_image();
    let origin = Point {
        x: bounds.left,
        y: bounds.top,
    };
    paint_into(r, size, Some(&picture), doc, origin, out)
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
    read.unmap();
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
    let bounds = out.bounds();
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
        if !needs_tiles(size)
            && u64::from(size.w) * u64::from(size.h) >= 256 * 1024
            && let Some(image) = image
            && image.tiles.is_none()
            && image.size() == base.size
            && let Some(areas) = painted_areas(base, doc, origin, bounds, &[bounds])
            && let [area] = areas.as_slice()
            && !area.is_empty()
        {
            let target = paint_into(r, base.size, Some(image), doc, origin, out)?;
            match read_marked(&target, base, bounds, *area) {
                Some(flat) => flat,
                None => target.read_back()?,
            }
        } else {
            paint(r, base.size, image, doc, origin, out)?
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

/// How a flattening larger than one target can be ([`needs_tiles`]) is cut: into bands of
/// 4096 pixels (a quarter of the largest side keeps the target and each read-back small next
/// to the picture) along each side longer than [`crate::renderer::tiles::MAX_SIDE`].
const BANDS: (u32, u32) = (4096, crate::renderer::tiles::MAX_SIDE);

/// `image` (`base` pixels, its top-left at `origin`) with `doc` painted over it, cut to
/// `bounds`, keeping the premultiplied pixels the encoders expect.
fn paint(
    r: &Renderer,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    out: &Region,
) -> Result<Bitmap, WinError> {
    if needs_tiles(out.bounds().size()) {
        return paint_in_bands(r, base, image, doc, origin, out, BANDS);
    }
    let target = paint_into(r, base, image, doc, origin, out)?;
    target.read_back()
}

/// [`paint`] of `bounds` in bands ([`Bands`]), waiting for each.
fn paint_in_bands(
    r: &Renderer,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    out: &Region,
    bands: (u32, u32),
) -> Result<Bitmap, WinError> {
    let mut work = Bands::start(r, base, image, doc, origin, out, bands)?;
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
    out: Region,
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
    let banded = needs_tiles(size);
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
    let out = Region::Rect(bounds);
    paint_region(
        target,
        source.size(),
        Some(source),
        doc,
        at,
        part,
        if needs_tiles(bounds.size()) {
            Extent::Band(&out)
        } else {
            Extent::Whole(&out)
        },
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
        out: &Region,
        bands: (u32, u32),
    ) -> Result<Self, WinError> {
        let bounds = out.bounds();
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
            out: out.clone(),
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
        paint_region(
            &mut self.target,
            self.base,
            self.image.as_ref(),
            self.doc.borrow(),
            self.origin,
            part,
            Extent::Band(&self.out),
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
                let size = self.out.bounds().size();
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
        let bounds = self.out.bounds();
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
            rb.unmap();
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
    out: &Region,
) -> Result<Target, WinError> {
    let bounds = out.bounds();
    let mut target = r.offscreen(bounds.size())?;
    paint_region(
        &mut target,
        base,
        image,
        doc,
        origin,
        bounds,
        Extent::Whole(out),
    )?;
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

enum Extent<'a> {
    Whole(&'a Region),
    Band(&'a Region),
    Sample(Rect),
}

fn paint_region(
    target: &mut Target,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    bounds: Rect,
    extent: Extent<'_>,
) -> Result<(), WinError> {
    let mut p = target.begin()?;
    let (crop, region) = match extent {
        Extent::Whole(out) => (bounds, Some(out)),
        Extent::Band(out) => {
            p.set_band_of(out.bounds());
            (out.bounds(), Some(out))
        }
        Extent::Sample(crop) => (crop, None),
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
            let mut layer = crate::SpotlightLayer::for_output(region, origin, spot.blur);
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
    let mut list = crate::paint_list(doc, None, None).selection(region);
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
/// card, so no pixel makes a trip to the processor: the pixels [`start_flatten_parts`] reads back.
/// The painting is shown by the target's next present.
pub fn paint_capture(
    r: &Renderer,
    target: &mut Target,
    parts: &[(&Image, Point)],
    doc: Option<&Document>,
    out: &Region,
) -> Result<(), WinError> {
    let bounds = out.bounds();
    // With a drawing, the flattening's own painting (blurs read what is under them), then
    // one copy of it; without, each part is copied straight in.
    let flat = match doc.filter(|d| d.picture_change() == PictureChange::Paint) {
        Some(doc) => Some(paint_parts_into(r, parts, doc, out)?),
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
mod tests;

#[cfg(test)]
mod spotlight_tests;

#[cfg(test)]
mod privacy;
