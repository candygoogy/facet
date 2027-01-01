//! Parallel, AVX2-filtered PNG encoding for large pictures.
//!
//! Splits the image into horizontal row stripes processed across [`snip_win::split_background`]. Each
//! stripe converts its own rows from premultiplied BGRA to straight RGB/RGBA, applies PNG
//! row filtering (AVX2 adaptive for saved PNGs, AVX2 Paeth for fast clipboard PNGs),
//! compresses to an independent raw RFC 1951 deflate block ending on a byte boundary
//! (`Z_SYNC_FLUSH` / empty stored block for non-final stripes, `BFINAL = 1` on the last),
//! and computes its own Adler-32 checksum. The main thread combines the checksums with
//! exact modular arithmetic and streams the stripes as standard `IDAT` chunks.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use flate2::{Compress, Compression, FlushCompress, Status};
use snip_geometry::{Bitmap, Size};

use crate::encode::{CHUNK_BYTES, Halt, to_rgb, to_rgba, valid_png_geometry};

/// Minimum pixel count to use the parallel stripe encoder (~512 x 512).
pub(crate) const PARALLEL_PIXELS: usize = 256 * 1024;
/// Minimum height so every stripe has multiple rows.
pub(crate) const MIN_PARALLEL_HEIGHT: usize = 64;
/// Number of independent row stripes for large images; more than [`snip_win::split_background`]'s
/// 4 threads so uneven content (UI + photo bands) balances dynamically.
const STRIPES: usize = 8;
/// Minimum pixel count where `fast` mode also streams stripes into `out` as they finish
/// (avoiding holding both compressed stripes and `out` on multi-hundred-MB bitmaps, while
/// keeping small/4K cancellable fast encodes free of wasted `out` growth and IDAT CRC work
/// when cancelled mid-encode).
const FAST_STREAM_PIXELS: usize = 32 * 1024 * 1024;
/// Stripes encoded per wave in callback-only `fast` mode so `stop` is polled mid-picture on
/// the caller thread without requiring `stop: Sync`.
const FAST_WAVE_STRIPES: usize = 4;
/// Rows between worker cancellation checks in atomic-stop `fast` mode.
const STOP_CHECK_ROWS: usize = 16;
/// Maximum rows batched into `flate2::Compress` at a time per stripe.
const DEFLATE_BATCH_ROWS: usize = 16;
/// Target byte budget per deflate batch so wide rows stay L2-resident and inside the small heap.
const DEFLATE_BATCH_BYTES: usize = 64 * 1024;
/// Maximum retained byte capacity per scratch buffer on an idle worker thread (fits 4K RGBA
/// row buffers and the 64 KiB deflate batch while releasing ultra-wide allocations).
const MAX_TLS_STRIPE_BUF: usize = 64 * 1024;

const ADLER_BASE: u32 = 65521;

/// Compressed raw deflate bytes, Adler-32 checksum, and uncompressed byte length for one stripe.
type StripeOut = (Vec<u8>, u32, usize);
/// A finished stripe, no output when RGB has to restart as RGBA, or failure.
type StripeResult = Result<Option<StripeOut>, ()>;

/// The fast path reuses the same row buffers without creating or resetting
/// the ~256 KiB zlib compressor.
#[derive(Default)]
struct StripeScratch {
    comp: Option<Compress>,
    prev: Vec<u8>,
    cur: Vec<u8>,
    band_filtered: Vec<u8>,
    scratch: Vec<u8>,
}

impl StripeScratch {
    fn trim_oversized(&mut self) {
        for buf in [
            &mut self.prev,
            &mut self.cur,
            &mut self.band_filtered,
            &mut self.scratch,
        ] {
            if buf.capacity() > MAX_TLS_STRIPE_BUF {
                buf.clear();
                buf.shrink_to_fit();
            }
        }
    }
}

thread_local! {
    static STRIPE_SCRATCH: RefCell<Option<StripeScratch>> = const { RefCell::new(None) };
}

struct ReturnStripeScratch(Option<StripeScratch>);

impl Drop for ReturnStripeScratch {
    fn drop(&mut self) {
        if let Some(mut state) = self.0.take() {
            state.trim_oversized();
            let _ = STRIPE_SCRATCH.try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = Some(state);
                }
            });
        }
    }
}

fn take_stripe_scratch() -> ReturnStripeScratch {
    let taken = STRIPE_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    ReturnStripeScratch(Some(taken.unwrap_or_default()))
}

pub(crate) fn parallel_size(size: Size) -> bool {
    let w = size.w as usize;
    let h = size.h as usize;
    let pixels = w.saturating_mul(h);
    h >= MIN_PARALLEL_HEIGHT && pixels >= PARALLEL_PIXELS
}

/// Streams completed stripes in order into `writer`, folding Adler-32 checksums and freeing
/// each stripe's compressed buffer immediately so the stripes and final PNG are not all live
/// at the same time.
struct StreamState<W: std::io::Write> {
    writer: png::Writer<W>,
    pending: Vec<Option<StripeOut>>,
    next_write: usize,
    adler: u32,
    stripes: usize,
}

impl<W: std::io::Write> StreamState<W> {
    fn submit(
        &mut self,
        stripe: usize,
        part: StripeOut,
        stop_atomic: Option<&AtomicBool>,
    ) -> Result<(), ()> {
        self.pending[stripe] = Some(part);
        while self.next_write < self.stripes {
            if stop_atomic.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(());
            }
            let Some((mut bytes, stripe_adler, raw_len)) = self.pending[self.next_write].take()
            else {
                break;
            };
            if raw_len > 0 {
                self.adler = adler32_combine(self.adler, stripe_adler, raw_len);
            }
            if self.next_write + 1 == self.stripes {
                bytes.extend_from_slice(&self.adler.to_be_bytes());
            }
            for chunk in bytes.chunks(CHUNK_BYTES) {
                if stop_atomic.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                    return Err(());
                }
                self.writer
                    .write_chunk(png::chunk::IDAT, chunk)
                    .map_err(|_| ())?;
            }
            self.next_write += 1;
        }
        Ok(())
    }
}

/// Trims oversized spare capacity before returning an encoded PNG (pins and clipboard cache
/// retain the returned `Vec<u8>`).
fn trim_spare(out: &mut Vec<u8>) {
    let spare = out.capacity().saturating_sub(out.len());
    if spare > (out.len() / 8).max(16 * 1024) {
        out.shrink_to_fit();
    }
}

/// Assembles deferred `fast` stripes into a PNG, checking `stop_atomic` before every `IDAT`
/// chunk and once more before returning so a late clipboard replacement aborts immediately.
fn assemble_fast_parts(
    size: Size,
    colour: png::ColorType,
    mut parts: Vec<StripeOut>,
    stop_atomic: Option<&AtomicBool>,
) -> Result<Vec<u8>, Halt> {
    if stop_atomic.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(Halt::Nothing);
    }
    append_checksum(&mut parts);

    // Sum per-stripe chunk counts after appending Adler-32 so the reservation matches the exact
    // output size (signature 8 + IHDR 25 + 12 bytes per IDAT chunk + IEND 12) with zero growth.
    let mut total_idat = 0usize;
    let mut idat_chunks = 0usize;
    for (bytes, _, _) in &parts {
        total_idat = total_idat.saturating_add(bytes.len());
        idat_chunks = idat_chunks.saturating_add(bytes.len().div_ceil(CHUNK_BYTES));
    }
    let exact_len = 45usize
        .saturating_add(total_idat)
        .saturating_add(idat_chunks.saturating_mul(12));
    let mut out = Vec::with_capacity(exact_len);
    write_parts(size, colour, parts, &mut out, stop_atomic)?;
    debug_assert_eq!(out.len(), exact_len);
    Ok(out)
}

