//! Flattening: the captured picture with its drawings, as one bitmap for the clipboard and
//! the file.

use snip_draw::{Document, Object};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use std::collections::VecDeque;
use std::sync::Arc;

use snip_win::{CopyJob, Taken, Wake, WinError, copy_off_thread};

use crate::draw::{Backing, ViewTransform, paint_document};
use crate::renderer::{BandRows, Image, ReadBack, Renderer, Target, copy_rows_into};

/// The picture `base`, whose top-left pixel sits at `origin` in drawing coordinates, with
/// `doc`'s objects painted over it, cut to `out` (in drawing coordinates).
///
/// The result has the size of `out`'s bounds, with straight alpha. Parts of `out` that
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

/// [`flatten_image`] without waiting for the graphics card: the drawing is painted now and
/// [`Flattening::poll`] takes the result on a later turn, once the card has copied it
/// back. `keep`, an earlier flattening's read-back ([`Flattening::into_kept`]), lends its
/// staging texture when it fits. A drawing with no objects is copied on the processor at
/// once, as [`flatten_image`] does.
pub fn start_flatten_image(
    r: &Renderer,
    base: &Bitmap,
    image: &Image,
    doc: &Document,
    origin: Point,
    out: &Region,
    keep: Option<ReadBack>,
) -> Result<Flattening, WinError> {
    let bounds = bounds_of(out);
    let size = bounds.size();
    let (ready, reading) = if size.w == 0 || size.h == 0 {
        (Some(Bitmap::new(size)), None)
    } else if doc.objects().next().is_none() {
        (Some(copy_part(base, origin, bounds)), None)
    } else if needs_bands(size) {
        // Larger than one target can be: painted and read back band by band, one band a
        // turn, never all of it on this one ([`Bands`]).
        let bands = Bands::start(r, base.size, Some(image), doc, origin, bounds, BANDS)?;
        return Ok(Flattening {
            ready: None,
            reading: None,
            bands: Some(Box::new(bands)),
            out: out.clone(),
        });
    } else {
        let target = paint_into(r, base.size, Some(image), doc, origin, bounds)?;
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
    bands: Option<Box<Bands>>,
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
            match rb.take_straight(wait) {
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
    let mut flat = if doc.objects().next().is_none() {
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
        paint(r, base.size, image, doc, origin, bounds)?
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
/// `bounds`, read back with straight alpha.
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
    target.read_back_straight()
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
/// picture (unpremultiplied) while the card paints the next. The calling thread only paints
/// and maps, a band at a time, so a picture of any size never holds it for long.
struct Bands {
    // Declared first, so dropped first: the copy thread stops reading the mapped rows of
    // its band's read-back before that read-back is unmapped and dropped.
    copying: Option<BandCopy>,
    target: Target,
    image: Option<Image>,
    doc: Document,
    base: Size,
    origin: Point,
    bounds: Rect,
    /// Every band, in drawing coordinates, in the order they are painted.
    parts: Vec<Rect>,
    /// The next band to paint.
    next: usize,
    /// For a tiled picture still in memory, the rows that need a painting.
    marks: Option<(Arc<Bitmap>, std::ops::Range<f32>)>,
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

/// At 1:1, unmarked rows are exactly the original premultiplied bytes. Keep the
/// ordinary painting for text (glyph overhang), translated or extended pictures,
/// and for images with no shared source. Include all ink, arrow heads, redactions
/// and blur feathers, plus two pixels for antialiasing and rounding.
fn marked_rows(
    target: &Target,
    image: &Image,
    doc: &Document,
    origin: Point,
    bounds: Rect,
) -> Option<(Arc<Bitmap>, std::ops::Range<f32>)> {
    let source = image.tiles.as_ref()?.source()?;
    if origin.x != 0
        || origin.y != 0
        || bounds.left < 0
        || bounds.top < 0
        || bounds.right as u32 > source.size.w
        || bounds.bottom as u32 > source.size.h
        || !std::rc::Rc::ptr_eq(&target.dev, &image.dev)
    {
        return None;
    }
    let mut rows = f32::INFINITY..f32::NEG_INFINITY;
    for (_, object) in doc.objects() {
        if matches!(object, Object::Text(_)) {
            return None;
        }
        let b = snip_draw::bounds(object);
        if !b.top.is_finite() || !b.bottom.is_finite() || b.top > b.bottom {
            return None;
        }
        rows.start = rows.start.min(b.top - 2.0);
        rows.end = rows.end.max(b.bottom + 2.0);
        if rows.start <= bounds.top as f32 && rows.end >= bounds.bottom as f32 {
            return None;
        }
    }
    Some((source, rows))
}

impl Bands {
    /// Cuts `bounds` into bands and paints the first.
    fn start(
        r: &Renderer,
        base: Size,
        image: Option<&Image>,
        doc: &Document,
        origin: Point,
        bounds: Rect,
        bands: (u32, u32),
    ) -> Result<Bands, WinError> {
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
        let first = parts.first().map_or(size, Rect::size);
        let target = r.offscreen(first)?;
        let marks = image
            .filter(|i| i.size() == base)
            .and_then(|i| marked_rows(&target, i, doc, origin, bounds));
        let mut work = Bands {
            copying: None,
            target,
            marks,
            image: image.cloned(),
            doc: doc.copy_for_painting(),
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
        if let Some((_, rows)) = &self.marks
            && (part.bottom as f32 <= rows.start || part.top as f32 >= rows.end)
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
            &self.doc,
            self.origin,
            part,
            Some(self.bounds),
        )?;
        let rb = self.target.start_read_back(self.spare.pop())?;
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
        let rows = if let Some(rb) = rb {
            let Some(rows) = rb.map_rows(wait)? else {
                return Ok(false);
            };
            BandRows::Mapped(rows)
        } else {
            self.target.dev.check()?;
            let Some((picture, _)) = &self.marks else {
                return Err(WinError::new("render: band without a source", 0));
            };
            BandRows::Picture(Arc::clone(picture), part)
        };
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
        let stride = self.bounds.width() as usize * 4;
        let at = (part.top - self.bounds.top) as usize * stride
            + (part.left - self.bounds.left) as usize * 4;
        let job = copy_off_thread(
            move |stop: &std::sync::atomic::AtomicBool| {
                let dst = flat.get_mut(at..).unwrap_or_default();
                // SAFETY: `rb` stays mapped until this job has ended: [`Bands::band_copied`]
                // unmaps it only once the job's result is in, and dropping a `BandCopy`
                // stops and waits for its job before its read-back goes.
                let whole = unsafe {
                    copy_rows_into(rows, dst, stride, true, &|| {
                        stop.load(std::sync::atomic::Ordering::Acquire)
                    })
                };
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
    let mut p = target.begin()?;
    if let Some(whole) = band_of {
        p.set_band_of(whole);
    }
    p.clear([0, 0, 0, 0]);
    if let Some(image) = image {
        let left = (origin.x - bounds.left) as f32;
        let top = (origin.y - bounds.top) as f32;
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
    let view = ViewTransform {
        scale: 1.0,
        offset: PointF {
            x: -bounds.left as f32,
            y: -bounds.top as f32,
        },
    };
    let backing = image.map(|image| Backing { image, origin });
    paint_document(&mut p, backing.as_ref(), doc, None, None, view);
    p.finish()
}

/// Ceiling reciprocals `ceil(2^24 / a)` for `1 <= a <= 254` so
/// `((c.min(a) * 255 + a / 2) * RECIP[a]) >> 24` equals `((c * 255 + a / 2) / a).min(255)`
/// without an integer division.
const UNPREMUL_RECIP: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut a = 1u32;
    while a < 255 {
        table[a as usize] = (1u32 << 24).div_ceil(a);
        a += 1;
    }
    table
};

/// Copies a premultiplied BGRA row into `dst` as straight-alpha BGRA in a single pass,
/// preserving opaque (`a == 255`) and transparent (`a == 0`) pixels verbatim.
pub(crate) fn copy_row_straight(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { copy_row_straight_avx2(src, dst) };
            return;
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            // SAFETY: runtime-checked SSE2 support above.
            unsafe { copy_row_straight_sse2(src, dst) };
            return;
        }
    }
    copy_row_straight_scalar(src, dst);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_row_straight_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_add_epi32, _mm256_and_si256, _mm256_blendv_epi8, _mm256_cmpeq_epi8,
        _mm256_cmpeq_epi32, _mm256_i32gather_epi32, _mm256_loadu_si256, _mm256_min_epi32,
        _mm256_movemask_epi8, _mm256_mullo_epi32, _mm256_or_si256, _mm256_set1_epi8,
        _mm256_set1_epi32, _mm256_setzero_si256, _mm256_slli_epi32, _mm256_srli_epi32,
        _mm256_storeu_si256, _mm256_sub_epi32,
    };

    const ALPHA_MASK: u32 = 0x8888_8888;
    let blocks = src.len().min(dst.len()) / 32;
    let all_ff = _mm256_set1_epi8(-1);
    let zero = _mm256_setzero_si256();
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    let recip_ptr = UNPREMUL_RECIP.as_ptr().cast::<i32>();

    for k in 0..blocks {
        let off = k * 32;
        // SAFETY: `k < blocks` ensures `off + 32 <= src.len().min(dst.len())`, and every
        // gathered alpha index `a` is in `0..=255` (`UNPREMUL_RECIP` has 256 `u32` entries).
        unsafe {
            let v = _mm256_loadu_si256(src_ptr.add(off).cast::<__m256i>());
            let done = _mm256_or_si256(_mm256_cmpeq_epi8(v, all_ff), _mm256_cmpeq_epi8(v, zero));
            if (_mm256_movemask_epi8(done) as u32 & ALPHA_MASK) == ALPHA_MASK {
                _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), v);
            } else {
                let c255 = _mm256_set1_epi32(255);
                let mask_ff = _mm256_set1_epi32(0xff);
                let a = _mm256_srli_epi32(v, 24);
                let half = _mm256_srli_epi32(a, 1);
                // Preserve both `a == 0` and `a == 255` pixels verbatim, matching `unpremultiply_pixel`.
                let keep =
                    _mm256_or_si256(_mm256_cmpeq_epi32(a, zero), _mm256_cmpeq_epi32(a, c255));
                let recip = _mm256_i32gather_epi32::<4>(recip_ptr, a);

                let b = _mm256_min_epi32(_mm256_and_si256(v, mask_ff), a);
                let g = _mm256_min_epi32(_mm256_and_si256(_mm256_srli_epi32(v, 8), mask_ff), a);
                let r = _mm256_min_epi32(_mm256_and_si256(_mm256_srli_epi32(v, 16), mask_ff), a);

                let unp = |c: __m256i| -> __m256i {
                    let num = _mm256_add_epi32(_mm256_sub_epi32(_mm256_slli_epi32(c, 8), c), half);
                    _mm256_srli_epi32(_mm256_mullo_epi32(num, recip), 24)
                };
                let ub = unp(b);
                let ug = unp(g);
                let ur = unp(r);
                let straight = _mm256_or_si256(
                    _mm256_or_si256(ub, _mm256_slli_epi32(ug, 8)),
                    _mm256_or_si256(_mm256_slli_epi32(ur, 16), _mm256_slli_epi32(a, 24)),
                );
                let out = _mm256_blendv_epi8(straight, v, keep);
                _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), out);
            }
        }
    }
    copy_row_straight_scalar(&src[blocks * 32..], &mut dst[blocks * 32..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn copy_row_straight_sse2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8,
        _mm_setzero_si128, _mm_storeu_si128,
    };

    const ALPHA_MASK: i32 = 0x8888;
    let blocks = src.len().min(dst.len()) / 16;
    let all_ff = _mm_set1_epi8(-1);
    let zero = _mm_setzero_si128();
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();

    for k in 0..blocks {
        let off = k * 16;
        // SAFETY: `k < blocks` ensures `off + 16 <= src.len().min(dst.len())`.
        unsafe {
            let v = _mm_loadu_si128(src_ptr.add(off).cast::<__m128i>());
            _mm_storeu_si128(dst_ptr.add(off).cast::<__m128i>(), v);
            let done = _mm_or_si128(_mm_cmpeq_epi8(v, all_ff), _mm_cmpeq_epi8(v, zero));
            if (_mm_movemask_epi8(done) & ALPHA_MASK) != ALPHA_MASK {
                dst[off..off + 16]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .for_each(unpremultiply_pixel);
            }
        }
    }
    copy_row_straight_scalar(&src[blocks * 16..], &mut dst[blocks * 16..]);
}

fn copy_row_straight_scalar(src: &[u8], dst: &mut [u8]) {
    let n = src.len().min(dst.len());
    dst[..n].copy_from_slice(&src[..n]);
    const ALPHA: u64 = 0xff00_0000_ff00_0000;
    let (blocks, rest) = dst[..n].as_chunks_mut::<64>();
    for block in blocks {
        let alphas = block
            .as_chunks::<8>()
            .0
            .iter()
            .fold(ALPHA, |all, w| all & u64::from_le_bytes(*w));
        if alphas != ALPHA {
            block
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(unpremultiply_pixel);
        }
    }
    rest.as_chunks_mut::<4>()
        .0
        .iter_mut()
        .for_each(unpremultiply_pixel);
}

#[cfg(test)]
fn unpremultiply(b: &mut Bitmap) {
    let mut dst = vec![0u8; b.bgra.len()];
    copy_row_straight(&b.bgra, &mut dst);
    b.bgra = dst;
}

#[inline]
fn unpremultiply_pixel(px: &mut [u8; 4]) {
    let a = px[3];
    if a != 0 && a != 255 {
        let a32 = u32::from(a);
        let half = a32 >> 1;
        let recip = UNPREMUL_RECIP[a32 as usize];
        for c in &mut px[..3] {
            *c = (((u32::from((*c).min(a)) * 255 + half) * recip) >> 24) as u8;
        }
    }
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
    let flat = match doc.filter(|d| d.objects().next().is_some()) {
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
            let got = target.read_back_straight().unwrap();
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

    #[test]
    fn unpremultiply_skips_opaque_blocks_and_turns_every_other_pixel() {
        // 20 opaque pixels (one block of 16 and a rest of 4) with a half-transparent one
        // in the block and one in the rest, and a clear one.
        let mut b = Bitmap::new(Size { w: 20, h: 1 });
        for px in b.bgra.as_chunks_mut::<4>().0 {
            *px = [10, 20, 30, 255];
        }
        b.bgra[5 * 4..6 * 4].copy_from_slice(&[64, 32, 0, 128]);
        b.bgra[18 * 4..19 * 4].copy_from_slice(&[64, 32, 0, 128]);
        b.bgra[7 * 4..8 * 4].copy_from_slice(&[0, 0, 0, 0]);
        unpremultiply(&mut b);
        assert_eq!(b.pixel(5, 0), Some([128, 64, 0, 128]));
        assert_eq!(b.pixel(18, 0), Some([128, 64, 0, 128]));
        assert_eq!(b.pixel(7, 0), Some([0, 0, 0, 0]));
        assert_eq!(b.pixel(0, 0), Some([10, 20, 30, 255]));
        assert_eq!(b.pixel(19, 0), Some([10, 20, 30, 255]));
    }

    /// Each SIMD level of `copy_row_straight`, called directly (so a PC without AVX2 runs
    /// code these tests have run too), gives what dividing each pixel gives, for every
    /// `(c, a)` pair, between runs of opaque and of clear pixels, at every length and start.
    #[test]
    fn every_simd_level_of_copy_row_straight_matches_dividing_each_pixel() {
        let want = |mut px: [u8; 4]| {
            let a = u32::from(px[3]);
            if a != 0 && a != 255 {
                for c in &mut px[..3] {
                    *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
            px
        };
        let mut corpus = Vec::new();
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                corpus.extend_from_slice(&[c, c.wrapping_mul(7), c ^ 0x5A, a]);
                if c % 32 == 31 {
                    let run = usize::from(c / 32 + a % 7) * 3 + 1;
                    let alpha = if a % 2 == 0 { 255 } else { 0 };
                    for i in 0..run {
                        corpus.extend_from_slice(&[i as u8, a, c, alpha]);
                    }
                }
            }
        }
        type Row = fn(&[u8], &mut [u8]);
        let mut levels: Vec<(&str, Row)> = vec![
            ("scalar", copy_row_straight_scalar),
            ("dispatch", copy_row_straight),
        ];
        #[cfg(target_arch = "x86_64")]
        {
            fn sse2(s: &[u8], d: &mut [u8]) {
                // SAFETY: SSE2 is part of x86_64.
                unsafe { copy_row_straight_sse2(s, d) }
            }
            levels.push(("sse2", sse2));
            if std::arch::is_x86_feature_detected!("avx2") {
                fn avx2(s: &[u8], d: &mut [u8]) {
                    // SAFETY: the caller checked for AVX2.
                    unsafe { copy_row_straight_avx2(s, d) }
                }
                levels.push(("avx2", avx2));
            }
        }
        let pixels = corpus.len() / 4;
        for (name, f) in levels {
            let mut slices = vec![(0, pixels)];
            for start in (0..pixels - 200).step_by(4099) {
                for off in 0..8 {
                    slices.extend((0..=40).chain([63, 64, 65, 129]).map(|l| (start + off, l)));
                }
            }
            for (start, len) in slices {
                let src = &corpus[start * 4..(start + len) * 4];
                let mut got = vec![0xA5; src.len()];
                f(src, &mut got);
                let expected: Vec<u8> = src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|&p| want(p))
                    .collect();
                assert_eq!(got, expected, "{name}: start {start} len {len}");
            }
        }
    }
}
