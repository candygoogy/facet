//! The recogniser itself.

use std::cell::RefCell;
use std::num::NonZero;
use std::sync::{Arc, OnceLock, Weak, mpsc};

use snip_geometry::{Bitmap, PointF, Rect, RectF, Size};
use snip_text::{Line, Recognised, Word};
use snip_win::WinError;
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapBufferAccessMode, BitmapPixelFormat, SoftwareBitmap,
};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::WinRT::IMemoryBufferByteAccess;
use windows::core::Interface;

use crate::bands::{band_count, merge_bands, plan_bands};
use crate::margin::{MARGIN, edge_colour, margin_colour, margin_for, remove_margin};
use crate::pool::{self, Task, TaskWork};
use crate::tiles::{Tile, merge_tiles, plan_tiles, subdivide_for_parallelism};

/// The shortest side the recogniser reads well; shorter pictures are enlarged to it.
const MIN_SIDE: u32 = 40;

/// How many pixels neighbouring tiles share, so a word at a border is whole in one of them.
const OVERLAP: u32 = 64;

thread_local! {
    /// The engine of this thread, made on first use and kept.
    static ENGINE: RefCell<Option<OcrEngine>> = const { RefCell::new(None) };
}

/// Why a picture could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OcrError {
    /// No recognition language is installed.
    #[error("no text recognition language is installed")]
    NoLanguage,
    /// The picture is too small to read.
    #[error("the picture is too small to scan")]
    TooSmall,
    /// The picture is too large to read, even in tiles.
    #[error("the picture is too large to scan")]
    TooLarge,
    /// A Windows call failed.
    #[error("text recognition failed: {0}")]
    Failed(WinError),
}

/// The language tags of the installed recognisers.
pub fn languages() -> Vec<String> {
    snip_win::ocr_languages()
}

/// Reads the words of `b`. Blocks, so never call it on a thread that runs a window;
/// [`crate::submit`] runs it on the recognition thread. Word rectangles are in `b`'s
/// pixels.
///
/// A large picture is cut into overlapping tiles (`plan_tiles`) or horizontal bands
/// (`band_count`), recognised at the same time, the first on this thread and the others
/// on helper threads (`pool.rs`), and put back together in reading order.
pub fn recognise(b: &Bitmap) -> Result<Recognised, OcrError> {
    read(Source::Borrowed(b), None)
}

/// [`recognise`] for a shared [`Arc<Bitmap>`], allowing helper threads to prepare their
/// own tiles and bands in parallel without blocking the recognition thread.
pub(crate) fn recognise_shared(
    b: &Arc<Bitmap>,
    owner: Option<&Weak<()>>,
) -> Result<Recognised, OcrError> {
    read(Source::Shared(b), owner)
}

pub(crate) fn valid_pixels(b: &Bitmap) -> bool {
    (b.size.w as usize)
        .checked_mul(b.size.h as usize)
        .and_then(|n| n.checked_mul(4))
        == Some(b.bgra.len())
}

fn read(source: Source<'_>, owner: Option<&Weak<()>>) -> Result<Recognised, OcrError> {
    let b = source.bitmap();
    if let Some(words) = crate::worker::read(b, owner) {
        // Even a confident substitution of Latin lookalikes must not replace
        // text the user's Windows recogniser reads in another script.
        if crate::worker::wanted(owner)
            && let Ok(e) = engine(any_language)
            && let Ok(script) = e.RecognizerLanguage().and_then(|l| l.Script())
            && !matches!(
                script.to_string_lossy().as_str(),
                "Latn" | "Hans" | "Hant" | "Jpan" | "Hani"
            )
            && let Ok(native) = recognise_with(source, any_language, 1, None)
        {
            if native
                .lines
                .iter()
                .flat_map(|l| &l.words)
                .any(|w| w.text.chars().any(|c| c.is_alphabetic() && c > '\u{02ff}'))
            {
                return Ok(native);
            }
            return Ok(words);
        }
        crate::thread::count_call();
        return Ok(words);
    }
    if !crate::worker::wanted(owner) {
        // A running job still returns its token. Do not start a second
        // recogniser when the first one stopped because the owner left.
        return Ok(Recognised::default());
    }
    recognise_with(
        source,
        any_language,
        band_count(b.size, parallelism()),
        None,
    )
}

/// [`recognise`], cutting `b` into `count` bands however large it is (one when it is too
/// short for them). For manual benchmarks that compare band counts.
#[cfg(feature = "manual-benches")]
pub fn recognise_in_bands(b: &Bitmap, count: usize) -> Result<Recognised, OcrError> {
    recognise_with(Source::Borrowed(b), any_language, count, None)
}