fn write_parts(
    size: Size,
    colour: png::ColorType,
    parts: Vec<StripeOut>,
    out: impl std::io::Write,
    stop_atomic: Option<&AtomicBool>,
) -> Result<(), png::EncodingError> {
    let mut encoder = png::Encoder::new(out, size.w, size.h);
    encoder.set_color(colour);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    for (bytes, _, _) in parts {
        for chunk in bytes.chunks(CHUNK_BYTES) {
            if stop_atomic.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
            }
            writer.write_chunk(png::chunk::IDAT, chunk)?;
        }
    }
    if stop_atomic.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
    }
    writer.finish()?;
    Ok(())
}

fn append_checksum(parts: &mut [StripeOut]) {
    let mut combined_adler = 1u32;
    for &(_, adler, len) in parts.iter() {
        if len > 0 {
            combined_adler = adler32_combine(combined_adler, adler, len);
        }
    }
    if let Some(last) = parts.last_mut() {
        last.0.extend_from_slice(&combined_adler.to_be_bytes());
    }
}

/// Compressed stripes of a large edited PNG. Only the temporary file needs
/// the complete stream, so the encoder need not allocate it a second time.
pub(crate) struct FilePng {
    size: Size,
    colour: png::ColorType,
    parts: Vec<StripeOut>,
}

impl FilePng {
    pub(crate) fn encode(
        base: &Bitmap,
        edited: &crate::save::EditedPicture,
        colour: png::ColorType,
    ) -> Result<Self, Halt> {
        // EditedPicture already validated the base and the crop.
        let size = edited.size();
        let (w, h) = (size.w as usize, size.h as usize);
        let rgb = colour == png::ColorType::Rgb;
        let bpp = if rgb { 3 } else { 4 };
        let row_bytes = w.checked_mul(bpp).ok_or(Halt::Nothing)?;
        let filtered_row = row_bytes.checked_add(1).ok_or(Halt::Nothing)?;
        let stripes = save_stripes(w * h).min(h);
        let mut parts = collect_stripes(false, stripes, &|| false, None, &|s, not_opaque| {
            encode_default_stripe(
                base,
                Some(edited),
                w,
                bpp,
                row_bytes,
                filtered_row,
                s * h / stripes,
                (s + 1) * h / stripes,
                s == 0,
                s + 1 == stripes,
                rgb,
                not_opaque,
            )
        })?;
        append_checksum(&mut parts);
        Ok(Self {
            size,
            colour,
            parts,
        })
    }

    pub(crate) fn write(self, out: impl std::io::Write) -> std::io::Result<()> {
        // Keep OS errors intact for Save elsewhere. png's general io::Error
        // conversion would retain only their description.
        write_parts(self.size, self.colour, self.parts, out, None).map_err(|error| match error {
            png::EncodingError::IoError(error) => error,
            other => std::io::Error::other(other),
        })
    }
}

fn save_stripes(pixels: usize) -> usize {
    if pixels >= 2 * 1024 * 1024 {
        STRIPES
    } else {
        // Medium saves use four stripes to halve compressor setup costs.
        4
    }
}

pub(crate) fn encode_with_rows(
    b: &Bitmap,
    fast: bool,
    colour: png::ColorType,
    stop: &impl Fn() -> bool,
    stop_atomic: Option<&AtomicBool>,
    edited: Option<&crate::save::EditedPicture>,
) -> Result<Vec<u8>, Halt> {
    if !valid_png_geometry(b.size, b.bgra.len()) {
        return Err(Halt::Nothing);
    }
    let size = edited.map_or(b.size, crate::save::EditedPicture::size);
    let (w, h) = (size.w as usize, size.h as usize);
    if stop_atomic.is_some_and(|s| s.load(Ordering::Relaxed)) || stop() {
        return Err(Halt::Nothing);
    }
    let rgb = colour == png::ColorType::Rgb;
    let bpp = if rgb { 3 } else { 4 };
    let row_bytes = w.checked_mul(bpp).ok_or(Halt::Nothing)?;
    let filtered_row = row_bytes.checked_add(1).ok_or(Halt::Nothing)?;
    let pixels = w.saturating_mul(h);
    let target_stripes = if fast {
        if stop_atomic.is_none() && h >= 1024 {
            // 4 waves of 4 stripes on tall images so caller-only `stop()` callbacks poll after
            // each quarter of the picture without extra allocation overhead on smaller images.
            16
        } else {
            STRIPES
        }
    } else {
        save_stripes(pixels)
    };
    let stripes = target_stripes.min(h).max(1);
    let stream_as_ready = !fast || pixels >= FAST_STREAM_PIXELS;

    let encode = |s: usize, not_opaque: &AtomicBool| {
        let y0 = s * h / stripes;
        let y1 = (s + 1) * h / stripes;
        let is_last = s + 1 == stripes;
        if fast {
            encode_fast_stripe_rows(
                b,
                edited,
                w,
                bpp,
                row_bytes,
                filtered_row,
                y0,
                y1,
                s == 0,
                is_last,
                rgb,
                not_opaque,
                stop_atomic,
                |_| {},
            )
        } else {
            encode_default_stripe(
                b,
                edited,
                w,
                bpp,
                row_bytes,
                filtered_row,
                y0,
                y1,
                s == 0,
                is_last,
                rgb,
                not_opaque,
            )
        }
    };
    if stream_as_ready {
        let initial_cap = (pixels.saturating_mul(bpp) / 64).clamp(4096, 2 * 1024 * 1024);
        let mut out = Vec::with_capacity(initial_cap);
        {
            let mut encoder = png::Encoder::new(&mut out, size.w, size.h);
            encoder.set_color(colour);
            encoder.set_depth(png::BitDepth::Eight);
            let writer = encoder.write_header()?;
            let stream = Mutex::new(StreamState {
                writer,
                pending: (0..stripes).map(|_| None).collect(),
                next_write: 0,
                adler: 1,
                stripes,
            });
            let not_opaque = AtomicBool::new(false);
            let failed = AtomicBool::new(false);

            let run_stripe = |s: usize| {
                if not_opaque.load(Ordering::Relaxed)
                    || failed.load(Ordering::Relaxed)
                    || stop_atomic.is_some_and(|flag| flag.load(Ordering::Relaxed))
                {
                    return;
                }
                match encode(s, &not_opaque) {
                    Ok(Some(part)) => {
                        let mut guard = stream.lock().unwrap_or_else(PoisonError::into_inner);
                        if guard.submit(s, part, stop_atomic).is_err() {
                            failed.store(true, Ordering::Relaxed);
                        }
                    }
                    Ok(None) => {}
                    Err(()) => {
                        failed.store(true, Ordering::Relaxed);
                    }
                }
            };

            run_stripes(
                fast,
                stripes,
                stop,
                stop_atomic,
                &not_opaque,
                &failed,
                &run_stripe,
            )?;

            let state = stream.into_inner().unwrap_or_else(PoisonError::into_inner);
            if state.next_write != stripes
                || stop_atomic.is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                return Err(Halt::Nothing);
            }
            state.writer.finish()?;
            if stop_atomic.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err(Halt::Nothing);
            }
        }
        trim_spare(&mut out);
        return Ok(out);
    }

    // Cancellable fast encodes under `FAST_STREAM_PIXELS`: defer output allocation and IDAT
    // CRC32 until all stripes finish so cancellation pays zero assembly cost, then pre-size
    // `out` once and drop each stripe buffer immediately as its IDAT chunks are written.
    let parts = collect_stripes(fast, stripes, stop, stop_atomic, &encode)?;
    assemble_fast_parts(size, colour, parts, stop_atomic)
}

