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

/// Reusable per-thread state for [`encode_default_stripe`]: avoids allocating and zeroing a
/// ~256 KiB `zlib-rs` compressor and row scratch buffers on every stripe.
struct DefaultStripeScratch {
    comp: Compress,
    prev: Vec<u8>,
    cur: Vec<u8>,
    band_filtered: Vec<u8>,
    scratch: Vec<u8>,
}

impl DefaultStripeScratch {
    fn new() -> Self {
        Self {
            comp: Compress::new(Compression::default(), false),
            prev: Vec::new(),
            cur: Vec::new(),
            band_filtered: Vec::new(),
            scratch: Vec::new(),
        }
    }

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

/// Reusable per-thread row buffers for [`encode_fast_stripe_rows`].
struct FastStripeScratch {
    prev: Vec<u8>,
    cur: Vec<u8>,
    filtered: Vec<u8>,
}

impl FastStripeScratch {
    fn new() -> Self {
        Self {
            prev: Vec::new(),
            cur: Vec::new(),
            filtered: Vec::new(),
        }
    }

    fn trim_oversized(&mut self) {
        for buf in [&mut self.prev, &mut self.cur, &mut self.filtered] {
            if buf.capacity() > MAX_TLS_STRIPE_BUF {
                buf.clear();
                buf.shrink_to_fit();
            }
        }
    }
}

thread_local! {
    static DEFAULT_STRIPE_SCRATCH: RefCell<Option<DefaultStripeScratch>> = const { RefCell::new(None) };
    static FAST_STRIPE_SCRATCH: RefCell<Option<FastStripeScratch>> = const { RefCell::new(None) };
}

struct ReturnFastStripeScratch(Option<FastStripeScratch>);

impl Drop for ReturnFastStripeScratch {
    fn drop(&mut self) {
        if let Some(mut state) = self.0.take() {
            state.trim_oversized();
            let _ = FAST_STRIPE_SCRATCH.try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = Some(state);
                }
            });
        }
    }
}

fn take_fast_stripe_scratch() -> ReturnFastStripeScratch {
    let taken = FAST_STRIPE_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    ReturnFastStripeScratch(Some(taken.unwrap_or_else(FastStripeScratch::new)))
}

struct ReturnStripeScratch(Option<DefaultStripeScratch>);

impl Drop for ReturnStripeScratch {
    fn drop(&mut self) {
        if let Some(mut state) = self.0.take() {
            state.trim_oversized();
            let _ = DEFAULT_STRIPE_SCRATCH.try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = Some(state);
                }
            });
        }
    }
}

fn take_default_stripe_scratch() -> ReturnStripeScratch {
    let taken = DEFAULT_STRIPE_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten();
    let mut state = taken.unwrap_or_else(DefaultStripeScratch::new);
    state.comp.reset();
    ReturnStripeScratch(Some(state))
}

/// Returns whether `b` should use the parallel stripe encoder.
pub(crate) fn should_parallelize(b: &Bitmap, _fast: bool) -> bool {
    parallel_size(b.size)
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
            drop(bytes);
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
    write_fast_parts(size, colour, parts, &mut out, stop_atomic)?;
    debug_assert_eq!(out.len(), exact_len);
    trim_spare(&mut out);
    Ok(out)
}