/// The recogniser's maximum side length, cached once queried from WinRT.
fn max_image_dimension() -> Result<u32, OcrError> {
    static MAX_SIDE: OnceLock<u32> = OnceLock::new();
    if let Some(&side) = MAX_SIDE.get() {
        return Ok(side);
    }
    let side = OcrEngine::MaxImageDimension().map_err(failed("OcrEngine::MaxImageDimension"))?;
    Ok(*MAX_SIDE.get_or_init(|| side))
}

/// How [`recognise_with`] holds the picture being read.
#[derive(Clone, Copy)]
enum Source<'a> {
    Borrowed(&'a Bitmap),
    Shared(&'a Arc<Bitmap>),
}

impl<'a> Source<'a> {
    fn bitmap(&self) -> &'a Bitmap {
        match self {
            Source::Borrowed(b) => b,
            Source::Shared(b) => b,
        }
    }
}

/// How many threads can run at once on this PC.
fn parallelism() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| std::thread::available_parallelism().map_or(1, NonZero::get))
}

/// True when at least one recogniser is installed.
fn any_language() -> Result<bool, OcrError> {
    let list = OcrEngine::AvailableRecognizerLanguages()
        .map_err(failed("OcrEngine::AvailableRecognizerLanguages"))?;
    Ok(list.Size().map_err(failed("ocr: language count"))? > 0)
}

/// [`recognise`], asking `has_language` whether a recogniser is installed before it makes
/// this thread's engine, and cutting a picture that fits the recogniser whole into `bands`
/// bands. `max_side_override` is used by tests to force multi-tile paths on small pictures.
fn recognise_with(
    source: Source<'_>,
    has_language: impl FnOnce() -> Result<bool, OcrError>,
    bands: usize,
    max_side_override: Option<u32>,
) -> Result<Recognised, OcrError> {
    let b = source.bitmap();
    crate::thread::count_call();
    if !valid_pixels(b) {
        return Err(OcrError::Failed(WinError::new(
            "ocr: bitmap size",
            E_INVALIDARG.0,
        )));
    }
    let engine = engine(has_language)?;
    let max_side = match max_side_override {
        Some(side) => side,
        None => max_image_dimension()?,
    };
    // Tiles leave room for the full margin, when the recogniser's limit allows it.
    let planned = max_side
        .checked_sub(2 * MARGIN)
        .filter(|&m| m >= 2 * MIN_SIDE)
        .unwrap_or(max_side);
    let tiles = plan_tiles(b.size, MIN_SIDE, planned, OVERLAP)?;
    // A picture the recogniser takes whole, at its own size, may be cut into bands.
    if let [one] = tiles.as_slice()
        && one.scale == 1.0
    {
        let bands = plan_bands(b.size, bands, OVERLAP);
        if bands.len() > 1 {
            return Ok(merge_bands(recognise_tiles(
                &engine, source, &bands, max_side,
            )?));
        }
    }
    if tiles.len() > 1 {
        let tiles = subdivide_for_parallelism(b.size, tiles, bands, OVERLAP, 300);
        return Ok(merge_tiles(recognise_tiles(
            &engine, source, &tiles, max_side,
        )?));
    }
    let mut parts = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let found = recognise_tile(&engine, b, &tile, max_side)?;
        parts.push((tile, found));
    }
    Ok(merge_tiles(parts))
}

/// Where the words of a band or tile will come from.
enum Pending {
    /// A helper is preparing and reading the tile from the shared bitmap; words come back in
    /// the tile's own pixels (margin already stripped).
    SharedHelper(mpsc::Receiver<Result<Recognised, OcrError>>),
    /// No helper could take the shared tile, so this thread prepares and reads it.
    SharedHere,
    /// A helper is reading a prepared `SoftwareBitmap`; words come back in prepared pixels.
    PreparedHelper(Prepared, mpsc::Receiver<Result<Recognised, OcrError>>),
    /// No helper could take the prepared tile, so this thread reads it.
    PreparedHere(Prepared),
}