fn collect_stripes(
    fast: bool,
    stripes: usize,
    stop: &impl Fn() -> bool,
    stop_atomic: Option<&AtomicBool>,
    encode: &(dyn Fn(usize, &AtomicBool) -> StripeResult + Sync),
) -> Result<Vec<StripeOut>, Halt> {
    let not_opaque = AtomicBool::new(false);
    let failed = AtomicBool::new(false);
    let results: Vec<Mutex<Option<StripeOut>>> = (0..stripes).map(|_| Mutex::new(None)).collect();

    let run_stripe = |s: usize| {
        if not_opaque.load(Ordering::Relaxed)
            || failed.load(Ordering::Relaxed)
            || stop_atomic.is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return;
        }
        let stripe_out = encode(s, &not_opaque);
        match stripe_out {
            Ok(Some(part)) => {
                *results[s].lock().unwrap_or_else(PoisonError::into_inner) = Some(part);
            }
            Ok(None) => {}
            Err(()) => {
                failed.store(true, Ordering::Relaxed);
            }
        }
    };

    run_stripes(
        fast,
        stripes,
        stop,
        stop_atomic,
        &not_opaque,
        &failed,
        &run_stripe,
    )?;

    let mut parts = Vec::with_capacity(stripes);
    for slot in results {
        let Some(part) = slot.into_inner().unwrap_or_else(PoisonError::into_inner) else {
            return Err(Halt::Nothing);
        };
        parts.push(part);
    }
    Ok(parts)
}

fn run_stripes(
    fast: bool,
    stripes: usize,
    stop: &impl Fn() -> bool,
    stop_atomic: Option<&AtomicBool>,
    not_opaque: &AtomicBool,
    failed: &AtomicBool,
    run_stripe: &(dyn Fn(usize) + Sync),
) -> Result<(), Halt> {
    if fast && stop_atomic.is_none() {
        // Run in waves of 4 stripes so the caller thread polls `stop()` mid-encode safely;
        // poll #1 already ran before wave 0, so poll once after each completed wave.
        let mut base = 0;
        while base < stripes {
            let wave = (stripes - base).min(FAST_WAVE_STRIPES);
            if !snip_win::split_background(wave, &|i| run_stripe(base + i)) {
                return Err(Halt::Nothing);
            }
            if not_opaque.load(Ordering::Acquire) {
                return Err(Halt::NotOpaque);
            }
            if failed.load(Ordering::Acquire) || stop() {
                return Err(Halt::Nothing);
            }
            base += wave;
        }
    } else {
        if !snip_win::split_background(stripes, run_stripe) {
            return Err(Halt::Nothing);
        }
        if not_opaque.load(Ordering::Acquire) {
            return Err(Halt::NotOpaque);
        }
        if failed.load(Ordering::Acquire)
            || stop_atomic.is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(Halt::Nothing);
        }
    }
    Ok(())
}

/// Rows of the final crop. The first row in a stripe uses the same source
/// for its predecessor, even when a replacement ends at that boundary.
fn png_rows<'a>(
    b: &'a Bitmap,
    edited: Option<&'a crate::save::EditedPicture>,
    w: usize,
) -> impl Fn(usize) -> &'a [u8] {
    let stride = w * 4;
    move |y| match edited {
        Some(edited) => edited.row(y),
        None => &b.bgra[y * stride..(y + 1) * stride],
    }
}

fn convert_row(src: &[u8], dst: &mut [u8], rgb: bool, not_opaque: &AtomicBool) -> bool {
    if rgb {
        if !to_rgb(src, dst) {
            not_opaque.store(true, Ordering::Release);
            return false;
        }
    } else {
        to_rgba(src, dst);
    }
    true
}

#[allow(clippy::too_many_arguments, reason = "stripe geometry and mode flags")]
fn encode_default_stripe(
    b: &Bitmap,
    edited: Option<&crate::save::EditedPicture>,
    w: usize,
    bpp: usize,
    row_bytes: usize,
    filtered_row: usize,
    y0: usize,
    y1: usize,
    is_first: bool,
    is_last: bool,
    rgb: bool,
    not_opaque: &AtomicBool,
) -> StripeResult {
    let mut tls = take_stripe_scratch();
    let Some(state) = tls.0.as_mut() else {
        return Err(());
    };
    let comp = state
        .comp
        .get_or_insert_with(|| Compress::new(Compression::default(), false));
    comp.reset();
    state.prev.resize(row_bytes, 0);
    state.cur.resize(row_bytes, 0);
    let row = png_rows(b, edited, w);
    if y0 > 0 {
        let src = row(y0 - 1);
        if !convert_row(src, &mut state.prev, rgb, not_opaque) {
            return Ok(None);
        }
    } else {
        state.prev.fill(0);
    }

    let mut compressed = Vec::with_capacity(((y1 - y0) * filtered_row / 8).clamp(4096, 256 * 1024));
    if is_first {
        // Zlib header: CMF = 0x78 (deflate, 32K window), FLG = 0x9C (default level).
        compressed.extend_from_slice(&[0x78, 0x9C]);
    }
    let mut adler = 1u32;
    let mut raw_len = 0usize;
    let batch_rows = (DEFLATE_BATCH_BYTES / filtered_row)
        .clamp(1, DEFLATE_BATCH_ROWS)
        .min((y1 - y0).max(1));
    let batch_cap = filtered_row * batch_rows;
    state.band_filtered.clear();
    state.band_filtered.reserve(batch_cap);
    let scratch_len = row_bytes * 4;
    if state.scratch.len() < scratch_len {
        state.scratch.resize(scratch_len, 0);
    }

    for y in y0..y1 {
        if not_opaque.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let src = row(y);
        if y > 0 && src == row(y - 1) {
            // Identical BGRA row: guaranteed opaque if `prev` was, and PNG Up (type 2) is all
            // zeros with SAD 0, so we skip colour conversion, all four filters, and swapping.
            state.band_filtered.push(2);
            state
                .band_filtered
                .resize(state.band_filtered.len() + row_bytes, 0);
        } else {
            if !convert_row(src, &mut state.cur, rgb, not_opaque) {
                return Ok(None);
            }
            let (ftype, off) = filter_adaptive(
                bpp,
                &state.prev,
                &state.cur,
                &mut state.scratch[..scratch_len],
            );
            state.band_filtered.push(ftype);
            state
                .band_filtered
                .extend_from_slice(&state.scratch[off..off + row_bytes]);
            std::mem::swap(&mut state.prev, &mut state.cur);
        }

        if state.band_filtered.len() >= batch_cap || y + 1 == y1 {
            adler = adler32(adler, &state.band_filtered);
            raw_len += state.band_filtered.len();
            let flush = if y + 1 == y1 {
                if is_last {
                    FlushCompress::Finish
                } else {
                    FlushCompress::Sync
                }
            } else {
                FlushCompress::None
            };
            compress_chunk(comp, &state.band_filtered, &mut compressed, flush)?;
            state.band_filtered.clear();
            if y + 1 < y1 {
                snip_win::wait_if_copy_active();
            }
        }
    }
    Ok(Some((compressed, adler, raw_len)))
}