/// Writes already-finalized `fast` stripes into `out`, polling `stop_atomic` before every `IDAT`
/// chunk and before writing `IEND`.
fn write_fast_parts<W: std::io::Write>(
    size: Size,
    colour: png::ColorType,
    parts: Vec<StripeOut>,
    out: W,
    stop_atomic: Option<&AtomicBool>,
) -> Result<(), Halt> {
    write_parts(size, colour, parts, out, stop_atomic).map_err(Halt::from)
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
        drop(bytes);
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

/// Encodes `b` as a PNG in parallel row stripes.
pub(crate) fn encode_parallel(
    b: &Bitmap,
    fast: bool,
    colour: png::ColorType,
    stop: &impl Fn() -> bool,
    stop_atomic: Option<&AtomicBool>,
) -> Result<Vec<u8>, Halt> {
    encode_with_rows(b, fast, colour, stop, stop_atomic, None)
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
                let y0 = s * h / stripes;
                let y1 = (s + 1) * h / stripes;
                let is_last = s + 1 == stripes;
                let stripe_out = if fast {
                    encode_fast_stripe(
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
                        &not_opaque,
                        stop_atomic,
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
                        &not_opaque,
                    )
                };
                match stripe_out {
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
    let parts = collect_stripes(fast, stripes, stop, stop_atomic, &|s, not_opaque| {
        let y0 = s * h / stripes;
        let y1 = (s + 1) * h / stripes;
        let is_last = s + 1 == stripes;
        encode_fast_stripe(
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
        )
    })?;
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
    let mut tls = take_default_stripe_scratch();
    let Some(state) = tls.0.as_mut() else {
        return Err(());
    };
    state.prev.resize(row_bytes, 0);
    state.cur.resize(row_bytes, 0);
    let row = png_rows(b, edited, w);
    if y0 > 0 {
        let src = row(y0 - 1);
        if rgb {
            if !to_rgb(src, &mut state.prev) {
                not_opaque.store(true, Ordering::Release);
                return Ok(None);
            }
        } else {
            to_rgba(src, &mut state.prev);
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
    if state.band_filtered.capacity() < batch_cap {
        state
            .band_filtered
            .reserve(batch_cap - state.band_filtered.len());
    }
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
            if rgb {
                if !to_rgb(src, &mut state.cur) {
                    not_opaque.store(true, Ordering::Release);
                    return Ok(None);
                }
            } else {
                to_rgba(src, &mut state.cur);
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
            compress_chunk(
                &mut state.comp,
                &state.band_filtered,
                &mut compressed,
                flush,
            )?;
            state.band_filtered.clear();
            if y + 1 < y1 {
                snip_win::wait_if_copy_active();
            }
        }
    }
    Ok(Some((compressed, adler, raw_len)))
}

#[allow(clippy::too_many_arguments, reason = "stripe geometry and mode flags")]
fn encode_fast_stripe(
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
) -> StripeResult {
    encode_fast_stripe_rows(
        b,
        edited,
        w,
        bpp,
        row_bytes,
        filtered_row,
        y0,
        y1,
        is_first,
        is_last,
        rgb,
        not_opaque,
        stop_atomic,
        |_| {},
    )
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
    let mut tls = take_fast_stripe_scratch();
    let Some(state) = tls.0.as_mut() else {
        return Err(());
    };
    state.prev.resize(row_bytes, 0);
    state.cur.resize(row_bytes, 0);
    state.filtered.resize(filtered_row, 0);
    let row = png_rows(b, edited, w);
    if y0 > 0 {
        let src = row(y0 - 1);
        if rgb {
            if !to_rgb(src, &mut state.prev) {
                not_opaque.store(true, Ordering::Release);
                return Ok(None);
            }
        } else {
            to_rgba(src, &mut state.prev);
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
    state.filtered[0] = 4; // PNG filter type 4 = Paeth.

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
            if row_bytes > 0 {
                bw.write_zero_run(row_bytes, tables);
            }
        } else {
            if rgb {
                if !to_rgb(src, &mut state.cur) {
                    not_opaque.store(true, Ordering::Release);
                    return Ok(None);
                }
            } else {
                to_rgba(src, &mut state.cur);
            }
            filter_paeth(bpp, &state.prev, &state.cur, &mut state.filtered[1..]);
            adler = adler32(adler, &state.filtered);
            raw_len += filtered_row;
            bw.write_data(&state.filtered, tables);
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
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::encode::tests::{check_paeth, check_png, inflate_idat};
    use crate::encode::{MAX_PNG_DIM, decode_png, encode_png, encode_png_fast};
    use snip_geometry::Size;

    fn paeth_rfc(a: u8, b: u8, c: u8) -> u8 {
        let p = i16::from(a) + i16::from(b) - i16::from(c);
        let pa = (p - i16::from(a)).abs();
        let pb = (p - i16::from(b)).abs();
        let pc = (p - i16::from(c)).abs();
        if pa <= pb && pa <= pc {
            a
        } else if pb <= pc {
            b
        } else {
            c
        }
    }

    #[test]
    fn avx2_and_scalar_filters_and_adler32_match_reference() {
        // Exhaustively sample Paeth across boundary triples and all pairs with c in {0, 1, 127, 128, 254, 255}.
        for c in [0u8, 1, 64, 127, 128, 191, 254, 255] {
            for a in 0u8..=255 {
                for b in 0u8..=255 {
                    assert_eq!(paeth_scalar(a, b, c), paeth_rfc(a, b, c), "{a} {b} {c}");
                }
            }
        }

        // Verify filter_paeth, filter_adaptive, and adler32 across odd lengths and > 5552 bytes.
        for (bpp, len) in [(3, 3), (3, 99), (3, 1923), (4, 4), (4, 132), (4, 6000)] {
            let prev: Vec<u8> = (0..len).map(|i| ((i * 37) ^ (i >> 2)) as u8).collect();
            let cur: Vec<u8> = (0..len).map(|i| (i * 53 + 17) as u8).collect();

            let mut want_p = vec![0u8; len];
            let mut got_p = vec![0u8; len];
            filter_paeth_scalar(bpp, &prev, &cur, &mut want_p);
            filter_paeth(bpp, &prev, &cur, &mut got_p);
            assert_eq!(got_p, want_p, "paeth bpp={bpp} len={len}");

            let mut scratch_s = vec![0u8; len * 4];
            let mut scratch_d = vec![0u8; len * 4];
            let (ts, os) = filter_adaptive_scalar(bpp, &prev, &cur, &mut scratch_s);
            let (td, od) = filter_adaptive(bpp, &prev, &cur, &mut scratch_d);
            assert_eq!((td, od), (ts, os), "adaptive winner bpp={bpp} len={len}");
            assert_eq!(
                &scratch_d[od..od + len],
                &scratch_s[os..os + len],
                "adaptive bytes bpp={bpp} len={len}"
            );

            assert_eq!(adler32(1, &cur), adler32_scalar(1, &cur), "adler len={len}");
            let split = len / 3;
            let a1 = adler32(1, &cur[..split]);
            let a2 = adler32(1, &cur[split..]);
            assert_eq!(
                adler32_combine(a1, a2, len - split),
                adler32_scalar(1, &cur),
                "adler combine len={len}"
            );
        }
    }

    /// Parallel default and fast PNG encoding round-trip pixel-identically for large opaque,
    /// late-transparent (forcing RGB->RGBA fallback), and semi-transparent pictures, keep
    /// every fast row Paeth-filtered, and honour `stop` cancellation.
    #[test]
    fn parallel_png_round_trips_falls_back_to_rgba_and_honours_stop() {
        use std::cell::Cell;

        let (w, h) = (701u32, 413u32); // Odd dimensions > PARALLEL_PIXELS.
        let mut opaque = Bitmap::new(Size { w, h });
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                let px = if y < 120 {
                    [40, 42, 44, 255]
                } else {
                    [
                        (x.wrapping_mul(17) ^ y) as u8,
                        (y.wrapping_mul(31) + x) as u8,
                        ((x ^ y).wrapping_mul(13)) as u8,
                        255,
                    ]
                };
                opaque.bgra[at..at + 4].copy_from_slice(&px);
            }
        }

        // Opaque picture -> RGB PNG, both default and fast round-trip exactly.
        let p_def = encode_png(&opaque);
        let p_fast = encode_png_fast(&opaque, || false).unwrap();
        assert_eq!(decode_png(&p_def).as_ref(), Some(&opaque));
        assert_eq!(decode_png(&p_fast).as_ref(), Some(&opaque));

        check_paeth(&p_fast, opaque.size, 3);

        // One non-corner transparent pixel in the last stripe forces RGB -> RGBA fallback.
        let mut transparent = opaque.clone();
        let mid_last = (((h - 2) * w + w / 2) * 4) as usize;
        transparent.bgra[mid_last..mid_last + 4].copy_from_slice(&[20, 40, 60, 128]);
        check_png(&transparent, png::ColorType::Rgba);

        // `stop` returning true on the second check cancels mid-encode after wave 0.
        let calls = Cell::new(0);
        let cancelled = encode_png_fast(&opaque, || {
            calls.set(calls.get() + 1);
            calls.get() >= 2
        });
        assert_eq!(cancelled, None);
        assert_eq!(calls.get(), 2);

        // Prove wave 0 actually executes between poll 1 and poll 2: a non-opaque pixel in
        // row 1 must be discovered as `Halt::NotOpaque` by wave 0 before poll 2 cancels.
        transparent.bgra[mid_last..mid_last + 4]
            .copy_from_slice(&opaque.bgra[mid_last..mid_last + 4]);
        let row1_mid = ((w + w / 2) * 4) as usize;
        transparent.bgra[row1_mid..row1_mid + 4].copy_from_slice(&[20, 40, 60, 128]);
        let calls = Cell::new(0);
        let res = encode_parallel(
            &transparent,
            true,
            png::ColorType::Rgb,
            &|| {
                calls.set(calls.get() + 1);
                calls.get() >= 2
            },
            None,
        );
        assert!(
            matches!(res, Err(Halt::NotOpaque)),
            "expected wave 0 to run and detect non-opaque row 1 before poll 2"
        );
        assert_eq!(calls.get(), 1);

        // Atomic stop path round-trips when false and cancels immediately when true.
        let stop = AtomicBool::new(false);
        let p_atomic = crate::encode::encode_png_fast_atomic(&opaque, &stop).unwrap();
        assert_eq!(decode_png(&p_atomic).as_ref(), Some(&opaque));
        stop.store(true, Ordering::Release);
        assert_eq!(crate::encode::encode_png_fast_atomic(&opaque, &stop), None);
        // Mid-stripe atomic stop: flip the flag after row 0 and assert the worker stops on the
        // next `STOP_CHECK_ROWS` poll rather than finishing the 413-row stripe.
        let not_opaque = AtomicBool::new(false);
        let mid_stop = AtomicBool::new(false);
        let row_bytes = w as usize * 3;
        let mut rows_done = 0usize;
        let stopped_stripe = encode_fast_stripe_rows(
            &opaque,
            None,
            w as usize,
            3,
            row_bytes,
            row_bytes + 1,
            0,
            h as usize,
            true,
            true,
            true,
            &not_opaque,
            Some(&mid_stop),
            |y| {
                rows_done += 1;
                if y == 0 {
                    mid_stop.store(true, Ordering::Release);
                }
            },
        );
        assert_eq!(stopped_stripe, Ok(None));
        assert_eq!(rows_done, STOP_CHECK_ROWS);
    }

    #[test]
    fn fast_deflate_runs_around_258_and_near_u32_max_round_trip() {
        use std::io::{Read, Write};

        let tables = fast_huff_tables();

        // Exhaustive zero-run lengths 0..=1024 (covering 1..=4, 256..=262, 514..=520, etc.)
        // interleaved with 1..=8 non-zero prefix bytes across all 8-byte word alignments.
        let mut raw = Vec::new();
        for zeros in 0..=1024usize {
            for prefix in 1..=8u8 {
                raw.extend(std::iter::repeat_n(prefix, prefix as usize));
                raw.resize(raw.len() + zeros, 0);
            }
        }
        let mut zlib = vec![0x78u8, 0x01];
        let mut bw = FastBitWriter::start(&mut zlib, &tables.header_final);
        bw.write_data(&raw, tables);
        bw.finish(true, tables);
        zlib.extend_from_slice(&adler32(1, &raw).to_be_bytes());
        let mut decoded = Vec::with_capacity(raw.len());
        flate2::read::ZlibDecoder::new(&zlib[..])
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, raw);

        // Regression test for Fix 4: cross the `u32::MAX` zero-run boundary (including zero
        // words plus the 6 leading zero bytes of a subsequent non-zero word) without
        // allocating a multi-GiB input buffer.
        let seed_run: usize = u32::MAX as usize - 7;
        let tail: [u8; 32] = [
            0, 0, 0, 0, 0, 0, 0, 0, // run += 8 -> 2^32 (wrapped to 0 in u32)
            0, 0, 0, 0, 0, 0, 0, 0, // run += 8 -> 2^32 + 8
            0, 0, 0, 0, 0, 0, 7,
            0, // +6 leading zeros -> 2^32 + 14, literal 7, +1 trailing zero
            0, 0, 0, 0, 0, 0, 0, 0, // +8 -> 9 trailing zeros
        ];
        let mut deflate = Vec::with_capacity(16 * 1024 * 1024);
        let mut bw = FastBitWriter::start(&mut deflate, &tables.header_final);
        bw.write_data_with_run(seed_run, &tail, tables);
        bw.finish(true, tables);

        struct CountingSink {
            total: u64,
            marker_pos: u64,
            saw_marker: bool,
            bad: u64,
        }
        static ZEROS: [u8; 64 * 1024] = [0u8; 64 * 1024];
        fn all_zero(slice: &[u8]) -> bool {
            slice.chunks(ZEROS.len()).all(|c| c == &ZEROS[..c.len()])
        }
        impl Write for CountingSink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let start = self.total;
                let end = start + buf.len() as u64;
                if self.marker_pos >= start && self.marker_pos < end {
                    let idx = (self.marker_pos - start) as usize;
                    self.saw_marker = buf[idx] == 7;
                    if buf[idx] != 7 || !all_zero(&buf[..idx]) || !all_zero(&buf[idx + 1..]) {
                        self.bad += 1;
                    }
                } else if !all_zero(buf) {
                    self.bad += 1;
                }
                self.total = end;
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let marker_pos = seed_run as u64 + 22;
        let mut dec = flate2::write::DeflateDecoder::new(CountingSink {
            total: 0,
            marker_pos,
            saw_marker: false,
            bad: 0,
        });
        dec.write_all(&deflate).unwrap();
        let sink = dec.finish().unwrap();
        assert_eq!(sink.total, seed_run as u64 + tail.len() as u64);
        assert!(sink.saw_marker, "literal marker byte after >4GiB zero run");
        assert_eq!(sink.bad, 0, "unexpected non-zero byte in >4GiB zero run");
    }

    fn noisy_picture(w: u32, h: u32, semi: bool, seed: &mut u32) -> Bitmap {
        let mut rng = *seed;
        let mut b = Bitmap::new(Size { w, h });
        for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let a = if semi {
                (rng as u8).max(1)
            } else if i + 2 == (w * h) as usize {
                17 // late non-corner transparent pixel forces RGB -> RGBA retry
            } else {
                255
            };
            let pre = |v: u8| ((u32::from(v) * u32::from(a) + 127) / 255) as u8;
            *px = [
                pre((rng >> 8) as u8),
                pre((rng >> 16) as u8),
                pre((rng >> 24) as u8),
                a,
            ];
        }
        *seed = rng;
        b
    }

    #[test]
    fn parallel_png_straight_oracle_multi_idat_and_unsupported_geometry() {
        use std::io::Cursor;

        // Shared geometry predicate accepts valid 31-bit PNG bounds with matching byte lengths
        // and rejects dimensions above `MAX_PNG_DIM` even when `byte_len` matches `w * h * 4`.
        let max = MAX_PNG_DIM;
        for size in [Size { w: max, h: 1 }, Size { w: 1, h: max }] {
            assert!(valid_png_geometry(size, max as usize * 4), "{size:?}");
        }

        // Test the size limit with matching byte counts, then each encoder with no allocation.
        let over = (max as usize + 1) * 4;
        for (w, h, byte_len) in [
            (0, 1, 0),
            (1, 0, 0),
            (0, 0, 0),
            (max + 1, 1, over),
            (1, max + 1, over),
            (max + 1, 64, over * 64),
            (u32::MAX, u32::MAX, usize::MAX),
            (512, 512, 0),
        ] {
            let size = Size { w, h };
            assert!(
                !valid_png_geometry(size, byte_len),
                "{size:?}, {byte_len} bytes"
            );
            let bad = Bitmap {
                size,
                bgra: Vec::new(),
            };
            assert!(encode_png(&bad).is_empty(), "encode_png {w}x{h}");
            assert!(encode_png_fast(&bad, || false).is_none(), "fast {w}x{h}");
            let stop = AtomicBool::new(false);
            assert!(
                crate::encode::encode_png_fast_atomic(&bad, &stop).is_none(),
                "atomic {w}x{h}"
            );
            assert!(
                encode_parallel(&bad, true, png::ColorType::Rgba, &|| false, None).is_err(),
                "parallel {w}x{h}"
            );
        }

        let un = |c: u8, a: u8| -> u8 {
            if a == 0 {
                0
            } else {
                ((u32::from(c.min(a)) * 255 + u32::from(a) / 2) / u32::from(a)) as u8
            }
        };

        // Both default and fast modes parallelize uniformly from `PARALLEL_PIXELS` and
        // `MIN_PARALLEL_HEIGHT`, and stay serial below either threshold.
        let mut b = Bitmap::new(Size { w: 0, h: 0 });
        for (w, h, expected) in [
            (511, 512, false),
            (4096, 63, false),
            (4162, 63, false),
            (512, 512, true),
            (4096, 64, true),
            (4162, 64, true),
            (768, 512, true),
            (1024, 512, true),
        ] {
            b.size = Size { w, h };
            b.bgra.resize((w * h * 4) as usize, 255);
            assert_eq!(should_parallelize(&b, false), expected, "{w}x{h} default");
            assert_eq!(should_parallelize(&b, true), expected, "{w}x{h} fast");
        }
        drop(b);

        // Straight-sample decode oracle + multi-IDAT verification across edge sizes and alpha.
        let mut rng = 0x1735_9ABDu32;
        let mut max_idat_chunks = 0usize;
        for (w, h, semi) in [
            (512u32, 512u32, false),
            (513, 512, false),
            (4097, 64, false),
            (701, 413, true),  // fast parallel multi-IDAT
            (1025, 513, true), // both default (4-stripe) and fast parallel multi-IDAT
        ] {
            let b = noisy_picture(w, h, semi, &mut rng);

            for fast in [false, true] {
                let bytes = if fast {
                    encode_png_fast(&b, || false).unwrap()
                } else {
                    encode_png(&b)
                };

                let (_, idat_chunks) = inflate_idat(&bytes);
                max_idat_chunks = max_idat_chunks.max(idat_chunks);

                // Decode with `png` directly and compare every straight RGB(A) sample to oracle.
                let mut rdr = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
                let mut out = vec![0u8; rdr.output_buffer_size().unwrap()];
                let info = rdr.next_frame(&mut out).unwrap();
                let n = info.color_type.samples();
                assert_eq!((info.width, info.height), (w, h));
                for (p, q) in b.bgra.as_chunks::<4>().0.iter().zip(out.chunks_exact(n)) {
                    let a = p[3];
                    let want = [un(p[2], a), un(p[1], a), un(p[0], a), a];
                    assert_eq!(q, &want[..n], "oracle mismatch {w}x{h} fast={fast}");
                }
            }
        }
        assert!(
            max_idat_chunks >= 3,
            "expected multi-IDAT PNG (>= 3 chunks), got {max_idat_chunks}"
        );
    }

    #[test]
    fn late_atomic_stop_aborts_both_assembly_paths_before_chunking() {
        use std::io::Write;

        fn count_idat_chunks(png: &[u8]) -> usize {
            if png.len() < 8 {
                return 0;
            }
            let mut pos = 8usize;
            let mut count = 0usize;
            while pos + 8 <= png.len() {
                let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
                if &png[pos + 4..pos + 8] == b"IDAT" {
                    count += 1;
                }
                let Some(next) = pos.checked_add(12).and_then(|p| p.checked_add(len)) else {
                    break;
                };
                pos = next;
            }
            count
        }

        // Flips `stop` as soon as the first complete `IDAT` chunk is written so the next chunk
        // iteration must observe the inner per-chunk stop check.
        struct FlipAfterFirstIdat<'a> {
            out: &'a mut Vec<u8>,
            stop: &'a AtomicBool,
            flipped: bool,
        }

        impl Write for FlipAfterFirstIdat<'_> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.out.extend_from_slice(buf);
                if !self.flipped && count_idat_chunks(self.out) >= 1 {
                    self.flipped = true;
                    self.stop.store(true, Ordering::Release);
                }
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let size = Size { w: 1024, h: 512 };
        fn multi_chunk_stripe() -> StripeOut {
            (vec![0x5A; CHUNK_BYTES * 3 + 17], 1, 1024)
        }

        #[track_caller]
        fn check_stopped_stream(sink: impl Write, size: Size, stop: &AtomicBool) {
            let mut encoder = png::Encoder::new(sink, size.w, size.h);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut stream = StreamState {
                writer: encoder.write_header().unwrap(),
                pending: vec![None],
                next_write: 0,
                adler: 1,
                stripes: 1,
            };
            assert!(stream.submit(0, multi_chunk_stripe(), Some(stop)).is_err());
            assert_eq!(stream.next_write, 0);
        }

        // 1. Pre-entry stop: neither path writes any IDAT chunk.
        let stop_entry = AtomicBool::new(true);
        let deferred = assemble_fast_parts(
            size,
            png::ColorType::Rgba,
            vec![multi_chunk_stripe()],
            Some(&stop_entry),
        );
        assert!(matches!(deferred, Err(Halt::Nothing)));

        let mut out_entry = Vec::new();
        check_stopped_stream(&mut out_entry, size, &stop_entry);
        assert_eq!(
            count_idat_chunks(&out_entry),
            0,
            "no IDAT chunk written after entry stop (len={})",
            out_entry.len()
        );

        // 2. Mid-stripe stop on deferred fast assembly: flip after IDAT #1, assert IDAT #2 is
        //    never written.
        let stop_fast = AtomicBool::new(false);
        let mut out_fast = Vec::new();
        let fast_res = write_fast_parts(
            size,
            png::ColorType::Rgba,
            vec![multi_chunk_stripe()],
            FlipAfterFirstIdat {
                out: &mut out_fast,
                stop: &stop_fast,
                flipped: false,
            },
            Some(&stop_fast),
        );
        assert!(matches!(fast_res, Err(Halt::Nothing)));
        assert!(stop_fast.load(Ordering::Acquire));
        assert_eq!(
            count_idat_chunks(&out_fast),
            1,
            "deferred assembly wrote a second IDAT chunk after mid-stripe stop"
        );

        // 3. Mid-stripe stop on streaming assembly: flip after IDAT #1, assert IDAT #2 is never
        //    written.
        let stop_stream = AtomicBool::new(false);
        let mut out_stream = Vec::new();
        let sink = FlipAfterFirstIdat {
            out: &mut out_stream,
            stop: &stop_stream,
            flipped: false,
        };
        check_stopped_stream(sink, size, &stop_stream);
        assert!(stop_stream.load(Ordering::Acquire));
        assert_eq!(
            count_idat_chunks(&out_stream),
            1,
            "streaming assembly wrote a second IDAT chunk after mid-stripe stop"
        );
    }

    #[test]
    fn parallel_png_outputs_keep_tight_capacity() {
        // Flat parallel save: initial capacity estimate far exceeds compressed length, so
        // `trim_spare` must shrink it down before returning (pins retain the `Vec`).
        let mut flat = Bitmap::new(Size { w: 1024, h: 512 });
        flat.bgra.fill(255);
        let saved_flat = encode_png(&flat);
        assert!(
            saved_flat.capacity() <= saved_flat.len() + (saved_flat.len() / 8).max(16 * 1024),
            "flat save retained excess cap {} for len {}",
            saved_flat.capacity(),
            saved_flat.len()
        );

        // Noisy multi-IDAT semi-transparent image (tall enough to trigger 16 stripes on
        // callback fast PNG): verify tight capacity on streaming save and exact reservation on
        // deferred fast PNG.
        let mut rng = 0x9E37_79B9;
        let noisy = noisy_picture(512, 1024, true, &mut rng);
        let saved_noisy = encode_png(&noisy);
        assert!(
            saved_noisy.capacity() <= saved_noisy.len() + (saved_noisy.len() / 8).max(16 * 1024),
            "noisy save retained excess cap {} for len {}",
            saved_noisy.capacity(),
            saved_noisy.len()
        );
        let fast_cb = encode_png_fast(&noisy, || false).unwrap();
        assert_eq!(
            fast_cb.capacity(),
            fast_cb.len(),
            "deferred fast callback PNG should reserve exact capacity"
        );
        let fast_atomic =
            crate::encode::encode_png_fast_atomic(&noisy, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            fast_atomic.capacity(),
            fast_atomic.len(),
            "deferred fast atomic PNG should reserve exact capacity"
        );
    }

    /// One copy can leave only after the other enters. The last to enter is
    /// always inside a split, even if the test thread is descheduled.
    fn with_overlapping_copies(test: impl FnOnce()) {
        use std::sync::{Condvar, Mutex};
        use std::time::Duration;

        let entered = Mutex::new(Some(0u64));
        let changed = Condvar::new();
        std::thread::scope(|scope| {
            // Wake both producers on success or panic, before the scope joins them.
            struct Stop<'a>(&'a Mutex<Option<u64>>, &'a Condvar);
            impl Drop for Stop<'_> {
                fn drop(&mut self) {
                    *self.0.lock().unwrap() = None;
                    self.1.notify_all();
                }
            }
            let _stop = Stop(&entered, &changed);
            for _ in 0..2 {
                scope.spawn(|| {
                    while entered.lock().unwrap().is_some() {
                        assert!(snip_win::split(1, &|_| {
                            let mut n = entered.lock().unwrap();
                            let Some(count) = n.as_mut() else { return };
                            *count += 1;
                            let mine = *count;
                            changed.notify_all();
                            drop(changed.wait_while(n, |v| *v == Some(mine)).unwrap());
                        }));
                    }
                });
            }
            let (n, _) = changed
                .wait_timeout_while(entered.lock().unwrap(), Duration::from_secs(2), |v| {
                    *v < Some(2)
                })
                .unwrap();
            let ready = *n >= Some(2);
            drop(n);
            assert!(ready, "both copy threads must be inside before the test");
            test();
        });
    }

    #[test]
    fn parallel_png_save_completes_under_continuous_overlapping_copies() {
        use std::sync::mpsc::channel;
        use std::time::{Duration, Instant};

        with_overlapping_copies(|| {
            let mut flat = Bitmap::new(Size { w: 512, h: 512 });
            flat.bgra.fill(255);
            assert!(should_parallelize(&flat, false));

            // Start the limit in the worker. A late receiver must still catch a
            // slow job, and starting the thread isn't part of the job.
            const LIMIT: Duration = Duration::from_millis(250);
            let (ready, started) = channel();
            let (done_tx, done_rx) = channel();
            let save_handle = std::thread::spawn(move || {
                let start = Instant::now();
                ready.send(()).unwrap();
                let png = encode_png(&flat);
                let _ = done_tx.send((png.len(), start.elapsed()));
            });
            started.recv_timeout(Duration::from_secs(2)).unwrap();
            let flat_len = done_rx.recv_timeout(LIMIT);
            assert!(
                matches!(flat_len, Ok((len, took)) if len > 0 && took <= LIMIT),
                "flat 512x512 save starved under continuous overlapping copies: {flat_len:?}"
            );
            assert!(save_handle.join().is_ok());
        });
    }

    #[test]
    fn fast_png_identical_rows_match_reference_adler_and_paeth() {
        for start in [1u32, 0x0001_fffd, 0xfff0_ffef, 0x1234_5678] {
            for row_bytes in [1usize, 3, 4, 7, 15, 16, 100, 65520, 65521, 65522] {
                let mut row = vec![0u8; row_bytes + 1];
                row[0] = 4;
                assert_eq!(
                    adler32_paeth_zero_row(start, row_bytes),
                    adler32(start, &row),
                    "adler mismatch for start={start:#x} row_bytes={row_bytes}"
                );
            }
        }
        // Opaque + semi-transparent bitmaps with runs of identical rows crossing stripe boundaries.
        for alpha in [255u8, 128u8] {
            let mut bmp = Bitmap::new(Size { w: 512, h: 520 });
            for y in 0..520usize {
                let band = y / 13;
                let row = &mut bmp.bgra[y * 512 * 4..(y + 1) * 512 * 4];
                for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let v = ((x * 5 + band * 29) & 0xff) as u8;
                    let a = if y == 400 && x == 17 { alpha } else { 255 };
                    let premul = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
                    *px = [
                        premul(v),
                        premul(v.wrapping_add(40)),
                        premul(v.wrapping_add(80)),
                        a,
                    ];
                }
            }
            let png = encode_png_fast(&bmp, || false).unwrap();
            let dec = decode_png(&png).unwrap();
            assert_eq!(dec.bgra, bmp.bgra, "alpha={alpha} decoded mismatch");
            check_paeth(&png, bmp.size, if alpha == 255 { 3 } else { 4 });
        }
    }
}