/// The words of each tile or band of `source`, each in its tile's own pixels: the first on
/// this thread, the others on helpers ([`crate::pool`]) at the same time. When `source` is
/// [`Source::Shared`], helpers also run [`prepare`] in parallel. Any tile whose helper cannot
/// start, or stops without an answer, is read here.
fn recognise_tiles(
    engine: &OcrEngine,
    source: Source<'_>,
    tiles: &[Tile],
    max_side: u32,
) -> Result<Vec<(Tile, Recognised)>, OcrError> {
    let b = source.bitmap();
    let Some((first, others)) = tiles.split_first() else {
        return Ok(Vec::new());
    };
    let mut waiting = Vec::with_capacity(others.len());
    for (index, tile) in others.iter().enumerate() {
        let (reply, rx) = mpsc::channel();
        let pending = match source {
            Source::Shared(shared) => {
                let task = Task {
                    work: TaskWork::Shared {
                        bitmap: Arc::clone(shared),
                        tile: *tile,
                        max_side,
                    },
                    reply,
                };
                match pool::send(index, task) {
                    Ok(()) => Pending::SharedHelper(rx),
                    Err(_) => Pending::SharedHere,
                }
            }
            Source::Borrowed(borrowed) => {
                let prepared = prepare(borrowed, tile, max_side)?;
                let task = Task {
                    work: TaskWork::Prepared(prepared.bitmap.clone()),
                    reply,
                };
                match pool::send(index, task) {
                    Ok(()) => Pending::PreparedHelper(prepared, rx),
                    Err(_) => Pending::PreparedHere(prepared),
                }
            }
        };
        waiting.push((*tile, pending));
    }
    let mut parts = Vec::with_capacity(tiles.len());
    parts.push((*first, recognise_tile(engine, b, first, max_side)?));
    for (tile, pending) in waiting {
        let found = match pending {
            Pending::SharedHelper(rx) => match rx.recv() {
                Ok(found) => found?,
                Err(mpsc::RecvError) => recognise_tile(engine, b, &tile, max_side)?,
            },
            Pending::SharedHere => recognise_tile(engine, b, &tile, max_side)?,
            Pending::PreparedHelper(prepared, rx) => {
                let raw = match rx.recv() {
                    Ok(found) => found?,
                    Err(mpsc::RecvError) => recognise_prepared_with(engine, &prepared.bitmap)?,
                };
                prepared.finish(raw)
            }
            Pending::PreparedHere(prepared) => {
                let raw = recognise_prepared_with(engine, &prepared.bitmap)?;
                prepared.finish(raw)
            }
        };
        parts.push((tile, found));
    }
    Ok(parts)
}

/// The words of a bitmap made by [`prepare`], read with this thread's engine, in the
/// bitmap's pixels. For [`crate::pool`]'s helpers.
pub(crate) fn recognise_prepared(bitmap: &SoftwareBitmap) -> Result<Recognised, OcrError> {
    recognise_prepared_with(&engine(any_language)?, bitmap)
}

/// Prepares and recognises `tile` of `bitmap` on a helper thread, returning words in the
/// tile's own pixels (margin stripped). For [`crate::pool`]'s helpers.
pub(crate) fn recognise_tile_for_pool(
    bitmap: &Bitmap,
    tile: &Tile,
    max_side: u32,
) -> Result<Recognised, OcrError> {
    recognise_tile(&engine(any_language)?, bitmap, tile, max_side)
}

/// The words `engine` reads in `bitmap`, in the bitmap's pixels.
fn recognise_prepared_with(
    engine: &OcrEngine,
    bitmap: &SoftwareBitmap,
) -> Result<Recognised, OcrError> {
    let result = engine
        .RecognizeAsync(bitmap)
        .map_err(failed("OcrEngine::RecognizeAsync"))?
        .join()
        .map_err(failed("ocr: recognition"))?;
    read_result(&result, bitmap).map_err(failed("ocr: reading the result"))
}

/// Drops this thread's engine, if it has one; the next recognition makes another.
pub(crate) fn release_engine() {
    ENGINE.set(None);
}

/// This thread's engine, made the first time: for the user's languages, or else for the
/// first language installed.
fn engine(has_language: impl FnOnce() -> Result<bool, OcrError>) -> Result<OcrEngine, OcrError> {
    if let Some(e) = ENGINE.with_borrow(Clone::clone) {
        return Ok(e);
    }
    if !has_language()? {
        return Err(OcrError::NoLanguage);
    }
    let made = match OcrEngine::TryCreateFromUserProfileLanguages() {
        Ok(e) => e,
        // None of the user's languages has a recogniser, but another language does.
        Err(_) => {
            let first = OcrEngine::AvailableRecognizerLanguages()
                .and_then(|l| l.GetAt(0))
                .map_err(failed("OcrEngine::AvailableRecognizerLanguages"))?;
            OcrEngine::TryCreateFromLanguage(&first)
                .map_err(failed("OcrEngine::TryCreateFromLanguage"))?
        }
    };
    ENGINE.set(Some(made.clone()));
    Ok(made)
}

/// The words of `tile` of `b`, in the tile's own pixels (after enlarging), read inside a
/// margin made by [`prepare`].
fn recognise_tile(
    engine: &OcrEngine,
    b: &Bitmap,
    tile: &Tile,
    max_side: u32,
) -> Result<Recognised, OcrError> {
    let prepared = prepare(b, tile, max_side)?;
    let found = recognise_prepared_with(engine, &prepared.bitmap)?;
    Ok(prepared.finish(found))
}

/// A tile copied into a Windows bitmap inside its margin, ready to recognise.
struct Prepared {
    /// The tile with its margin.
    bitmap: SoftwareBitmap,
    /// The margin on each side, in the bitmap's pixels.
    margin: u32,
    /// The tile's width inside the margin, after enlarging.
    w: u32,
    /// The tile's height inside the margin, after enlarging.
    h: u32,
}