#[allow(clippy::too_many_arguments, reason = "stripe geometry and mode flags")]
#[inline(always)]
fn encode_fast_stripe_rows(
    b: &Bitmap,
    edited: Option<&crate::save::EditedPicture>,
    w: usize,
    bpp: usize,
    row_bytes: usize,
    filtered_row: usize,
    y0: usize,
    y1: usize,
    is_first: bool,
    is_last: bool,
    rgb: bool,
    not_opaque: &AtomicBool,
    stop_atomic: Option<&AtomicBool>,
    mut on_row: impl FnMut(usize),
) -> StripeResult {
    let tables = fast_huff_tables();
    let mut tls = take_stripe_scratch();
    let Some(state) = tls.0.as_mut() else {
        return Err(());
    };
    state.prev.resize(row_bytes, 0);
    state.cur.resize(row_bytes, 0);
    state.band_filtered.resize(filtered_row, 0);
    let row = png_rows(b, edited, w);
    if y0 > 0 {
        let src = row(y0 - 1);
        if !convert_row(src, &mut state.prev, rgb, not_opaque) {
            return Ok(None);
        }
    } else {
        state.prev.fill(0);
    }

    let mut compressed = Vec::with_capacity(((y1 - y0) * filtered_row / 4).max(4096));
    if is_first {
        // Zlib header: CMF = 0x78 (deflate, 32K window), FLG = 0x01 (fastest level).
        compressed.extend_from_slice(&[0x78, 0x01]);
    }
    let mut bw = FastBitWriter::start(
        &mut compressed,
        if is_last {
            &tables.header_final
        } else {
            &tables.header_cont
        },
    );
    let mut adler = 1u32;
    let mut raw_len = 0usize;
    state.band_filtered[0] = 4; // PNG filter type 4 = Paeth.

    for y in y0..y1 {
        if (y - y0).is_multiple_of(STOP_CHECK_ROWS)
            && (not_opaque.load(Ordering::Relaxed)
                || stop_atomic.is_some_and(|flag| flag.load(Ordering::Relaxed)))
        {
            return Ok(None);
        }
        let src = row(y);
        if y > 0 && src == row(y - 1) {
            // Identical BGRA row: guaranteed opaque if `prev` was, and PNG Paeth (type 4) on
            // identical rows is `[4, 0, ..., 0]` byte-for-byte, so skip colour conversion,
            // filtering, and full-row checksum/bit-scan loops.
            adler = adler32_paeth_zero_row(adler, row_bytes);
            raw_len += filtered_row;
            bw.write_bits(u64::from(tables.codes[4]), tables.lens[4]);
            bw.write_zero_run(row_bytes, tables);
        } else {
            if !convert_row(src, &mut state.cur, rgb, not_opaque) {
                return Ok(None);
            }
            filter_paeth(bpp, &state.prev, &state.cur, &mut state.band_filtered[1..]);
            adler = adler32(adler, &state.band_filtered);
            raw_len += filtered_row;
            bw.write_data(&state.band_filtered, tables);
            std::mem::swap(&mut state.prev, &mut state.cur);
        }
        on_row(y);
    }
    bw.finish(is_last, tables);
    Ok(Some((compressed, adler, raw_len)))
}

