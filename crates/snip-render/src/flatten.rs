//! Flattening: the captured picture with its drawings, as one bitmap for the clipboard and
//! the file.

use snip_draw::{Document, Object};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use snip_win::WinError;

use crate::draw::{Backing, ViewTransform, paint_document};
use crate::renderer::{Image, ReadBack, Renderer, Target};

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
        // Larger than one target can be: painted and read back band by band, now.
        let flat = paint_in_bands(r, base.size, Some(image), doc, origin, bounds, BANDS)?;
        (Some(flat), None)
    } else {
        let target = paint_into(r, base.size, Some(image), doc, origin, bounds)?;
        (None, Some(target.start_read_back(keep)?))
    };
    Ok(Flattening {
        ready,
        reading,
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

    /// Has `wake` called (on the copy thread) once a large picture has been copied out of
    /// the graphics card's memory there ([`ReadBack::wake_with`]), so a window that waits
    /// for messages takes it at once.
    pub fn wake_with(&mut self, wake: snip_win::Wake) {
        if let Some(rb) = &mut self.reading {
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

/// [`paint`] of `bounds` in bands, `bands` being a band's side and the longest side not
/// cut ([`BANDS`]: only a side longer than one target can be is cut), each painted as the part of one painting
/// it is: the same transform moved by whole pixels, blurs reading round their band as on
/// the screen, which paints parts too. One target serves every band.
fn paint_in_bands(
    r: &Renderer,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    origin: Point,
    bounds: Rect,
    bands: (u32, u32),
) -> Result<Bitmap, WinError> {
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
    let mut flat = Bitmap::new(size);
    let mut target: Option<Target> = None;
    let stride = size.w as usize * 4;
    for &(y0, y1) in &rows {
        for &(x0, x1) in &cols {
            let part = Rect {
                left: bounds.left + x0 as i32,
                top: bounds.top + y0 as i32,
                right: bounds.left + x1 as i32,
                bottom: bounds.top + y1 as i32,
            };
            let t = match &mut target {
                Some(t) => {
                    t.resize(part.size())?;
                    t
                }
                None => target.insert(r.offscreen(part.size())?),
            };
            paint_band(t, base, image, doc, origin, part, Some(bounds))?;
            let got = t.read_back_straight()?;
            let row = (x1 - x0) as usize * 4;
            for (k, src) in got.bgra.chunks_exact(row).enumerate() {
                let at = (y0 as usize + k) * stride + x0 as usize * 4;
                if let Some(d) = flat.bgra.get_mut(at..at + row) {
                    d.copy_from_slice(src);
                }
            }
        }
    }
    Ok(flat)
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