impl Prepared {
    /// `found`, read from the bitmap, moved into the tile's own pixels.
    fn finish(&self, found: Recognised) -> Recognised {
        remove_margin(found, self.margin, self.w, self.h)
    }
}

/// `tile` of `b`, enlarged by its scale, inside a margin ([`margin_colour`]), as the
/// recogniser drops text near the picture's edge; `max_side` is the recogniser's largest
/// side.
fn prepare(b: &Bitmap, tile: &Tile, max_side: u32) -> Result<Prepared, OcrError> {
    let fill = margin_colour(edge_colour(b, tile.source));
    let big = (tile.scale != 1.0).then(|| enlarge(b, tile));
    let (picture, src) = match &big {
        Some(big) => (
            big,
            Rect {
                left: 0,
                top: 0,
                right: i32::try_from(big.size.w).unwrap_or(i32::MAX),
                bottom: i32::try_from(big.size.h).unwrap_or(i32::MAX),
            },
        ),
        None => (b, tile.source),
    };
    let (w, h) = (src.width(), src.height());
    let margin = margin_for(w, h, max_side);
    let bitmap = software_bitmap(picture, src, margin, fill)?;
    Ok(Prepared {
        bitmap,
        margin,
        w,
        h,
    })
}

/// The lines and words of `result`, read from `bitmap`, each where it stands in it.
fn read_result(result: &OcrResult, bitmap: &SoftwareBitmap) -> windows::core::Result<Recognised> {
    // No angle at all is no turn.
    let angle = result.TextAngle().and_then(|a| a.Value()).unwrap_or(0.0) as f32;
    let centre = PointF {
        x: bitmap.PixelWidth()? as f32 / 2.0,
        y: bitmap.PixelHeight()? as f32 / 2.0,
    };
    let lines = result.Lines()?;
    let mut out = Recognised {
        lines: Vec::with_capacity(lines.Size().unwrap_or(0) as usize),
    };
    for line in &lines {
        let line_words = line.Words()?;
        let mut words = Vec::with_capacity(line_words.Size().unwrap_or(0) as usize);
        for w in &line_words {
            let r = w.BoundingRect()?;
            words.push(Word {
                text: w.Text()?.to_string_lossy(),
                height: (angle != 0.0).then_some(r.Height),
                rect: turned(
                    RectF {
                        left: r.X,
                        top: r.Y,
                        right: r.X + r.Width,
                        bottom: r.Y + r.Height,
                    },
                    angle,
                    centre,
                ),
            });
        }
        if !words.is_empty() {
            out.lines.push(Line { words });
        }
    }
    Ok(out)
}

/// The upright rectangle around `r` turned clockwise by `degrees` about `centre`. The
/// recogniser gives its words where they would stand if the picture's text were level, and
/// takes a single short word for a tilted one at times: without this a word could be tens of
/// pixels from its box, and a blur over it would not hide it from "Copy all text".
fn turned(r: RectF, degrees: f32, centre: PointF) -> RectF {
    if degrees == 0.0 {
        return r;
    }
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (mx, my) = (
        (r.left + r.right) / 2.0 - centre.x,
        (r.top + r.bottom) / 2.0 - centre.y,
    );
    let (x, y) = (
        centre.x + mx * cos - my * sin,
        centre.y + mx * sin + my * cos,
    );
    let (hw, hh) = ((r.right - r.left) / 2.0, (r.bottom - r.top) / 2.0);
    let w = hw * cos.abs() + hh * sin.abs();
    let h = hw * sin.abs() + hh * cos.abs();
    RectF {
        left: x - w,
        top: y - h,
        right: x + w,
        bottom: y + h,
    }
}