fn compress_chunk(
    comp: &mut Compress,
    input: &[u8],
    out: &mut Vec<u8>,
    flush: FlushCompress,
) -> Result<(), ()> {
    let mut offset = 0;
    loop {
        if out.len() == out.capacity() {
            out.reserve(64 * 1024);
        }
        let before_in = comp.total_in();
        let before_out = comp.total_out();
        let status = comp
            .compress_vec(&input[offset..], out, flush)
            .map_err(|_| ())?;
        offset += (comp.total_in() - before_in) as usize;
        let produced = (comp.total_out() - before_out) as usize;
        match flush {
            FlushCompress::None => {
                if offset >= input.len() {
                    return Ok(());
                }
            }
            FlushCompress::Sync => {
                if offset >= input.len()
                    && (produced == 0 || (status == Status::Ok && out.len() < out.capacity()))
                {
                    return Ok(());
                }
            }
            FlushCompress::Finish => {
                if status == Status::StreamEnd {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
    }
}

// =========================================================================
// Adler-32 (AVX2 + scalar) and modular combination
// =========================================================================

fn adler32(adler: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: runtime-checked AVX2 support above.
        return unsafe { adler32_avx2(adler, data) };
    }
    adler32_scalar(adler, data)
}

fn adler32_scalar(adler: u32, data: &[u8]) -> u32 {
    let mut s1 = adler & 0xffff;
    let mut s2 = (adler >> 16) & 0xffff;
    for chunk in data.chunks(5552) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= ADLER_BASE;
        s2 %= ADLER_BASE;
    }
    (s2 << 16) | s1
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn adler32_avx2(adler: u32, data: &[u8]) -> u32 {
    use std::arch::x86_64::{
        __m256i, _mm256_add_epi32, _mm256_loadu_si256, _mm256_madd_epi16, _mm256_maddubs_epi16,
        _mm256_sad_epu8, _mm256_set1_epi16, _mm256_setr_epi8, _mm256_setzero_si256,
        _mm256_storeu_si256,
    };

    let mut s1 = adler & 0xffff;
    let mut s2 = (adler >> 16) & 0xffff;
    let zero = _mm256_setzero_si256();
    let ones_16 = _mm256_set1_epi16(1);
    let weights = _mm256_setr_epi8(
        32, 31, 30, 29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 19, 18, 17, 16, 15, 14, 13, 12, 11, 10,
        9, 8, 7, 6, 5, 4, 3, 2, 1,
    );

    let mut rest = data;
    while rest.len() >= 32 {
        // 173 * 32 = 5536 <= 5552 (NMAX): no 32-bit lane can overflow before reducing mod 65521.
        let blocks = (rest.len() / 32).min(173);
        let mut vs1 = zero;
        let mut vs1_prev_sum = zero;
        let mut vs2 = zero;
        let ptr = rest.as_ptr();
        for k in 0..blocks {
            // SAFETY: `k < blocks` ensures `k * 32 + 32 <= rest.len()`.
            let v = unsafe { _mm256_loadu_si256(ptr.add(k * 32).cast::<__m256i>()) };
            vs1_prev_sum = _mm256_add_epi32(vs1_prev_sum, vs1);
            let sad = _mm256_sad_epu8(v, zero);
            vs1 = _mm256_add_epi32(vs1, sad);
            let w16 = _mm256_maddubs_epi16(v, weights);
            let w32 = _mm256_madd_epi16(w16, ones_16);
            vs2 = _mm256_add_epi32(vs2, w32);
        }
        let mut a_s1 = [0u32; 8];
        let mut a_prev = [0u32; 8];
        let mut a_s2 = [0u32; 8];
        // SAFETY: 32-byte unaligned stores into live `[u32; 8]` locals.
        unsafe {
            _mm256_storeu_si256(a_s1.as_mut_ptr().cast::<__m256i>(), vs1);
            _mm256_storeu_si256(a_prev.as_mut_ptr().cast::<__m256i>(), vs1_prev_sum);
            _mm256_storeu_si256(a_s2.as_mut_ptr().cast::<__m256i>(), vs2);
        }
        let sum_s1 = a_s1[0] + a_s1[2] + a_s1[4] + a_s1[6];
        let sum_prev = a_prev[0] + a_prev[2] + a_prev[4] + a_prev[6];
        let sum_w: u32 = a_s2.iter().sum();

        s2 = s2
            .wrapping_add(s1.wrapping_mul((blocks * 32) as u32))
            .wrapping_add(sum_prev.wrapping_mul(32))
            .wrapping_add(sum_w);
        s1 = s1.wrapping_add(sum_s1);
        s1 %= ADLER_BASE;
        s2 %= ADLER_BASE;
        rest = &rest[blocks * 32..];
    }
    if !rest.is_empty() {
        for &b in rest {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= ADLER_BASE;
        s2 %= ADLER_BASE;
    }
    (s2 << 16) | s1
}

/// Updates `adler` for an identical Paeth-filtered row (`[4, 0, ..., 0]` with `row_bytes` zeros)
/// in O(1) modular arithmetic.
#[inline]
fn adler32_paeth_zero_row(adler: u32, row_bytes: usize) -> u32 {
    let mut s1 = (adler & 0xffff) + 4;
    if s1 >= ADLER_BASE {
        s1 -= ADLER_BASE;
    }
    let mut s2 = ((adler >> 16) & 0xffff) + s1;
    if s2 >= ADLER_BASE {
        s2 -= ADLER_BASE;
    }
    let rem = (row_bytes % ADLER_BASE as usize) as u64;
    let s2 = ((u64::from(s2) + rem * u64::from(s1)) % u64::from(ADLER_BASE)) as u32;
    (s2 << 16) | s1
}

/// Combines the Adler-32 checksums of two contiguous slices where the second has length `len2`.
fn adler32_combine(adler1: u32, adler2: u32, len2: usize) -> u32 {
    let rem = (len2 % ADLER_BASE as usize) as u32;
    let mut sum1 = adler1 & 0xffff;
    let mut sum2 = (rem * sum1) % ADLER_BASE;
    sum1 += (adler2 & 0xffff) + ADLER_BASE - 1;
    sum2 += ((adler1 >> 16) & 0xffff) + ((adler2 >> 16) & 0xffff) + ADLER_BASE - rem;
    if sum1 >= ADLER_BASE {
        sum1 -= ADLER_BASE;
    }
    if sum1 >= ADLER_BASE {
        sum1 -= ADLER_BASE;
    }
    if sum2 >= (ADLER_BASE << 1) {
        sum2 -= ADLER_BASE << 1;
    }
    if sum2 >= ADLER_BASE {
        sum2 -= ADLER_BASE;
    }
    sum1 | (sum2 << 16)
}

// =========================================================================
// PNG row filters: Paeth and single-pass Adaptive (AVX2 + scalar)
// =========================================================================

/// Unsigned 8-bit Paeth predictor (FPNGE formulation), identical to RFC 2083 Paeth for all
/// `256^3` `(a, b, c)` triples.
#[inline]
fn paeth_scalar(a: u8, b: u8, c: u8) -> u8 {
    let pa = b.abs_diff(c);
    let pb = a.abs_diff(c);
    let pc = if (a < c) == (c < b) {
        pa.abs_diff(pb)
    } else {
        255
    };
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn filter_paeth(bpp: usize, prev: &[u8], cur: &[u8], out: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: runtime-checked AVX2 support above.
        unsafe { filter_paeth_avx2(bpp, prev, cur, out) };
        return;
    }
    filter_paeth_scalar(bpp, prev, cur, out);
}

fn filter_paeth_scalar(bpp: usize, prev: &[u8], cur: &[u8], out: &mut [u8]) {
    let len = cur.len();
    for i in 0..bpp.min(len) {
        out[i] = cur[i].wrapping_sub(prev[i]);
    }
    for i in bpp..len {
        out[i] = cur[i].wrapping_sub(paeth_scalar(cur[i - bpp], prev[i], prev[i - bpp]));
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_paeth_avx2(bpp: usize, prev: &[u8], cur: &[u8], out: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_blendv_epi8, _mm256_cmpeq_epi8, _mm256_cmpgt_epi8, _mm256_loadu_si256,
        _mm256_max_epu8, _mm256_min_epu8, _mm256_set1_epi8, _mm256_storeu_si256, _mm256_sub_epi8,
        _mm256_xor_si256,
    };

    let len = cur.len().min(prev.len()).min(out.len());
    for i in 0..bpp.min(len) {
        out[i] = cur[i].wrapping_sub(prev[i]);
    }
    if len <= bpp {
        return;
    }
    let sign = _mm256_set1_epi8(-128i8);
    let all_ff = _mm256_set1_epi8(-1i8);
    let mut i = bpp;
    let cur_ptr = cur.as_ptr();
    let prev_ptr = prev.as_ptr();
    let out_ptr = out.as_mut_ptr();
    while i + 32 <= len {
        // SAFETY: `bpp <= i` and `i + 32 <= len <= cur/prev/out.len()`, so `i - bpp + 32 <= len`.
        unsafe {
            let x = _mm256_loadu_si256(cur_ptr.add(i).cast::<__m256i>());
            let a = _mm256_loadu_si256(cur_ptr.add(i - bpp).cast::<__m256i>());
            let b = _mm256_loadu_si256(prev_ptr.add(i).cast::<__m256i>());
            let c = _mm256_loadu_si256(prev_ptr.add(i - bpp).cast::<__m256i>());

            let pa = _mm256_sub_epi8(_mm256_max_epu8(b, c), _mm256_min_epu8(b, c));
            let pb = _mm256_sub_epi8(_mm256_max_epu8(a, c), _mm256_min_epu8(a, c));
            let a_s = _mm256_xor_si256(a, sign);
            let b_s = _mm256_xor_si256(b, sign);
            let c_s = _mm256_xor_si256(c, sign);
            let between =
                _mm256_cmpeq_epi8(_mm256_cmpgt_epi8(c_s, a_s), _mm256_cmpgt_epi8(b_s, c_s));
            let pc_diff = _mm256_sub_epi8(_mm256_max_epu8(pa, pb), _mm256_min_epu8(pa, pb));
            let pc = _mm256_blendv_epi8(all_ff, pc_diff, between);

            let min_ab = _mm256_min_epu8(pa, pb);
            let use_a = _mm256_cmpeq_epi8(min_ab, pa);
            let ab = _mm256_blendv_epi8(b, a, use_a);
            let use_ab = _mm256_cmpeq_epi8(_mm256_min_epu8(min_ab, pc), min_ab);
            let pred = _mm256_blendv_epi8(c, ab, use_ab);

            _mm256_storeu_si256(out_ptr.add(i).cast::<__m256i>(), _mm256_sub_epi8(x, pred));
        }
        i += 32;
    }
    while i < len {
        out[i] = cur[i].wrapping_sub(paeth_scalar(cur[i - bpp], prev[i], prev[i - bpp]));
        i += 1;
    }
}

/// Evaluates `Up`, `Sub`, `Avg`, and `Paeth` in a single pass into `scratch` (`4 * cur.len()`
/// bytes) and returns `(filter_type, byte_offset_in_scratch)` for the minimum-SAD winner.
fn filter_adaptive(bpp: usize, prev: &[u8], cur: &[u8], scratch: &mut [u8]) -> (u8, usize) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: runtime-checked AVX2 support above.
        return unsafe { filter_adaptive_avx2(bpp, prev, cur, scratch) };
    }
    filter_adaptive_scalar(bpp, prev, cur, scratch)
}

#[inline]
fn abs_signed_u8(d: u8) -> u64 {
    u64::from(d.min(d.wrapping_neg()))
}

fn filter_adaptive_scalar(bpp: usize, prev: &[u8], cur: &[u8], scratch: &mut [u8]) -> (u8, usize) {
    let len = cur.len();
    let (s_up, rest) = scratch.split_at_mut(len);
    let (s_sub, rest) = rest.split_at_mut(len);
    let (s_avg, rest) = rest.split_at_mut(len);
    let s_paeth = &mut rest[..len];

    let (mut c_up, mut c_sub, mut c_avg, mut c_paeth) = (0u64, 0u64, 0u64, 0u64);
    for i in 0..bpp.min(len) {
        let x = cur[i];
        let b = prev[i];
        let d_up = x.wrapping_sub(b);
        let d_sub = x;
        let d_avg = x.wrapping_sub(b >> 1);
        s_up[i] = d_up;
        s_sub[i] = d_sub;
        s_avg[i] = d_avg;
        s_paeth[i] = d_up;
        c_up += abs_signed_u8(d_up);
        c_sub += abs_signed_u8(d_sub);
        c_avg += abs_signed_u8(d_avg);
        c_paeth += abs_signed_u8(d_up);
    }
    for i in bpp..len {
        let x = cur[i];
        let a = cur[i - bpp];
        let b = prev[i];
        let c = prev[i - bpp];
        let d_up = x.wrapping_sub(b);
        let d_sub = x.wrapping_sub(a);
        let d_avg = x.wrapping_sub(((u16::from(a) + u16::from(b)) >> 1) as u8);
        let d_paeth = x.wrapping_sub(paeth_scalar(a, b, c));
        s_up[i] = d_up;
        s_sub[i] = d_sub;
        s_avg[i] = d_avg;
        s_paeth[i] = d_paeth;
        c_up += abs_signed_u8(d_up);
        c_sub += abs_signed_u8(d_sub);
        c_avg += abs_signed_u8(d_avg);
        c_paeth += abs_signed_u8(d_paeth);
    }
    pick_best_filter(len, c_up, c_sub, c_avg, c_paeth)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_adaptive_avx2(
    bpp: usize,
    prev: &[u8],
    cur: &[u8],
    scratch: &mut [u8],
) -> (u8, usize) {
    use std::arch::x86_64::{
        __m256i, _mm256_add_epi64, _mm256_and_si256, _mm256_avg_epu8, _mm256_blendv_epi8,
        _mm256_cmpeq_epi8, _mm256_cmpgt_epi8, _mm256_loadu_si256, _mm256_max_epu8, _mm256_min_epu8,
        _mm256_sad_epu8, _mm256_set1_epi8, _mm256_setzero_si256, _mm256_storeu_si256,
        _mm256_sub_epi8, _mm256_xor_si256,
    };

    let len = cur.len().min(prev.len()).min(scratch.len() / 4);
    let (s_up, rest) = scratch.split_at_mut(len);
    let (s_sub, rest) = rest.split_at_mut(len);
    let (s_avg, rest) = rest.split_at_mut(len);
    let s_paeth = &mut rest[..len];

    let zero = _mm256_setzero_si256();
    let ones = _mm256_set1_epi8(1);
    let sign = _mm256_set1_epi8(-128i8);
    let all_ff = _mm256_set1_epi8(-1i8);

    let (mut c_up, mut c_sub, mut c_avg, mut c_paeth) = (0u64, 0u64, 0u64, 0u64);
    for i in 0..bpp.min(len) {
        let x = cur[i];
        let b = prev[i];
        let d_up = x.wrapping_sub(b);
        let d_sub = x;
        let d_avg = x.wrapping_sub(b >> 1);
        s_up[i] = d_up;
        s_sub[i] = d_sub;
        s_avg[i] = d_avg;
        s_paeth[i] = d_up;
        c_up += abs_signed_u8(d_up);
        c_sub += abs_signed_u8(d_sub);
        c_avg += abs_signed_u8(d_avg);
        c_paeth += abs_signed_u8(d_up);
    }

    let (mut v_up, mut v_sub, mut v_avg, mut v_paeth) = (zero, zero, zero, zero);
    let mut i = bpp;
    let cur_ptr = cur.as_ptr();
    let prev_ptr = prev.as_ptr();
    let p_up = s_up.as_mut_ptr();
    let p_sub = s_sub.as_mut_ptr();
    let p_avg = s_avg.as_mut_ptr();
    let p_paeth = s_paeth.as_mut_ptr();

    while i + 32 <= len {
        // SAFETY: `bpp <= i` and `i + 32 <= len` for `cur`, `prev`, and all four scratch slices.
        unsafe {
            let x = _mm256_loadu_si256(cur_ptr.add(i).cast::<__m256i>());
            let a = _mm256_loadu_si256(cur_ptr.add(i - bpp).cast::<__m256i>());
            let b = _mm256_loadu_si256(prev_ptr.add(i).cast::<__m256i>());
            let c = _mm256_loadu_si256(prev_ptr.add(i - bpp).cast::<__m256i>());

            let d_up = _mm256_sub_epi8(x, b);
            _mm256_storeu_si256(p_up.add(i).cast::<__m256i>(), d_up);
            v_up = _mm256_add_epi64(
                v_up,
                _mm256_sad_epu8(_mm256_min_epu8(d_up, _mm256_sub_epi8(zero, d_up)), zero),
            );

            let d_sub = _mm256_sub_epi8(x, a);
            _mm256_storeu_si256(p_sub.add(i).cast::<__m256i>(), d_sub);
            v_sub = _mm256_add_epi64(
                v_sub,
                _mm256_sad_epu8(_mm256_min_epu8(d_sub, _mm256_sub_epi8(zero, d_sub)), zero),
            );

            // `floor((a + b) / 2) = avg_epu8(a, b) - ((a ^ b) & 1)`.
            let pred_avg = _mm256_sub_epi8(
                _mm256_avg_epu8(a, b),
                _mm256_and_si256(_mm256_xor_si256(a, b), ones),
            );
            let d_avg = _mm256_sub_epi8(x, pred_avg);
            _mm256_storeu_si256(p_avg.add(i).cast::<__m256i>(), d_avg);
            v_avg = _mm256_add_epi64(
                v_avg,
                _mm256_sad_epu8(_mm256_min_epu8(d_avg, _mm256_sub_epi8(zero, d_avg)), zero),
            );

            let pa = _mm256_sub_epi8(_mm256_max_epu8(b, c), _mm256_min_epu8(b, c));
            let pb = _mm256_sub_epi8(_mm256_max_epu8(a, c), _mm256_min_epu8(a, c));
            let a_s = _mm256_xor_si256(a, sign);
            let b_s = _mm256_xor_si256(b, sign);
            let c_s = _mm256_xor_si256(c, sign);
            let between =
                _mm256_cmpeq_epi8(_mm256_cmpgt_epi8(c_s, a_s), _mm256_cmpgt_epi8(b_s, c_s));
            let pc_diff = _mm256_sub_epi8(_mm256_max_epu8(pa, pb), _mm256_min_epu8(pa, pb));
            let pc = _mm256_blendv_epi8(all_ff, pc_diff, between);
            let min_ab = _mm256_min_epu8(pa, pb);
            let use_a = _mm256_cmpeq_epi8(min_ab, pa);
            let ab = _mm256_blendv_epi8(b, a, use_a);
            let use_ab = _mm256_cmpeq_epi8(_mm256_min_epu8(min_ab, pc), min_ab);
            let pred_paeth = _mm256_blendv_epi8(c, ab, use_ab);
            let d_paeth = _mm256_sub_epi8(x, pred_paeth);
            _mm256_storeu_si256(p_paeth.add(i).cast::<__m256i>(), d_paeth);
            v_paeth = _mm256_add_epi64(
                v_paeth,
                _mm256_sad_epu8(
                    _mm256_min_epu8(d_paeth, _mm256_sub_epi8(zero, d_paeth)),
                    zero,
                ),
            );
        }
        i += 32;
    }

    let hsum = |v: __m256i| -> u64 {
        let mut lanes = [0u64; 4];
        // SAFETY: 32-byte store into a live `[u64; 4]` local.
        unsafe { _mm256_storeu_si256(lanes.as_mut_ptr().cast::<__m256i>(), v) };
        lanes[0] + lanes[1] + lanes[2] + lanes[3]
    };
    c_up += hsum(v_up);
    c_sub += hsum(v_sub);
    c_avg += hsum(v_avg);
    c_paeth += hsum(v_paeth);

    while i < len {
        let x = cur[i];
        let a = cur[i - bpp];
        let b = prev[i];
        let c = prev[i - bpp];
        let d_up = x.wrapping_sub(b);
        let d_sub = x.wrapping_sub(a);
        let d_avg = x.wrapping_sub(((u16::from(a) + u16::from(b)) >> 1) as u8);
        let d_paeth = x.wrapping_sub(paeth_scalar(a, b, c));
        s_up[i] = d_up;
        s_sub[i] = d_sub;
        s_avg[i] = d_avg;
        s_paeth[i] = d_paeth;
        c_up += abs_signed_u8(d_up);
        c_sub += abs_signed_u8(d_sub);
        c_avg += abs_signed_u8(d_avg);
        c_paeth += abs_signed_u8(d_paeth);
        i += 1;
    }

    pick_best_filter(len, c_up, c_sub, c_avg, c_paeth)
}

#[inline]
fn pick_best_filter(len: usize, c_up: u64, c_sub: u64, c_avg: u64, c_paeth: u64) -> (u8, usize) {
    let mut best_cost = c_up;
    let mut best = (2u8, 0usize); // Up
    if c_sub < best_cost {
        best_cost = c_sub;
        best = (1, len); // Sub
    }
    if c_avg < best_cost {
        best_cost = c_avg;
        best = (3, len * 2); // Avg
    }
    if c_paeth < best_cost {
        best = (4, len * 3); // Paeth
    }
    best
}

// =========================================================================
// Fast RFC 1951 zero-RLE PNG Huffman encoder (fixed canonical dynamic tree)
// =========================================================================

struct FastHuffTables {
    codes: [u16; 286],
    lens: [u8; 286],
    header_cont: (Vec<u8>, u64, u8),
    header_final: (Vec<u8>, u64, u8),
}

/// RFC 1951 length symbol table for match lengths `3..=258` (indexed by `len - 3`):
/// `(symbol 257..=285, extra_bits 0..=5, extra_value)`.
const LEN_TABLE: [(u16, u8, u8); 256] = {
    let base: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    let extra: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    let mut out = [(0u16, 0u8, 0u8); 256];
    let mut sym = 0usize;
    while sym < 29 {
        let lo = base[sym] as usize;
        let hi = if sym == 28 {
            258
        } else {
            (base[sym + 1] - 1) as usize
        };
        let mut l = lo;
        while l <= hi {
            out[l - 3] = ((257 + sym) as u16, extra[sym], (l - lo) as u8);
            l += 1;
        }
        sym += 1;
    }
    out
};

/// Builds LSB-first canonical RFC 1951 Huffman codes from symbol code lengths.
fn build_canonical_codes(lens: &[u8]) -> Vec<u16> {
    let max_bits = lens.iter().copied().max().unwrap_or(0) as usize;
    let mut bl_count = [0u16; 16];
    for &l in lens {
        if l > 0 {
            bl_count[l as usize] += 1;
        }
    }
    let mut next_code = [0u16; 16];
    let mut code = 0u16;
    for bits in 1..=max_bits {
        code = (code + bl_count[bits - 1]) << 1;
        next_code[bits] = code;
    }
    lens.iter()
        .map(|&l| {
            if l == 0 {
                0
            } else {
                let c = next_code[l as usize];
                next_code[l as usize] += 1;
                c.reverse_bits() >> (16 - l)
            }
        })
        .collect()
}

/// Emits a dynamic Huffman block header (RFC 1951 section 3.2.7) for `lit_lens` and a
/// single distance-1 symbol, returning `(whole_bytes, trailing_bits, trailing_bit_count)`.
fn encode_dynamic_header(lit_lens: &[u8; 286], bfinal: bool) -> (Vec<u8>, u64, u8) {
    // Only lengths `{1, 3, 5, 6, 7, 8, 9, 10}` plus RLE symbol 16 appear: 9 symbols total.
    // Canonical code-length tree (Kraft sum = 16 at max length 4):
    //   len 3 (weight 2): 7 symbols `{3, 5, 6, 7, 8, 9, 10}` -> 14
    //   len 4 (weight 1): 2 symbols `{1, 16}`                ->  2
    let mut cl_lens = [0u8; 19];
    for sym in [3usize, 5, 6, 7, 8, 9, 10] {
        cl_lens[sym] = 3;
    }
    cl_lens[1] = 4;
    cl_lens[16] = 4;
    let cl_codes = build_canonical_codes(&cl_lens);
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut hclen = 19usize;
    while hclen > 4 && cl_lens[CL_ORDER[hclen - 1]] == 0 {
        hclen -= 1;
    }

    let mut out = Vec::with_capacity(128);
    let mut buf = 0u64;
    let mut nbits = 0u8;
    let mut put = |bits: u64, n: u8| {
        buf |= bits << nbits;
        nbits += n;
        while nbits >= 8 {
            out.push(buf as u8);
            buf >>= 8;
            nbits -= 8;
        }
    };

    put(u64::from(bfinal), 1);
    put(0b10, 2);
    // HLIT = 286 - 257 = 29, HDIST = 1 - 1 = 0, HCLEN = hclen - 4.
    put(29, 5);
    put(0, 5);
    put((hclen - 4) as u64, 4);
    for &sym in &CL_ORDER[..hclen] {
        put(u64::from(cl_lens[sym]), 3);
    }

    let mut all = [0u8; 287];
    all[..286].copy_from_slice(lit_lens);
    all[286] = 1; // Single distance symbol 0 (distance = 1) has length 1 (code 0).
    let mut i = 0;
    while i < all.len() {
        let v = all[i] as usize;
        put(u64::from(cl_codes[v]), cl_lens[v]);
        i += 1;
        let mut rep = 0usize;
        while i + rep < all.len() && all[i + rep] as usize == v {
            rep += 1;
        }
        while rep >= 3 {
            let take = rep.min(6);
            put(u64::from(cl_codes[16]), cl_lens[16]);
            put((take - 3) as u64, 2);
            i += take;
            rep -= take;
        }
    }
    (out, buf, nbits)
}

fn fast_huff_tables() -> &'static FastHuffTables {
    static TABLES: OnceLock<FastHuffTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        // Laplace-shaped canonical table for Paeth-filtered PNG bytes (max 10 bits, Kraft = 1024):
        //   len  3 (w=128):   1 sym  (0)                               -> 128
        //   len  5 (w= 32):   2 syms (1, 255)                          ->  64
        //   len  6 (w= 16):   6 syms (2..=4, 252..=254)                ->  96
        //   len  7 (w=  8):  21 syms (5..=14, 242..=251, 285)          -> 168
        //   len  8 (w=  4):  48 syms (15..=38, 218..=241)              -> 192
        //   len  9 (w=  2): 168 syms (39..=118, 138..=217, 257..=264)  -> 336
        //   len 10 (w=  1):  40 syms (119..=137, 256, 265..=284)       ->  40
        let mut lens = [10u8; 286];
        lens[0] = 3;
        lens[1] = 5;
        lens[255] = 5;
        for s in (2..=4).chain(252..=254) {
            lens[s] = 6;
        }
        for s in (5..=14).chain(242..=251) {
            lens[s] = 7;
        }
        lens[285] = 7;
        for s in (15..=38).chain(218..=241) {
            lens[s] = 8;
        }
        for s in (39..=118).chain(138..=217).chain(257..=264) {
            lens[s] = 9;
        }
        debug_assert_eq!(lens.iter().map(|&l| 1u32 << (10 - l)).sum::<u32>(), 1024);

        let codes_vec = build_canonical_codes(&lens);
        let mut codes = [0u16; 286];
        codes.copy_from_slice(&codes_vec);
        let header_cont = encode_dynamic_header(&lens, false);
        let header_final = encode_dynamic_header(&lens, true);
        FastHuffTables {
            codes,
            lens,
            header_cont,
            header_final,
        }
    })
}