/// A Windows bitmap holding the part `src` of `b`, which must lie inside `b`, with `margin`
/// pixels of `fill` around it on every side.
fn software_bitmap(
    b: &Bitmap,
    src: Rect,
    margin: u32,
    fill: [u8; 4],
) -> Result<SoftwareBitmap, OcrError> {
    let bad = || OcrError::Failed(WinError::new("ocr: bitmap copy", E_INVALIDARG.0));
    let (w, h) = (src.width() as usize, src.height() as usize);
    let m = margin as usize;
    let (out_w, out_h) = (w + 2 * m, h + 2 * m);
    let left = usize::try_from(src.left).map_err(|_| bad())?;
    let top = usize::try_from(src.top).map_err(|_| bad())?;
    let bitmap = SoftwareBitmap::CreateWithAlpha(
        BitmapPixelFormat::Bgra8,
        i32::try_from(out_w).map_err(|_| bad())?,
        i32::try_from(out_h).map_err(|_| bad())?,
        BitmapAlphaMode::Premultiplied,
    )
    .map_err(failed("SoftwareBitmap::CreateWithAlpha"))?;
    let buffer = bitmap
        .LockBuffer(BitmapBufferAccessMode::Write)
        .map_err(failed("SoftwareBitmap::LockBuffer"))?;
    let plane = buffer
        .GetPlaneDescription(0)
        .map_err(failed("BitmapBuffer::GetPlaneDescription"))?;
    let reference = buffer
        .CreateReference()
        .map_err(failed("BitmapBuffer::CreateReference"))?;
    let access: IMemoryBufferByteAccess = reference
        .cast()
        .map_err(failed("ocr: IMemoryBufferByteAccess"))?;
    let mut data = std::ptr::null_mut();
    let mut capacity = 0u32;
    // SAFETY: `access` is a live buffer reference; the call writes the two locals.
    unsafe { access.GetBuffer(&mut data, &mut capacity) }
        .map_err(failed("IMemoryBufferByteAccess::GetBuffer"))?;
    if data.is_null() {
        return Err(bad());
    }
    let start = usize::try_from(plane.StartIndex).map_err(|_| bad())?;
    let stride = usize::try_from(plane.Stride).map_err(|_| bad())?;
    let row = w * 4;
    let out_row = out_w * 4;
    let side = m * 4;
    let copied = {
        // SAFETY: Windows gave `data` as `capacity` writable bytes, valid while `reference`
        // is open, which it is until after this block; nothing else touches them meanwhile.
        let dst = unsafe { std::slice::from_raw_parts_mut(data, capacity as usize) };
        (0..out_h).all(|y| {
            let to = start + y * stride;
            let Some(d) = dst.get_mut(to..to + out_row) else {
                return false;
            };
            if y < m || y >= m + h {
                d.as_chunks_mut::<4>().0.fill(fill);
                return true;
            }
            let from = ((top + y - m) * b.size.w as usize + left) * 4;
            let Some(s) = b.bgra.get(from..from + row) else {
                return false;
            };
            let (head, rest) = d.split_at_mut(side);
            let (body, tail) = rest.split_at_mut(row);
            head.as_chunks_mut::<4>().0.fill(fill);
            body.copy_from_slice(s);
            tail.as_chunks_mut::<4>().0.fill(fill);
            true
        })
    };
    // The bitmap stays locked until both are closed, and a locked bitmap cannot be read.
    let ref_closed = reference.Close();
    let buf_closed = buffer.Close();
    if !copied {
        return Err(bad());
    }
    ref_closed
        .and(buf_closed)
        .map_err(failed("ocr: unlocking the bitmap"))?;
    Ok(bitmap)
}

/// Bilinearly interpolates one output row of [`enlarge`] from two in-bounds source rows
/// using SSE2 (all four BGRA channels of each pixel in one 128-bit register, avoiding per-channel
/// `roundf` calls and per-pixel bounds checks).
#[cfg(target_arch = "x86_64")]
fn enlarge_row_sse2(
    row0: &[u8],
    row1: &[u8],
    x_map: &[(usize, usize, f32)],
    ty: f32,
    out_row: &mut [std::mem::MaybeUninit<u8>],
) {
    use std::arch::x86_64::{
        _mm_add_ps, _mm_and_ps, _mm_cmpge_ps, _mm_cvtepi32_ps, _mm_cvtsi32_si128,
        _mm_cvtsi128_si32, _mm_cvttps_epi32, _mm_mul_ps, _mm_packs_epi32, _mm_packus_epi16,
        _mm_set1_ps, _mm_setzero_si128, _mm_sub_ps, _mm_unpacklo_epi8, _mm_unpacklo_epi16,
    };
    debug_assert_eq!(out_row.len(), x_map.len() * 4);
    let p0 = row0.as_ptr();
    let p1 = row1.as_ptr();
    let mut dst = out_row.as_mut_ptr().cast::<u8>();
    // SAFETY: baseline SSE2 is always enabled on x86_64; callers verify every `x0`/`x1` byte
    // offset in `x_map` satisfies `offset + 4 <= row0.len().min(row1.len())` and `out_row.len()
    // == x_map.len() * 4`.
    unsafe {
        let zero = _mm_setzero_si128();
        let half = _mm_set1_ps(0.5);
        let vty = _mm_set1_ps(ty);
        for &(x0, x1, tx) in x_map {
            let vtx = _mm_set1_ps(tx);
            let load_f = |ptr: *const u8| {
                let px = ptr.cast::<i32>().read_unaligned();
                let v = _mm_cvtsi32_si128(px);
                let v16 = _mm_unpacklo_epi8(v, zero);
                let v32 = _mm_unpacklo_epi16(v16, zero);
                _mm_cvtepi32_ps(v32)
            };
            let a = load_f(p0.add(x0));
            let bb = load_f(p0.add(x1));
            let c = load_f(p1.add(x0));
            let d = load_f(p1.add(x1));
            let top = _mm_add_ps(a, _mm_mul_ps(_mm_sub_ps(bb, a), vtx));
            let bot = _mm_add_ps(c, _mm_mul_ps(_mm_sub_ps(d, c), vtx));
            let val = _mm_add_ps(top, _mm_mul_ps(_mm_sub_ps(bot, top), vty));
            // `0.5_f32.next_down() + 0.5` rounds up to `1.0` in IEEE-754 f32 (the unique
            // value in `[0.0, 255.0]` where `(v + 0.5) as u8 != v.round() as u8`). Zero lanes
            // below `0.5` before converting so every lane matches `f32::round` bit-for-bit.
            let ge_half = _mm_cmpge_ps(val, half);
            let biased = _mm_and_ps(_mm_add_ps(val, half), ge_half);
            let i32v = _mm_cvttps_epi32(biased);
            let i16v = _mm_packs_epi32(i32v, zero);
            let u8v = _mm_packus_epi16(i16v, zero);
            dst.cast::<i32>().write_unaligned(_mm_cvtsi128_si32(u8v));
            dst = dst.add(4);
        }
    }
}

/// The part `tile.source` of `b`, enlarged by `tile.scale` with bilinear filtering.
fn enlarge(b: &Bitmap, tile: &Tile) -> Bitmap {
    let src = tile.source;
    let s = tile.scale;
    let size = Size {
        w: ((src.width() as f32 * s).round() as u32).max(1),
        h: ((src.height() as f32 * s).round() as u32).max(1),
    };
    let max_xi = src.width().max(1) - 1;
    let max_yi = src.height().max(1) - 1;
    let (max_x, max_y) = (max_xi as f32, max_yi as f32);
    let src_left = src.left.max(0) as u32;
    let src_top = src.top.max(0) as u32;
    let inv_s = 1.0 / s;
    let x_map: Vec<(usize, usize, f32)> = (0..size.w)
        .map(|x| {
            let fx = ((x as f32 + 0.5) * inv_s - 0.5).clamp(0.0, max_x);
            let x0 = fx as u32;
            let x1 = (x0 + 1).min(max_xi);
            (
                (src_left + x0) as usize * 4,
                (src_left + x1) as usize * 4,
                fx - x0 as f32,
            )
        })
        .collect();
    let row_stride = b.size.w as usize * 4;
    let in_bounds_x = (src_left + max_xi) as usize * 4 + 4 <= row_stride;
    // Outside the bitmap, which a valid tile never reaches, reads as white.
    let pixel_on = |row: Option<&[u8]>, byte_off: usize| -> [u8; 4] {
        row.and_then(|r| r.get(byte_off..byte_off + 4)?.try_into().ok())
            .unwrap_or([255; 4])
    };
    let out_stride = size.w as usize * 4;
    let total = out_stride * size.h as usize;
    let mut bgra = Vec::with_capacity(total);
    let spare = &mut bgra.spare_capacity_mut()[..total];
    for (y, out_row) in spare.chunks_exact_mut(out_stride).enumerate() {
        let fy = ((y as f32 + 0.5) * inv_s - 0.5).clamp(0.0, max_y);
        let y0 = fy as u32;
        let y1 = (y0 + 1).min(max_yi);
        let ty = fy - y0 as f32;
        let r0 = (src_top + y0) as usize * row_stride;
        let r1 = (src_top + y1) as usize * row_stride;
        let row0 = b.bgra.get(r0..r0 + row_stride);
        let row1 = b.bgra.get(r1..r1 + row_stride);
        #[cfg(target_arch = "x86_64")]
        if in_bounds_x && let (Some(row0), Some(row1)) = (row0, row1) {
            enlarge_row_sse2(row0, row1, &x_map, ty, out_row);
            continue;
        }
        for (px, &(x0, x1, tx)) in out_row.as_chunks_mut::<4>().0.iter_mut().zip(&x_map) {
            let a = pixel_on(row0, x0);
            let bb = pixel_on(row0, x1);
            let c = pixel_on(row1, x0);
            let d = pixel_on(row1, x1);
            for k in 0..4 {
                let top = a[k] as f32 + (bb[k] as f32 - a[k] as f32) * tx;
                let bottom = c[k] as f32 + (d[k] as f32 - c[k] as f32) * tx;
                px[k].write((top + (bottom - top) * ty).round() as u8);
            }
        }
    }
    // SAFETY: every row of `spare[..total]` was initialized above (either by `enlarge_row_sse2`
    // or by writing all 4 bytes of every pixel in the fallback loop).
    unsafe { bgra.set_len(total) };
    Bitmap { size, bgra }
}

/// Turns a `windows` error into [`OcrError::Failed`] with `context`.
fn failed(context: &'static str) -> impl Fn(windows::core::Error) -> OcrError {
    move |e| OcrError::Failed(WinError::new(context, e.code().0))
}