struct FastBitWriter<'a> {
    out: &'a mut Vec<u8>,
    buf: u64,
    nbits: u8,
}

impl<'a> FastBitWriter<'a> {
    #[inline]
    fn start(out: &'a mut Vec<u8>, header: &(Vec<u8>, u64, u8)) -> Self {
        out.extend_from_slice(&header.0);
        Self {
            out,
            buf: header.1,
            nbits: header.2,
        }
    }

    #[inline(always)]
    fn write_bits(&mut self, bits: u64, n: u8) {
        debug_assert!(n <= 64);
        self.buf |= bits << self.nbits;
        self.nbits += n;
        if self.nbits >= 64 {
            self.out.extend_from_slice(&self.buf.to_le_bytes());
            self.nbits -= 64;
            self.buf = bits.checked_shr(u32::from(n - self.nbits)).unwrap_or(0);
        }
    }

    #[inline(always)]
    fn write_zero_run(&mut self, mut run: usize, t: &FastHuffTables) {
        debug_assert_eq!(t.codes[0], 0);
        self.write_bits(0, t.lens[0]);
        run -= 1;
        let c285 = u64::from(t.codes[285]);
        let l285 = t.lens[285] + 1; // +1 zero bit for distance = 1.
        while run >= 258 {
            self.write_bits(c285, l285);
            run -= 258;
        }
        if run >= 4 {
            let (sym, extra_bits, extra_val) = LEN_TABLE[run - 3];
            let c = u64::from(t.codes[sym as usize]);
            let l = t.lens[sym as usize];
            let combined = c | (u64::from(extra_val) << l);
            self.write_bits(combined, l + extra_bits + 1);
        } else if run > 0 {
            self.write_bits(0, run as u8 * t.lens[0]);
        }
    }

    fn write_data(&mut self, data: &[u8], t: &FastHuffTables) {
        self.write_data_with_run(0, data, t);
    }

    fn write_data_with_run(&mut self, mut run: usize, data: &[u8], t: &FastHuffTables) {
        let (chunks, rem) = data.as_chunks::<8>();
        for chunk in chunks {
            let word = u64::from_le_bytes(*chunk);
            if word == 0 {
                run += 8;
                continue;
            }
            if run > 0 {
                let extra = (word.trailing_zeros() / 8) as usize;
                self.write_zero_run(run + extra, t);
                run = 0;
                if extra > 0 {
                    let lead = (word.leading_zeros() / 8) as usize;
                    for &b in &chunk[extra..8 - lead] {
                        self.write_bits(u64::from(t.codes[b as usize]), t.lens[b as usize]);
                    }
                    run = lead;
                    continue;
                }
            }
            let lead = (word.leading_zeros() / 8) as usize;
            if lead > 0 {
                for &b in &chunk[..8 - lead] {
                    self.write_bits(u64::from(t.codes[b as usize]), t.lens[b as usize]);
                }
                run = lead;
                continue;
            }
            // Batch 4 + 4 literals (max 4 * 10 = 40 bits each).
            let b0 = chunk[0] as usize;
            let b1 = chunk[1] as usize;
            let b2 = chunk[2] as usize;
            let b3 = chunk[3] as usize;
            let l0 = t.lens[b0];
            let l1 = t.lens[b1];
            let l2 = t.lens[b2];
            let l3 = t.lens[b3];
            let bits0 = u64::from(t.codes[b0])
                | (u64::from(t.codes[b1]) << l0)
                | (u64::from(t.codes[b2]) << (l0 + l1))
                | (u64::from(t.codes[b3]) << (l0 + l1 + l2));
            self.write_bits(bits0, l0 + l1 + l2 + l3);

            let b4 = chunk[4] as usize;
            let b5 = chunk[5] as usize;
            let b6 = chunk[6] as usize;
            let b7 = chunk[7] as usize;
            let l4 = t.lens[b4];
            let l5 = t.lens[b5];
            let l6 = t.lens[b6];
            let l7 = t.lens[b7];
            let bits1 = u64::from(t.codes[b4])
                | (u64::from(t.codes[b5]) << l4)
                | (u64::from(t.codes[b6]) << (l4 + l5))
                | (u64::from(t.codes[b7]) << (l4 + l5 + l6));
            self.write_bits(bits1, l4 + l5 + l6 + l7);
        }
        if run > 0 {
            self.write_zero_run(run, t);
        }
        for &b in rem {
            self.write_bits(u64::from(t.codes[b as usize]), t.lens[b as usize]);
        }
    }

    fn finish(mut self, is_last: bool, t: &FastHuffTables) {
        self.write_bits(u64::from(t.codes[256]), t.lens[256]);
        if !is_last {
            // Empty non-final stored block aligns the stream on a byte boundary for the next stripe.
            self.write_bits(0, 3);
        }
        if !self.nbits.is_multiple_of(8) {
            self.write_bits(0, 8 - (self.nbits % 8));
        }
        if self.nbits > 0 {
            let nbytes = (self.nbits / 8) as usize;
            self.out
                .extend_from_slice(&self.buf.to_le_bytes()[..nbytes]);
            self.buf = 0;
            self.nbits = 0;
        }
        if !is_last {
            self.out.extend_from_slice(&[0x00, 0x00, 0xff, 0xff]);
        }
    }
}

#[cfg(test)]
mod tests;