/// The message shown to the user for `e`.
pub fn error_message(e: &OcrError) -> String {
    match e {
        OcrError::NoLanguage => "No text recognition language is installed. Add one in Windows \
                                 Settings, Time & language, Language & region, then Language \
                                 options."
            .to_string(),
        OcrError::TooSmall => "This image is too small to scan for text.".to_string(),
        OcrError::TooLarge => "This image is too large to scan for text.".to_string(),
        OcrError::Failed(_) => "Something went wrong.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::Size;

    #[test]
    fn no_language_is_an_error() {
        let white = Bitmap {
            size: Size { w: 200, h: 100 },
            bgra: vec![255; 200 * 100 * 4],
        };
        assert_eq!(
            recognise_with(Source::Borrowed(&white), || Ok(false), 1, None),
            Err(OcrError::NoLanguage)
        );
    }

    /// Lower case, every space removed.
    fn squash(s: &str) -> String {
        s.chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect()
    }

    /// The real recogniser, 4 bands: lines across the bands' edges and the middles of
    /// their overlaps come back once each, whole, top to bottom.
    #[test]
    fn lines_across_band_borders_are_read_once_in_order() {
        use snip_render::{Backend, Renderer, TextAlign, TextStyle, UI_FONT};
        let size = Size { w: 1600, h: 1200 };
        let bands = plan_bands(size, 4, OVERLAP);
        let rows: Vec<(i32, i32)> = bands
            .iter()
            .map(|t| (t.source.top, t.source.bottom))
            .collect();
        // The overlaps are 284..348, 568..632 and 852..916.
        assert_eq!(rows, [(0, 348), (284, 632), (568, 916), (852, 1200)]);
        // Each line's box is 44 px tall: these cross an overlap's middle (316, 600, 884) or
        // a band's edge (348, 632).
        let lines = [
            (40.0, "Quiet maple orchards hum softly"),
            (292.0, "Seven blue lanterns drift past"),
            (338.0, "Order 4821 ships on Tuesday"),
            (578.0, "Copper rivers fold the morning"),
            (626.0, "Garden signals answer at noon"),
            (864.0, "Silver tickets wait by the window"),
            (1100.0, "Summer planets turn the page"),
        ];
        let r = Renderer::new(Backend::Software).unwrap();
        let mut t = r.offscreen(size).unwrap();
        let mut p = t.begin().unwrap();
        p.clear([255, 255, 255, 255]);
        let style = TextStyle {
            family: UI_FONT,
            size: 32.0,
            weight: 400,
            align: TextAlign::Start,
        };
        for (top, text) in lines {
            let rect = RectF {
                left: 60.0,
                top,
                right: 1540.0,
                bottom: top + 44.0,
            };
            p.text(text, rect, &style, [0, 0, 0, 255]);
        }
        p.finish().unwrap();
        let picture = t.read_back().unwrap();

        let wanted: Vec<_> = lines.iter().map(|(_, text)| squash(text)).collect();
        let check = |label: &str, source: Source<'_>, bands, max_side| {
            let found = recognise_with(source, any_language, bands, max_side)
                .unwrap_or_else(|error| panic!("{label}: {error:?}"));
            let read: Vec<_> = found
                .lines
                .iter()
                .map(|line| {
                    let words: String = line.words.iter().map(|word| word.text.as_str()).collect();
                    squash(&words)
                })
                .collect();
            assert_eq!(read, wanted, "{label}");
        };
        check("borrowed bands", Source::Borrowed(&picture), 4, None);
        // Shared bitmaps prepare on parallel workers, including in forced multi-tile mode.
        let shared = Arc::new(picture);
        check("shared bands", Source::Shared(&shared), 4, None);
        check("shared tiles", Source::Shared(&shared), 1, Some(900));
    }

    #[test]
    fn max_image_dimension_caches_consistent_limit() {
        let first = max_image_dimension().unwrap();
        let second = max_image_dimension().unwrap();
        assert_eq!(first, second);
        assert!(first >= 1000);
    }

    #[test]
    fn enlarge_preserves_corners_and_interpolates_smoothly() {
        let mut b = Bitmap::new(Size { w: 4, h: 4 });
        for y in 0..4u32 {
            for x in 0..4u32 {
                let at = ((y * 4 + x) * 4) as usize;
                b.bgra[at..at + 4].copy_from_slice(&[(x * 80) as u8, (y * 80) as u8, 128, 255]);
            }
        }
        let tile = Tile {
            source: Rect {
                left: 1,
                top: 1,
                right: 3,
                bottom: 3,
            },
            scale: 2.0,
        };
        let big = enlarge(&b, &tile);
        assert_eq!(big.size, Size { w: 4, h: 4 });
        assert_eq!(big.pixel(0, 0), Some([80, 80, 128, 255]));
        assert_eq!(big.pixel(3, 3), Some([160, 160, 128, 255]));
        assert_eq!(big.pixel(1, 0), Some([100, 80, 128, 255]));
    }

    #[test]
    fn enlarge_sse2_matches_scalar_reference_across_scales_and_bounds() {
        let mut b = Bitmap::new(Size { w: 37, h: 19 });
        let mut seed = 0x1357_9BDFu32;
        for px in b.bgra.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *px = [
                (seed >> 24) as u8,
                (seed >> 16) as u8,
                (seed >> 8) as u8,
                seed as u8,
            ];
        }
        let reference = |tile: &Tile| -> Bitmap {
            let src = tile.source;
            let s = tile.scale;
            let size = Size {
                w: ((src.width() as f32 * s).round() as u32).max(1),
                h: ((src.height() as f32 * s).round() as u32).max(1),
            };
            let mut out = Bitmap::new(size);
            let max_xi = src.width().max(1) - 1;
            let max_yi = src.height().max(1) - 1;
            let (src_left, src_top) = (src.left.max(0) as u32, src.top.max(0) as u32);
            let inv_s = 1.0 / s;
            let px_at = |x: u32, y: u32| b.pixel(x, y).unwrap_or([255; 4]);
            for y in 0..size.h {
                let fy = ((y as f32 + 0.5) * inv_s - 0.5).clamp(0.0, max_yi as f32);
                let y0 = fy as u32;
                let y1 = (y0 + 1).min(max_yi);
                let ty = fy - y0 as f32;
                for x in 0..size.w {
                    let fx = ((x as f32 + 0.5) * inv_s - 0.5).clamp(0.0, max_xi as f32);
                    let x0 = fx as u32;
                    let x1 = (x0 + 1).min(max_xi);
                    let tx = fx - x0 as f32;
                    let a = px_at(src_left + x0, src_top + y0);
                    let bb = px_at(src_left + x1, src_top + y0);
                    let c = px_at(src_left + x0, src_top + y1);
                    let d = px_at(src_left + x1, src_top + y1);
                    let i = ((y * size.w + x) * 4) as usize;
                    for k in 0..4 {
                        let top = a[k] as f32 + (bb[k] as f32 - a[k] as f32) * tx;
                        let bot = c[k] as f32 + (d[k] as f32 - c[k] as f32) * tx;
                        out.bgra[i + k] = (top + (bot - top) * ty).round() as u8;
                    }
                }
            }
            out
        };

        let rects = [
            Rect {
                left: 0,
                top: 0,
                right: 37,
                bottom: 19,
            },
            Rect {
                left: 5,
                top: 3,
                right: 29,
                bottom: 14,
            },
            // Out-of-bounds fallback path: right/bottom past bitmap edge reads as white.
            Rect {
                left: 30,
                top: 12,
                right: 45,
                bottom: 24,
            },
        ];
        for rect in rects {
            for scale in [1.5f32, 2.0, 2.5, 3.0, 4.0] {
                let tile = Tile {
                    source: rect,
                    scale,
                };
                let got = enlarge(&b, &tile);
                let want = reference(&tile);
                assert_eq!(got.size, want.size, "{rect:?} scale={scale}");
                assert_eq!(got.bgra, want.bgra, "{rect:?} scale={scale}");
            }
        }
    }

    #[test]
    fn enlarge_matches_scalar_round_at_half_below_boundary() {
        // 4x4 opaque input with green = row-major index % 3 enlarged 10x produces an interpolated
        // value equal to `0.5_f32.next_down()` at output (5, 9), where naive `(v + 0.5) as u8`
        // rounds up to 1.0 instead of 0. Check both the SSE2 in-bounds path and the scalar path.
        let mut b = Bitmap::new(Size { w: 4, h: 4 });
        for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i % 2) as u8, (i % 3) as u8, (i * 151) as u8, 255];
        }
        let tile = Tile {
            source: Rect {
                left: 0,
                top: 0,
                right: 4,
                bottom: 4,
            },
            scale: 10.0,
        };
        let got = enlarge(&b, &tile);
        let at = (9 * 40 + 5) * 4 + 1;
        assert_eq!(got.bgra[at], 0, "output (5, 9) green must round down to 0");

        // Also trigger the out-of-bounds scalar fallback on the same 4x4 content.
        let oob_tile = Tile {
            source: Rect {
                left: 0,
                top: 0,
                right: 5,
                bottom: 4,
            },
            scale: 10.0,
        };
        let got_oob = enlarge(&b, &oob_tile);
        let at_oob = (9 * 50 + 5) * 4 + 1;
        assert_eq!(
            got_oob.bgra[at_oob], 0,
            "scalar fallback (5, 9) green must round down to 0"
        );
    }
}
