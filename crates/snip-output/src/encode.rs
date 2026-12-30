//! PNG and JPEG encoding.
//!
//! A [`Bitmap`] holds premultiplied BGRA. Files and the clipboard want straight alpha, so the
//! encoders convert on the way out; the decoders here (used to read back what was written)
//! convert on the way in.

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use snip_geometry::{Bitmap, Size};
use windows::Win32::Foundation::{E_FAIL, HGLOBAL};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, PROPBAG2,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, IStream, STREAM_SEEK_END,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_R4};
use windows::core::{Error, PWSTR, Result as WinResult};

use crate::com::Com;

/// Maximum valid PNG width or height per the PNG specification (IHDR uses 31-bit unsigned ints).
pub(crate) const MAX_PNG_DIM: u32 = i32::MAX as u32;

/// True if `size` fits PNG's 31-bit IHDR dimensions and `byte_len` is exactly `w * h * 4`.
pub(crate) fn valid_png_geometry(size: Size, byte_len: usize) -> bool {
    if size.w == 0 || size.h == 0 || size.w > MAX_PNG_DIM || size.h > MAX_PNG_DIM {
        return false;
    }
    let expected = (size.w as usize)
        .checked_mul(size.h as usize)
        .and_then(|n| n.checked_mul(4));
    expected == Some(byte_len)
}

/// True if `b` has pixels and its buffer is exactly `w * h * 4` bytes.
pub(crate) fn is_valid(b: &Bitmap) -> bool {
    let expected = (b.size.w as usize)
        .checked_mul(b.size.h as usize)
        .and_then(|n| n.checked_mul(4));
    b.size.w > 0 && b.size.h > 0 && expected == Some(b.bgra.len())
}

/// Ceiling reciprocals `ceil(2^24 / a)` for `1 <= a <= 254` so `(c.min(a) * 255 + a / 2) / a`
/// computes identically without an integer division (`((n * RECIP[a]) >> 24)` fits `u32` and
/// is exact for every `n <= 254 * 255 + 127 = 64_897` since `64_897 * 253 < 2^24`).
pub(crate) const UNPREMUL_RECIP: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut a = 1u32;
    while a < 255 {
        table[a as usize] = (1u32 << 24).div_ceil(a);
        a += 1;
    }
    table
};

/// One premultiplied BGRA pixel with straight alpha. Fully transparent pixels become all zero.
#[inline]
pub fn unpremultiply([b, g, r, a]: [u8; 4]) -> [u8; 4] {
    match a {
        0 => [0, 0, 0, 0],
        255 => [b, g, r, 255],
        _ => {
            let a32 = u32::from(a);
            let half = a32 >> 1;
            let recip = UNPREMUL_RECIP[a32 as usize];
            // Rounded to the nearest value; a colour above alpha (invalid input) is capped.
            let f = |c: u8| (((u32::from(c.min(a)) * 255 + half) * recip) >> 24) as u8;
            [f(b), f(g), f(r), a]
        }
    }
}

/// One straight-alpha BGRA pixel premultiplied. `premultiply(unpremultiply(p)) == p` for every
/// valid premultiplied pixel (no colour above alpha).
pub(crate) fn premultiply([b, g, r, a]: [u8; 4]) -> [u8; 4] {
    let a32 = u32::from(a);
    let f = |c: u8| ((u32::from(c) * a32 + 127) / 255) as u8;
    [f(b), f(g), f(r), a]
}

/// `b` as a PNG: 8-bit RGB when every pixel is opaque (a quarter fewer bytes to filter and
/// compress), else 8-bit RGBA with straight alpha; no chunks beyond the image itself.
///
/// Samples the edges before trying RGB, avoiding a full-frame
/// opacity scan on the common opaque case.
///
/// Empty if `b` is not valid (no pixels, or a buffer of the wrong length).
pub fn encode_png(b: &Bitmap) -> Vec<u8> {
    png_bytes(b, false, &|| false, None).unwrap_or_default()
}

/// Writes the premultiplied BGRA pixels of `bgra` into `rgb`, three bytes each, and tells
/// whether every one was opaque. When one was not, `rgb` holds wrong colours for it.
pub(crate) fn to_rgb(bgra: &[u8], rgb: &mut [u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: runtime-checked SSSE3 support above.
        return unsafe { to_rgb_ssse3(bgra, rgb) };
    }
    to_rgb_scalar(bgra, rgb)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn to_rgb_ssse3(bgra: &[u8], rgb: &mut [u8]) -> bool {
    use std::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
        _mm_setr_epi8, _mm_shuffle_epi8, _mm_storeu_si128,
    };

    // `_mm_storeu_si128` writes 16 bytes at offset `k * 12`, so keep `k * 12 + 16 <= rgb.len()`.
    let quads = if rgb.len() >= 16 && bgra.len() >= 16 {
        ((rgb.len() - 16) / 12 + 1).min(bgra.len() / 16)
    } else {
        0
    };
    let shuf = _mm_setr_epi8(2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1);
    let all_ff = _mm_set1_epi8(-1);
    let mut alpha_acc = all_ff;
    let src_ptr = bgra.as_ptr();
    let dst_ptr = rgb.as_mut_ptr();
    for k in 0..quads {
        // SAFETY: `k < quads` guarantees `k * 16 + 16 <= bgra.len()` and `k * 12 + 16 <= rgb.len()`.
        unsafe {
            let v = _mm_loadu_si128(src_ptr.add(k * 16).cast::<__m128i>());
            alpha_acc = _mm_and_si128(alpha_acc, v);
            let packed = _mm_shuffle_epi8(v, shuf);
            _mm_storeu_si128(dst_ptr.add(k * 12).cast::<__m128i>(), packed);
        }
    }
    let simd_opaque = (_mm_movemask_epi8(_mm_cmpeq_epi8(alpha_acc, all_ff)) & 0x8888) == 0x8888;
    let tail_opaque = to_rgb_scalar(&bgra[quads * 16..], &mut rgb[quads * 12..]);
    simd_opaque && tail_opaque
}

fn to_rgb_scalar(bgra: &[u8], rgb: &mut [u8]) -> bool {
    // 4 pixels per step (16 BGRA bytes -> 12 RGB bytes) lets LLVM use wide loads/shuffles;
    // alpha is ANDed rather than tested per pixel, so the inner loop has no branch.
    let mut alpha = 255u8;
    let (src4, src_rem) = bgra.as_chunks::<16>();
    let (dst4, dst_rem) = rgb.as_chunks_mut::<12>();
    for (to, s) in dst4.iter_mut().zip(src4) {
        alpha &= s[3] & s[7] & s[11] & s[15];
        *to = [
            s[2], s[1], s[0], s[6], s[5], s[4], s[10], s[9], s[8], s[14], s[13], s[12],
        ];
    }
    for (to, &[b, g, r, a]) in dst_rem
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(src_rem.as_chunks::<4>().0)
    {
        alpha &= a;
        *to = [r, g, b];
    }
    alpha == 255
}

/// Writes the premultiplied BGRA pixels of `bgra` into `rgba` with straight alpha.
pub(crate) fn to_rgba(bgra: &[u8], rgba: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { to_rgba_avx2(bgra, rgba) };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe { to_rgba_ssse3(bgra, rgba) };
            return;
        }
    }
    to_rgba_scalar(bgra, rgba);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn to_rgba_avx2(bgra: &[u8], rgba: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_add_epi32, _mm256_and_si256, _mm256_blendv_epi8, _mm256_cmpeq_epi8,
        _mm256_cmpeq_epi32, _mm256_i32gather_epi32, _mm256_loadu_si256, _mm256_min_epi32,
        _mm256_movemask_epi8, _mm256_mullo_epi32, _mm256_or_si256, _mm256_set1_epi8,
        _mm256_set1_epi32, _mm256_setr_epi8, _mm256_setzero_si256, _mm256_shuffle_epi8,
        _mm256_slli_epi32, _mm256_srli_epi32, _mm256_storeu_si256, _mm256_sub_epi32,
    };

    const ALPHA_MASK: u32 = 0x8888_8888;
    let blocks = bgra.len().min(rgba.len()) / 32;
    let shuf_rb = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, 2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11,
        14, 13, 12, 15,
    );
    let all_ff = _mm256_set1_epi8(-1);
    let zero = _mm256_setzero_si256();
    let src_ptr = bgra.as_ptr();
    let dst_ptr = rgba.as_mut_ptr();
    let recip_ptr = UNPREMUL_RECIP.as_ptr().cast::<i32>();

    for k in 0..blocks {
        let off = k * 32;
        // SAFETY: `k < blocks` ensures `off + 32 <= bgra.len().min(rgba.len())`, and every
        // gathered alpha index `a` is in `0..=255` (`UNPREMUL_RECIP` has 256 `u32` entries).
        unsafe {
            let v = _mm256_loadu_si256(src_ptr.add(off).cast::<__m256i>());
            let opaque_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, all_ff)) as u32;
            if opaque_mask & ALPHA_MASK == ALPHA_MASK {
                _mm256_storeu_si256(
                    dst_ptr.add(off).cast::<__m256i>(),
                    _mm256_shuffle_epi8(v, shuf_rb),
                );
            } else {
                let zero_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, zero)) as u32;
                if zero_mask & ALPHA_MASK == ALPHA_MASK {
                    _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), zero);
                } else {
                    let c255 = _mm256_set1_epi32(255);
                    let mask_ff = _mm256_set1_epi32(0xff);
                    let a = _mm256_srli_epi32(v, 24);
                    let half = _mm256_srli_epi32(a, 1);
                    let is_255 = _mm256_cmpeq_epi32(a, c255);
                    let recip = _mm256_i32gather_epi32::<4>(recip_ptr, a);

                    let b = _mm256_min_epi32(_mm256_and_si256(v, mask_ff), a);
                    let g = _mm256_min_epi32(_mm256_and_si256(_mm256_srli_epi32(v, 8), mask_ff), a);
                    let r =
                        _mm256_min_epi32(_mm256_and_si256(_mm256_srli_epi32(v, 16), mask_ff), a);

                    // `UNPREMUL_RECIP[0] == 0`, so `a == 0` yields 0 automatically; `a == 255`
                    // selects `c` verbatim via `is_255`.
                    let unp = |c: __m256i| -> __m256i {
                        let num =
                            _mm256_add_epi32(_mm256_sub_epi32(_mm256_slli_epi32(c, 8), c), half);
                        let res = _mm256_srli_epi32(_mm256_mullo_epi32(num, recip), 24);
                        _mm256_blendv_epi8(res, c, is_255)
                    };
                    let ur = unp(r);
                    let ug = unp(g);
                    let ub = unp(b);
                    let out = _mm256_or_si256(
                        _mm256_or_si256(ur, _mm256_slli_epi32(ug, 8)),
                        _mm256_or_si256(_mm256_slli_epi32(ub, 16), _mm256_slli_epi32(a, 24)),
                    );
                    _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), out);
                }
            }
        }
    }
    to_rgba_scalar_exact(&bgra[blocks * 32..], &mut rgba[blocks * 32..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn to_rgba_ssse3(bgra: &[u8], rgba: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8, _mm_setr_epi8,
        _mm_setzero_si128, _mm_shuffle_epi8, _mm_storeu_si128,
    };

    const ALPHA_MASK: i32 = 0x8888;
    let blocks = bgra.len().min(rgba.len()) / 16;
    let shuf_rb = _mm_setr_epi8(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
    let all_ff = _mm_set1_epi8(-1);
    let zero = _mm_setzero_si128();
    let src_ptr = bgra.as_ptr();
    let dst_ptr = rgba.as_mut_ptr();

    for k in 0..blocks {
        let off = k * 16;
        // SAFETY: `k < blocks` ensures `off + 16 <= bgra.len().min(rgba.len())`.
        unsafe {
            let v = _mm_loadu_si128(src_ptr.add(off).cast::<__m128i>());
            let opaque_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, all_ff));
            if opaque_mask & ALPHA_MASK == ALPHA_MASK {
                _mm_storeu_si128(
                    dst_ptr.add(off).cast::<__m128i>(),
                    _mm_shuffle_epi8(v, shuf_rb),
                );
            } else {
                let zero_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, zero));
                if zero_mask & ALPHA_MASK == ALPHA_MASK {
                    _mm_storeu_si128(dst_ptr.add(off).cast::<__m128i>(), zero);
                } else {
                    to_rgba_scalar_exact(&bgra[off..off + 16], &mut rgba[off..off + 16]);
                }
            }
        }
    }
    to_rgba_scalar_exact(&bgra[blocks * 16..], &mut rgba[blocks * 16..]);
}

#[inline]
fn to_rgba_scalar_exact(bgra: &[u8], rgba: &mut [u8]) {
    for (to, &px) in rgba
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(bgra.as_chunks::<4>().0)
    {
        let [b, g, r, a] = unpremultiply(px);
        *to = [r, g, b, a];
    }
}

fn to_rgba_scalar(bgra: &[u8], rgba: &mut [u8]) {
    // A band with transparency is mostly runs of opaque and of fully transparent pixels (a
    // freeform cut, a gap between monitors): four pixels at a time, those only swap red and
    // blue or are zero, as `unpremultiply` gives for each of them; the others (an edge, a
    // shadow) go one by one.
    let (src4, src_rem) = bgra.as_chunks::<16>();
    let (dst4, dst_rem) = rgba.as_chunks_mut::<16>();
    for (to, s) in dst4.iter_mut().zip(src4) {
        if s[3] & s[7] & s[11] & s[15] == 255 {
            *to = [
                s[2], s[1], s[0], 255, s[6], s[5], s[4], 255, s[10], s[9], s[8], 255, s[14], s[13],
                s[12], 255,
            ];
        } else if s[3] | s[7] | s[11] | s[15] == 0 {
            *to = [0; 16];
        } else {
            to_rgba_scalar_exact(s, to);
        }
    }
    to_rgba_scalar_exact(src_rem, dst_rem);
}

/// Rows converted and handed to the serial encoder at a time by [`encode_png`] and
/// [`encode_png_fast`]; between two bands the serial fast path asks whether to stop.
/// 16 rows keeps a 4K RGB band at 184 KiB (L2-resident) while keeping stop checks responsive.
/// Large pictures use [`crate::png_parallel`], which processes horizontal stripes in parallel
/// on the background helper lane and polls cancellation between waves (or every 16 rows on the
/// atomic clipboard path).
const BAND_ROWS: usize = 16;
/// Bytes of compressed data per IDAT chunk in [`encode_png`] and [`encode_png_fast`].
pub(crate) const CHUNK_BYTES: usize = 256 * 1024;
/// Maximum retained capacity of the thread-local band scratch buffer so ultra-wide encodes
/// never park megabytes on an idle thread.
const MAX_TLS_BAND: usize = 256 * 1024;

thread_local! {
    static BAND_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` with a reusable byte buffer of length `len`, shrinking oversized buffers back down
/// afterwards so idle threads stay lean.
fn with_band_scratch<R>(len: usize, f: impl FnOnce(&mut [u8]) -> R) -> R {
    BAND_SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        guard.resize(len, 0);
        let result = f(&mut guard[..len]);
        if guard.capacity() > MAX_TLS_BAND {
            guard.clear();
            guard.shrink_to_fit();
        }
        result
    })
}

/// `b` as a PNG for the clipboard (and for the captures Core keeps for older notifications):
/// faster than [`encode_png`] for a slightly larger file, using Paeth filtering with `fdeflate`
/// on small pictures and parallel AVX2 Paeth + dynamic Huffman zero-RLE stripes on large ones.
/// Polls `stop` on the calling thread (between 16-row bands on small pictures and between
/// stripe waves on large ones): returns `None` as soon as it returns true, or when `b` is not
/// valid.
///
/// Uses the same colour choice as [`encode_png`].
pub fn encode_png_fast(b: &Bitmap, stop: impl Fn() -> bool) -> Option<Vec<u8>> {
    png_bytes(b, true, &stop, None)
}

/// As [`encode_png_fast`], sharing an [`AtomicBool`] directly with the parallel stripe workers
/// so stale clipboard work cancels within 16 rows across every worker thread.
pub(crate) fn encode_png_fast_atomic(b: &Bitmap, stop: &AtomicBool) -> Option<Vec<u8>> {
    png_bytes(b, true, &|| stop.load(Ordering::Relaxed), Some(stop))
}

fn png_bytes(
    b: &Bitmap,
    fast: bool,
    stop: &impl Fn() -> bool,
    stop_atomic: Option<&AtomicBool>,
) -> Option<Vec<u8>> {
    if !valid_png_geometry(b.size, b.bgra.len()) {
        return None;
    }
    let stride = b.size.w as usize * 4;
    png_from_rows(
        b.size,
        |y| &b.bgra[y * stride..(y + 1) * stride],
        stop_atomic,
        |colour| encode_png_with(b, fast, colour, stop, stop_atomic),
    )
    .ok()
}

/// Choose the first PNG attempt from the final BGRA rows, after cropping and edits.
/// A single translucent pixel proves the need for RGBA. RGB conversion still checks
/// every unsampled pixel and can restart as usual.
pub(crate) fn png_from_rows<'a, T>(
    size: Size,
    row: impl Fn(usize) -> &'a [u8],
    stop: Option<&AtomicBool>,
    encode: impl Fn(png::ColorType) -> Result<T, Halt>,
) -> Result<T, Halt> {
    let height = size.h as usize;
    let first = row(0);
    let last = row(height - 1);
    let corners = [first, last]
        .iter()
        .all(|row| row[3] == 255 && row[row.len() - 1] == 255);
    // Keep the four corners for small and very wide pictures.
    let scan_rows = size.h >= 4096
        && u64::from(size.w) * u64::from(size.h) >= 1024 * 1024
        && last.len() <= 256 * 1024;
    if corners
        && (!scan_rows
            || (opaque_row(first)
                && opaque_row(last)
                && opaque_inside(height, last.len(), row, stop)?))
    {
        match encode(png::ColorType::Rgb) {
            Err(Halt::NotOpaque) => {}
            result => return result,
        }
    }
    encode(png::ColorType::Rgba)
}

fn opaque_row(row: &[u8]) -> bool {
    // Fold four BGRA pixels at a time without testing each channel separately.
    const ALPHA: u128 = 0xff00_0000_ff00_0000_ff00_0000_ff00_0000;
    let (quads, tail) = row.as_chunks::<16>();
    let bits = quads
        .iter()
        .fold(u128::MAX, |a, b| a & u128::from_le_bytes(*b));
    bits & ALPHA == ALPHA && tail.as_chunks::<4>().0.iter().all(|p| p[3] == 255)
}

/// Look just above the bottom edge where a late restart costs the most, and
/// across the height for gaps between monitors. Each part visits at most
/// 1 MiB, 256 rows and 1/128 of the height, even for a very narrow crop.
fn opaque_inside<'a>(
    height: usize,
    stride: usize,
    row: impl Fn(usize) -> &'a [u8],
    stop: Option<&AtomicBool>,
) -> Result<bool, Halt> {
    let count = (height / 128).min((1024 * 1024) / stride).min(256);
    let last = height - 1;
    let end = last - count;
    let spaced = (1..end).step_by((end - 1).div_ceil(count));
    for y in (end..last).rev().chain(spaced) {
        if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            return Err(Halt::Nothing);
        }
        if !opaque_row(row(y)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Why [`encode_png_with`] gave no PNG.
pub(crate) enum Halt {
    /// Asked for RGB, and a pixel was not opaque.
    NotOpaque,
    /// Stopped, or the encoder failed.
    Nothing,
}

impl From<png::EncodingError> for Halt {
    fn from(_: png::EncodingError) -> Halt {
        Halt::Nothing
    }
}

impl From<std::io::Error> for Halt {
    fn from(_: std::io::Error) -> Halt {
        Halt::Nothing
    }
}

/// Shared PNG encoder for [`encode_png`] (`fast` false: default zlib level and adaptive
/// filter) and [`encode_png_fast`] (`fast`: Paeth filter with `fdeflate` on small pictures and
/// parallel AVX2 Paeth + dynamic Huffman zero-RLE stripes on large pictures).
///
/// Why Paeth for the fast one (perf3, 2026-12-11, headless bench over plain UI, text, photo,
/// mixed and transparent pictures): fdeflate after Paeth alone was no slower than after the
/// adaptive filter on every picture (median 7 % less time, 0 to 23 %), as it skips trying
/// five filters per row, for files 1 to 13 % larger. Up was quicker still but made files up to
/// 2.7 times as large; zlib level 1 is quicker on text but five times slower on photos.
fn encode_png_with(
    b: &Bitmap,
    fast: bool,
    colour: png::ColorType,
    stop: &impl Fn() -> bool,
    stop_atomic: Option<&AtomicBool>,
) -> Result<Vec<u8>, Halt> {
    if crate::png_parallel::should_parallelize(b, fast) {
        return crate::png_parallel::encode_parallel(b, fast, colour, stop, stop_atomic);
    }
    let w = b.size.w as usize;
    let band_bgra = w
        .checked_mul(4)
        .and_then(|n| n.checked_mul(BAND_ROWS))
        .ok_or(Halt::Nothing)?;
    let channels = if colour == png::ColorType::Rgb { 3 } else { 4 };
    let band_out = w
        .checked_mul(channels)
        .and_then(|n| n.checked_mul(BAND_ROWS.min(b.size.h as usize)))
        .ok_or(Halt::Nothing)?;
    let mut out = Vec::with_capacity((b.bgra.len() / 16).min(2 * 1024 * 1024));
    let mut encoder = png::Encoder::new(&mut out, b.size.w, b.size.h);
    encoder.set_color(colour);
    encoder.set_depth(png::BitDepth::Eight);
    if fast {
        encoder.set_deflate_compression(png::DeflateCompression::FdeflateUltraFast);
        encoder.set_filter(png::Filter::Paeth);
    }
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer_with_size(CHUNK_BYTES)?;
    with_band_scratch(band_out, |px| -> Result<(), Halt> {
        if colour == png::ColorType::Rgb {
            for band in b.bgra.chunks(band_bgra) {
                if stop() {
                    return Err(Halt::Nothing);
                }
                let slice = &mut px[..band.len() / 4 * 3];
                if !to_rgb(band, slice) {
                    return Err(Halt::NotOpaque);
                }
                stream.write_all(slice)?;
            }
        } else {
            for band in b.bgra.chunks(band_bgra) {
                if stop() {
                    return Err(Halt::Nothing);
                }
                let slice = &mut px[..band.len()];
                to_rgba(band, slice);
                stream.write_all(slice)?;
            }
        }
        Ok(())
    })?;
    stream.finish()?;
    writer.finish()?;
    // Kept until a program asks for it, maybe for hours: trim large excess capacity without
    // triggering a second buffer allocation when spare capacity is already small.
    if fast {
        let spare = out.capacity().saturating_sub(out.len());
        if spare > (out.len() / 4).max(64 * 1024) {
            out.shrink_to_fit();
        }
    }
    Ok(out)
}

/// The most bytes a decoded picture (4 per pixel) may take: 16384 x 16384, Direct2D's
/// largest bitmap. A picture from outside (the clipboard) claiming more in its header is
/// refused before anything is allocated for it.
pub const MAX_DECODED_BYTES: u64 = 1 << 30;

/// Whether a picture of `w` by `h` pixels may be decoded: it has pixels and takes at most
/// [`MAX_DECODED_BYTES`].
pub fn decodable(w: u32, h: u32) -> bool {
    let bytes = (u64::from(w) * u64::from(h)).checked_mul(4);
    w > 0 && h > 0 && bytes.is_some_and(|n| n <= MAX_DECODED_BYTES)
}

/// A picture pasted from the clipboard may have up to 30,000 rows at the width of a
/// 5K monitor (153.6 million pixels, 614 MB decoded). Check the header before allocating
/// or decoding so a small file cannot make Facet fill a gibibyte.
pub const MAX_PASTED_PIXELS: u64 = 5_120 * 30_000;

/// Whether a picture of `w` by `h` pixels pasted from outside may be decoded: it is
/// [`decodable`] and has at most [`MAX_PASTED_PIXELS`].
pub fn pastable(w: u32, h: u32) -> bool {
    decodable(w, h) && u64::from(w) * u64::from(h) <= MAX_PASTED_PIXELS
}

/// A PNG of any colour type, as a premultiplied bitmap. `None` if it does not decode.
///
/// One buffer, one pass: the rows are decoded straight into the bitmap's own buffer and
/// turned into premultiplied BGRA where they lie (backwards for fewer than 4 bytes a pixel,
/// so no pixel is overwritten before it is read); opaque pixels only swap red and blue.
pub fn decode_png(bytes: &[u8]) -> Option<Bitmap> {
    decode_png_from(bytes, false)
}

/// A clipboard PNG, oriented as when opened from a file. Refuse a header larger
/// than [`pastable`] allows before allocating pixels or applying orientation.
pub fn decode_pasted_png(bytes: &[u8]) -> Option<Bitmap> {
    decode_png_from(bytes, true)
}

fn decode_png_from(bytes: &[u8], pasted: bool) -> Option<Bitmap> {
    // The default limit (64 MiB) is below a picture spanning several 4K monitors.
    let limits = png::Limits { bytes: 1 << 30 };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    // png's limits leave out the output buffer, sized from the header alone.
    let (w, h) = (reader.info().width, reader.info().height);
    let len = reader.output_buffer_size()?;
    let fits = if pasted { pastable } else { decodable };
    if !fits(w, h) || len as u64 > MAX_DECODED_BYTES {
        return None;
    }
    if pasted && let Some(bitmap) = crate::open::oriented_paste(bytes).ok()? {
        return Some(bitmap);
    }
    // Zeroed by the system as it is first touched, not by a pass of its own.
    let mut bgra = vec![0; (w as usize * h as usize * 4).max(len)];
    let info = reader.next_frame(&mut bgra).ok()?;
    let samples = info.color_type.samples();
    let size = Size {
        w: info.width,
        h: info.height,
    };
    let pixels = size.w as usize * size.h as usize;
    if info.bit_depth != png::BitDepth::Eight
        || !(1..=4).contains(&samples)
        || info.line_size != size.w as usize * samples
        || pixels * 4 > bgra.len()
    {
        return None;
    }
    bgra.truncate(pixels * 4);
    match samples {
        4 => rgba_to_bgra_in_place(&mut bgra),
        3 => rgb_to_bgra_in_place(&mut bgra),
        _ => grey_to_bgra_in_place(&mut bgra, samples),
    }
    Some(Bitmap { size, bgra })
}

/// Straight RGBA pixels into premultiplied BGRA, in place; opaque runs only swap red and blue.
fn rgba_to_bgra_in_place(px: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { rgba_to_bgra_in_place_avx2(px) };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe { rgba_to_bgra_in_place_ssse3(px) };
            return;
        }
    }
    rgba_to_bgra_in_place_scalar(px);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn rgba_to_bgra_in_place_avx2(px: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_add_epi16, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256,
        _mm256_movemask_epi8, _mm256_mullo_epi16, _mm256_or_si256, _mm256_packus_epi16,
        _mm256_set1_epi8, _mm256_set1_epi16, _mm256_set1_epi32, _mm256_setr_epi8,
        _mm256_setzero_si256, _mm256_shuffle_epi8, _mm256_shufflehi_epi16, _mm256_shufflelo_epi16,
        _mm256_srli_epi16, _mm256_storeu_si256, _mm256_unpackhi_epi8, _mm256_unpacklo_epi8,
    };

    const ALPHA_MASK: u32 = 0x8888_8888;
    let blocks = px.len() / 32;
    let shuf_rb = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, 2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11,
        14, 13, 12, 15,
    );
    let all_ff = _mm256_set1_epi8(-1);
    let zero = _mm256_setzero_si256();
    let ptr = px.as_mut_ptr();

    for k in 0..blocks {
        let off = k * 32;
        // SAFETY: `k < blocks` ensures `off + 32 <= px.len()`.
        unsafe {
            let v = _mm256_loadu_si256(ptr.add(off).cast::<__m256i>());
            let opaque_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, all_ff)) as u32;
            if opaque_mask & ALPHA_MASK == ALPHA_MASK {
                _mm256_storeu_si256(
                    ptr.add(off).cast::<__m256i>(),
                    _mm256_shuffle_epi8(v, shuf_rb),
                );
            } else {
                let zero_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, zero)) as u32;
                if zero_mask & ALPHA_MASK == ALPHA_MASK {
                    _mm256_storeu_si256(ptr.add(off).cast::<__m256i>(), zero);
                } else {
                    // Exact premultiply for all `(c, a)` in `0..=255 x 0..=255`:
                    // `p = c * a + 128`, `((p + (p >> 8)) >> 8) == (c * a + 127) / 255`.
                    let c128 = _mm256_set1_epi16(128);
                    let rgb_mask = _mm256_set1_epi32(0x00ff_ffff);
                    let a_mask = _mm256_set1_epi32(0xff00_0000u32 as i32);
                    let bgra = _mm256_shuffle_epi8(v, shuf_rb);
                    let lo = _mm256_unpacklo_epi8(bgra, zero);
                    let hi = _mm256_unpackhi_epi8(bgra, zero);
                    let a_lo = _mm256_shufflehi_epi16::<0xFF>(_mm256_shufflelo_epi16::<0xFF>(lo));
                    let a_hi = _mm256_shufflehi_epi16::<0xFF>(_mm256_shufflelo_epi16::<0xFF>(hi));
                    let p_lo = _mm256_add_epi16(_mm256_mullo_epi16(lo, a_lo), c128);
                    let p_hi = _mm256_add_epi16(_mm256_mullo_epi16(hi, a_hi), c128);
                    let r_lo =
                        _mm256_srli_epi16(_mm256_add_epi16(p_lo, _mm256_srli_epi16(p_lo, 8)), 8);
                    let r_hi =
                        _mm256_srli_epi16(_mm256_add_epi16(p_hi, _mm256_srli_epi16(p_hi, 8)), 8);
                    let packed = _mm256_packus_epi16(r_lo, r_hi);
                    let out = _mm256_or_si256(
                        _mm256_and_si256(packed, rgb_mask),
                        _mm256_and_si256(bgra, a_mask),
                    );
                    _mm256_storeu_si256(ptr.add(off).cast::<__m256i>(), out);
                }
            }
        }
    }
    rgba_to_bgra_in_place_scalar(&mut px[blocks * 32..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn rgba_to_bgra_in_place_ssse3(px: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8, _mm_setr_epi8,
        _mm_setzero_si128, _mm_shuffle_epi8, _mm_storeu_si128,
    };

    const ALPHA_MASK: i32 = 0x8888;
    let blocks = px.len() / 16;
    let shuf_rb = _mm_setr_epi8(2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15);
    let all_ff = _mm_set1_epi8(-1);
    let zero = _mm_setzero_si128();
    let ptr = px.as_mut_ptr();

    for k in 0..blocks {
        let off = k * 16;
        // SAFETY: `k < blocks` ensures `off + 16 <= px.len()`.
        unsafe {
            let v = _mm_loadu_si128(ptr.add(off).cast::<__m128i>());
            let opaque_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, all_ff));
            if opaque_mask & ALPHA_MASK == ALPHA_MASK {
                _mm_storeu_si128(ptr.add(off).cast::<__m128i>(), _mm_shuffle_epi8(v, shuf_rb));
            } else {
                let zero_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, zero));
                if zero_mask & ALPHA_MASK == ALPHA_MASK {
                    _mm_storeu_si128(ptr.add(off).cast::<__m128i>(), zero);
                } else {
                    for p in px[off..off + 16].as_chunks_mut::<4>().0 {
                        *p = premultiply([p[2], p[1], p[0], p[3]]);
                    }
                }
            }
        }
    }
    rgba_to_bgra_in_place_scalar(&mut px[blocks * 16..]);
}

fn rgba_to_bgra_in_place_scalar(px: &mut [u8]) {
    let (quads, rest) = px.as_chunks_mut::<16>();
    for q in quads {
        let s = *q;
        if s[3] & s[7] & s[11] & s[15] == 255 {
            *q = [
                s[2], s[1], s[0], 255, s[6], s[5], s[4], 255, s[10], s[9], s[8], 255, s[14], s[13],
                s[12], 255,
            ];
        } else {
            for p in q.as_chunks_mut::<4>().0 {
                *p = premultiply([p[2], p[1], p[0], p[3]]);
            }
        }
    }
    for p in rest.as_chunks_mut::<4>().0 {
        *p = premultiply([p[2], p[1], p[0], p[3]]);
    }
}

/// RGB pixels packed at the start of `px` into opaque BGRA filling all of it, in place:
/// from the last pixel back, as pixel `i` lands at `4 i`, never below its own `3 i`.
fn rgb_to_bgra_in_place(px: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: runtime-checked SSSE3 support above.
        unsafe { rgb_to_bgra_in_place_ssse3(px) };
        return;
    }
    rgb_to_bgra_in_place_scalar(px);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn rgb_to_bgra_in_place_ssse3(px: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setr_epi8, _mm_shuffle_epi8,
        _mm_storeu_si128,
    };

    let mut i = px.len() / 4;
    while !i.is_multiple_of(4) {
        i -= 1;
        let [r, g, b] = [px[3 * i], px[3 * i + 1], px[3 * i + 2]];
        px[4 * i..4 * i + 4].copy_from_slice(&[b, g, r, 255]);
    }
    let shuf = _mm_setr_epi8(2, 1, 0, -1, 5, 4, 3, -1, 8, 7, 6, -1, 11, 10, 9, -1);
    let alpha_ff = _mm_set1_epi32(0xff00_0000u32 as i32);
    let ptr = px.as_mut_ptr();
    // Each step loads 16 bytes at `3 * i` (using only `0..12`, all strictly inside `px` since
    // `3 * i + 16 <= 4 * (i + 4) <= px.len()`) and writes 16 bytes at `4 * i` (`>= 3 * i`).
    while i > 0 {
        i -= 4;
        // SAFETY: `i + 4 <= px.len() / 4`, so `4 * i + 16 <= px.len()` and
        // `3 * i + 16 <= 4 * i + 16 <= px.len()`. Load completes before store; earlier
        // iterations wrote at offsets `>= 4 * (i + 4) = 4 * i + 16 >= 3 * i + 16`.
        unsafe {
            let v = _mm_loadu_si128(ptr.add(3 * i).cast::<__m128i>());
            let bgra = _mm_or_si128(_mm_shuffle_epi8(v, shuf), alpha_ff);
            _mm_storeu_si128(ptr.add(4 * i).cast::<__m128i>(), bgra);
        }
    }
}

fn rgb_to_bgra_in_place_scalar(px: &mut [u8]) {
    let mut i = px.len() / 4;
    while !i.is_multiple_of(4) {
        i -= 1;
        let [r, g, b] = [px[3 * i], px[3 * i + 1], px[3 * i + 2]];
        px[4 * i..4 * i + 4].copy_from_slice(&[b, g, r, 255]);
    }
    while i > 0 {
        i -= 4;
        let mut s = [0; 12];
        s.copy_from_slice(&px[3 * i..3 * i + 12]);
        px[4 * i..4 * i + 16].copy_from_slice(&[
            s[2], s[1], s[0], 255, s[5], s[4], s[3], 255, s[8], s[7], s[6], 255, s[11], s[10],
            s[9], 255,
        ]);
    }
}

/// Grey (1 sample) or grey and alpha (2) pixels packed at the start of `px` into
/// premultiplied BGRA filling all of it, in place, from the last pixel back.
fn grey_to_bgra_in_place(px: &mut [u8], samples: usize) {
    for i in (0..px.len() / 4).rev() {
        let v = px[samples * i];
        let a = if samples == 2 {
            px[samples * i + 1]
        } else {
            255
        };
        px[4 * i..4 * i + 4].copy_from_slice(&premultiply([v, v, v, a]));
    }
}

/// `b` as a baseline JPEG with `quality` from 0 to 100 (higher is better; above 100 counts as
/// 100). Transparent and partly transparent pixels are put on white. Uses Windows Imaging
/// Component and works on any thread.
///
/// Empty if `b` is not valid or Windows Imaging Component fails.
pub fn encode_jpg(b: &Bitmap, quality: u8) -> Vec<u8> {
    if !is_valid(b) {
        return Vec::new();
    }
    jpg_bytes(b, quality).unwrap_or_default()
}

/// A failure with no Windows code of its own.
fn failed() -> Error {
    E_FAIL.into()
}

/// Writes premultiplied BGRA pixels of `bgra` composited over white into `bgr` (3 bytes each).
fn bgra_to_bgr_over_white(bgra: &[u8], bgr: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: runtime-checked SSSE3 support above.
        unsafe { bgra_to_bgr_over_white_ssse3(bgra, bgr) };
        return;
    }
    bgra_to_bgr_over_white_scalar(bgra, bgr);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn bgra_to_bgr_over_white_ssse3(bgra: &[u8], bgr: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_adds_epu8, _mm_loadu_si128, _mm_set1_epi8, _mm_setr_epi8, _mm_shuffle_epi8,
        _mm_storeu_si128, _mm_sub_epi8,
    };

    // `_mm_storeu_si128` writes 16 bytes at `k * 12`, so keep `k * 12 + 16 <= bgr.len()`.
    let quads = if bgr.len() >= 16 && bgra.len() >= 16 {
        ((bgr.len() - 16) / 12 + 1).min(bgra.len() / 16)
    } else {
        0
    };
    let all_ff = _mm_set1_epi8(-1);
    let shuf_a = _mm_setr_epi8(3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15);
    let shuf_bgr = _mm_setr_epi8(0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1);
    let src_ptr = bgra.as_ptr();
    let dst_ptr = bgr.as_mut_ptr();
    for k in 0..quads {
        // SAFETY: `k < quads` guarantees `k * 16 + 16 <= bgra.len()` and `k * 12 + 16 <= bgr.len()`.
        unsafe {
            let v = _mm_loadu_si128(src_ptr.add(k * 16).cast::<__m128i>());
            // Premultiplied over white: `c.saturating_add(255 - a)` (identity when `a == 255`).
            let white = _mm_sub_epi8(all_ff, _mm_shuffle_epi8(v, shuf_a));
            let over = _mm_adds_epu8(v, white);
            let packed = _mm_shuffle_epi8(over, shuf_bgr);
            _mm_storeu_si128(dst_ptr.add(k * 12).cast::<__m128i>(), packed);
        }
    }
    bgra_to_bgr_over_white_scalar(&bgra[quads * 16..], &mut bgr[quads * 12..]);
}

fn bgra_to_bgr_over_white_scalar(bgra: &[u8], bgr: &mut [u8]) {
    // Premultiplied colour over white: c + (255 - a).
    for (to, &[pb, pg, pr, pa]) in bgr
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(bgra.as_chunks::<4>().0)
    {
        let white = 255 - pa;
        *to = [
            pb.saturating_add(white),
            pg.saturating_add(white),
            pr.saturating_add(white),
        ];
    }
}

fn jpg_bytes(b: &Bitmap, quality: u8) -> WinResult<Vec<u8>> {
    jpg_with_rows(b, quality, None)
}

pub(crate) fn jpg_with_rows(
    b: &Bitmap,
    quality: u8,
    edited: Option<&crate::save::EditedPicture>,
) -> WinResult<Vec<u8>> {
    let size = edited.map_or(b.size, crate::save::EditedPicture::size);
    let (w, h) = (size.w, size.h);
    let stride = w.checked_mul(3).ok_or_else(failed)?;
    let row_bgra = (w as usize).checked_mul(4).ok_or_else(failed)?;
    let band_rows = BAND_ROWS.min(h as usize);
    let band_bgra = row_bgra.checked_mul(band_rows).ok_or_else(failed)?;
    let band_bgr_bytes = (stride as usize)
        .checked_mul(band_rows)
        .ok_or_else(failed)?;
    // `WritePixels` takes the buffer length as a `u32`.
    if u32::try_from(band_bgr_bytes).is_err() {
        return Err(failed());
    }

    let _com = Com::init(COINIT_MULTITHREADED)?;
    // SAFETY: COM is initialised on this thread for the whole function (`_com`). Every
    // pointer passed below points at a live local of the right type, and every interface is
    // used only while the value holding it is alive.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut options = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or_else(failed)?;
        if let Some(options) = &options {
            let mut name: Vec<u16> = "ImageQuality".encode_utf16().chain([0]).collect();
            let property = PROPBAG2 {
                pstrName: PWSTR(name.as_mut_ptr()),
                ..Default::default()
            };
            let value = VARIANT {
                Anonymous: VARIANT_0 {
                    Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                        vt: VT_R4,
                        wReserved1: 0,
                        wReserved2: 0,
                        wReserved3: 0,
                        Anonymous: VARIANT_0_0_0 {
                            fltVal: f32::from(quality.min(100)) / 100.0,
                        },
                    }),
                },
            };
            options.Write(1, &property, &value)?;
        }
        frame.Initialize(options.as_ref())?;
        frame.SetSize(w, h)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        if format != GUID_WICPixelFormat24bppBGR {
            return Err(failed());
        }
        with_band_scratch(band_bgr_bytes, |bgr| -> WinResult<()> {
            if let Some(edited) = edited {
                for start in (0..h as usize).step_by(band_rows) {
                    let end = (start + band_rows).min(h as usize);
                    let rows = u32::try_from(end - start).map_err(|_| failed())?;
                    let out = &mut bgr[..(end - start) * stride as usize];
                    if let Some(band) = edited.original_band(start, end) {
                        bgra_to_bgr_over_white(band, out);
                    } else {
                        for (y, row) in (start..end).zip(out.chunks_exact_mut(stride as usize)) {
                            bgra_to_bgr_over_white(edited.row(y), row);
                        }
                    }
                    frame.WritePixels(rows, stride, out)?;
                }
            } else {
                for band in b.bgra.chunks(band_bgra) {
                    let rows = u32::try_from(band.len() / row_bgra).map_err(|_| failed())?;
                    let out_len = band.len() / 4 * 3;
                    bgra_to_bgr_over_white(band, &mut bgr[..out_len]);
                    frame.WritePixels(rows, stride, &bgr[..out_len])?;
                }
            }
            Ok(())
        })?;
        frame.Commit()?;
        encoder.Commit()?;
        stream_bytes(&stream)
    }
}

/// The bytes written to a stream made by `CreateStreamOnHGlobal`.
///
/// # Safety
/// COM must be initialised on this thread, and `stream` must be backed by an HGLOBAL.
unsafe fn stream_bytes(stream: &IStream) -> WinResult<Vec<u8>> {
    let mut end = 0u64;
    // SAFETY: `end` is a live local; the stream is valid while `stream` is borrowed.
    unsafe { stream.Seek(0, STREAM_SEEK_END, Some(&mut end))? };
    let len = usize::try_from(end).map_err(|_| failed())?;
    // SAFETY: the stream was made on an HGLOBAL, which it keeps while it lives.
    let memory = unsafe { GetHGlobalFromStream(stream)? };
    // SAFETY: `memory` is the stream's live HGLOBAL; it is unlocked again below.
    let data = unsafe { GlobalLock(memory) }.cast::<u8>().cast_const();
    if data.is_null() {
        return Err(Error::from_thread());
    }
    // SAFETY: the locked block holds `GlobalSize` bytes, of which the first `len` were
    // written by the encoder; the slice is copied before the block is unlocked.
    let bytes = unsafe {
        let len = len.min(GlobalSize(memory));
        std::slice::from_raw_parts(data, len).to_vec()
    };
    // SAFETY: matches the `GlobalLock` above. It reports a "failure" with no error code when
    // the lock count reaches zero, which is the expected case, so the result is ignored.
    let _ = unsafe { GlobalUnlock(memory) };
    Ok(bytes)
}

/// A JPEG decoded with Windows Imaging Component, as BGRA (alpha 255).
#[cfg(test)]
pub(crate) fn decode_with_wic(bytes: &[u8]) -> WinResult<Bitmap> {
    use windows::Win32::Graphics::Imaging::{
        GUID_WICPixelFormat32bppBGRA, WICConvertBitmapSource, WICDecodeMetadataCacheOnDemand,
    };
    let _com = Com::init(COINIT_MULTITHREADED)?;
    // SAFETY: COM is initialised on this thread; `bytes` outlives the stream reading it.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(
            &stream,
            std::ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)?;
        let (mut w, mut h) = (0, 0);
        source.GetSize(&mut w, &mut h)?;
        let mut b = Bitmap::new(Size { w, h });
        source.CopyPixels(std::ptr::null(), w * 4, &mut b.bgra)?;
        Ok(b)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use snip_geometry::{Bitmap, Size};
    use std::cell::Cell;

    /// Straight-alpha BGRA of the test picture at `x`, `y`. The partly transparent pixels use
    /// alpha 51 and colours that are multiples of 5, so premultiplying them is exact.
    fn straight(x: u32, y: u32) -> [u8; 4] {
        match (x * 7 + y * 3) % 4 {
            0 => [0, 0, 0, 0],
            1 => [((x * 5) % 255) as u8, ((y * 5) % 255) as u8, 200, 51],
            _ => [(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8, 255],
        }
    }

    /// The test picture, premultiplied as `Bitmap` holds it.
    pub(crate) fn pattern(w: u32, h: u32) -> Bitmap {
        let mut b = Bitmap::new(Size { w, h });
        for y in 0..h {
            for x in 0..w {
                let [sb, sg, sr, a] = straight(x, y);
                let pre = |c: u8| (u32::from(c) * u32::from(a) / 255) as u8;
                let at = ((y * w + x) * 4) as usize;
                b.bgra[at..at + 4].copy_from_slice(&[pre(sb), pre(sg), pre(sr), a]);
            }
        }
        b
    }

    #[test]
    fn png_round_trips() {
        let b = pattern(64, 64);
        let bytes = encode_png(&b);
        let mut reader = png::Decoder::new(std::io::Cursor::new(&bytes))
            .read_info()
            .unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (64, 64));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        for y in 0..64 {
            for x in 0..64 {
                let [sb, sg, sr, a] = straight(x, y);
                let at = ((y * 64 + x) * 4) as usize;
                assert_eq!(buf[at..at + 4], [sr, sg, sb, a], "pixel {x},{y}");
            }
        }
    }

    /// Check a complete PNG stream and return the still-filtered rows and IDAT chunk count.
    #[track_caller]
    pub(crate) fn inflate_idat(bytes: &[u8]) -> (Vec<u8>, usize) {
        use std::io::Read;

        let mut pos = 8;
        let mut idat = Vec::new();
        let mut chunks = 0;
        while pos < bytes.len() {
            let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let end = pos + 8 + len;
            if &bytes[pos + 4..pos + 8] == b"IDAT" {
                assert!(len <= CHUNK_BYTES, "IDAT len {len} > {CHUNK_BYTES}");
                idat.extend_from_slice(&bytes[pos + 8..end]);
                chunks += 1;
            }
            pos = end + 4;
        }
        assert_eq!(pos, bytes.len());
        assert_eq!(&bytes[pos - 8..pos - 4], b"IEND");
        let mut z = flate2::read::ZlibDecoder::new(&idat[..]);
        let mut raw = Vec::new();
        z.read_to_end(&mut raw).unwrap();
        assert_eq!(z.total_in(), idat.len() as u64);
        (raw, chunks)
    }

    #[track_caller]
    pub(crate) fn check_paeth(bytes: &[u8], size: Size, channels: usize) {
        let (raw, _) = inflate_idat(bytes);
        let row = 1 + size.w as usize * channels;
        assert_eq!(raw.len(), row * size.h as usize);
        assert!(
            raw.chunks(row).all(|r| r[0] == 4),
            "a row not filtered with Paeth"
        );
    }

    #[test]
    fn a_fast_png_filters_every_row_with_paeth() {
        let b = pattern(64, BAND_ROWS as u32 * 2 + 3);
        let png = encode_png_fast(&b, || false).unwrap();
        // Mixed alpha, including a partial final band, must survive either encoder.
        assert_eq!(decode_png(&png).as_ref(), Some(&b));
        assert_eq!(decode_png(&encode_png(&b)).as_ref(), Some(&b));
        check_paeth(&png, b.size, 4);
    }

    /// A PNG whose header claims a picture far too large to hold (as one on the clipboard
    /// could) is refused before its pixels are allocated, instead of aborting the program.
    #[test]
    fn a_png_claiming_a_huge_picture_is_refused() {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1_000_000, 1_000_000);
            encoder.set_color(png::ColorType::Rgba);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_chunk(png::chunk::IDAT, &[0x78, 0x9c, 0x03, 0x00])
                .unwrap();
        }
        assert_eq!(decode_png(&bytes), None);
        assert!(!decodable(16_385, 16_384) && decodable(16_384, 16_384));
        assert!(!decodable(0, 1) && !decodable(u32::MAX, u32::MAX));
    }

    /// The colour type in the header of `bytes`.
    fn colour_of(bytes: &[u8]) -> png::ColorType {
        let reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        reader.info().color_type
    }

    /// The test picture with every pixel made opaque.
    fn opaque(w: u32, h: u32) -> Bitmap {
        let mut b = pattern(w, h);
        for px in b.bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        b
    }

    #[track_caller]
    pub(crate) fn check_png(b: &Bitmap, colour: png::ColorType) {
        for bytes in [encode_png(b), encode_png_fast(b, || false).unwrap()] {
            assert_eq!(colour_of(&bytes), colour);
            assert_eq!(decode_png(&bytes).as_ref(), Some(b));
        }
    }

    #[test]
    fn one_transparent_pixel_keeps_rgba() {
        let mut b = opaque(64, BAND_ROWS as u32 * 3);
        check_png(&b, png::ColorType::Rgb);
        // A non-corner pixel in the last band still forces a restart.
        let end = b.bgra.len();
        b.bgra[end - 8..end - 4].fill(0);
        check_png(&b, png::ColorType::Rgba);
    }

    #[test]
    fn a_gap_between_the_corners_skips_the_rgb_attempt() {
        let size = Size { w: 1024, h: 4096 };
        let row = vec![255; size.w as usize * 4];
        let mut last = row.clone();
        let attempts = |h, first: &[u8], last: &[u8]| {
            let count = Cell::new(0);
            let result = png_from_rows(
                Size { h, ..size },
                |y| {
                    if y == 0 {
                        first
                    } else if y + 1 == h as usize {
                        last
                    } else {
                        &row
                    }
                },
                None,
                |colour| {
                    count.set(count.get() + 1);
                    match colour {
                        // Simulate a transparent pixel further inside the picture.
                        png::ColorType::Rgb => Err(Halt::NotOpaque),
                        _ => Ok(colour),
                    }
                },
            );
            assert!(matches!(result, Ok(png::ColorType::Rgba)));
            count.get()
        };
        assert_eq!(attempts(size.h, &row, &last), 2);
        last[2048..2052].fill(0);
        assert_eq!(attempts(size.h, &row, &last), 1);
        assert_eq!(attempts(size.h, &last, &row), 1);
        assert_eq!(attempts(size.h - 1, &row, &last), 2);
    }

    #[test]
    fn narrow_png_alpha_checks_have_a_fixed_row_budget() {
        let size = Size {
            w: 1,
            h: MAX_PNG_DIM,
        };
        let row = [255; 4];
        let checked = Cell::new(0);
        let result = png_from_rows(
            size,
            |y| {
                assert!(y < size.h as usize);
                checked.set(checked.get() + 1);
                &row
            },
            None,
            Ok,
        );
        assert!(matches!(result, Ok(png::ColorType::Rgb)));
        assert!(
            checked.get() <= 2 + 2 * 256,
            "visited {} rows",
            checked.get()
        );
    }

    #[test]
    fn a_superseded_copy_stops_while_checking_for_alpha() {
        let size = Size { w: 1024, h: 4096 };
        let row = vec![255; size.w as usize * 4];
        let checked = Cell::new(0);
        let stop = AtomicBool::new(false);
        let result = png_from_rows(
            size,
            |_| {
                checked.set(checked.get() + 1);
                if checked.get() == 9 {
                    stop.store(true, Ordering::Relaxed);
                }
                &row
            },
            Some(&stop),
            Ok,
        );
        assert!(matches!(result, Err(Halt::Nothing)));
        assert_eq!(checked.get(), 9);
    }

    #[test]
    fn transparent_corners_take_one_pass_and_match_direct_rgba_encoding() {
        let w = 17;
        let h = BAND_ROWS * 3 + 1;
        let mut b = opaque(w as u32, h as u32);
        for i in [0, w - 1, (h - 1) * w, w * h - 1] {
            let corner = std::mem::take(&mut b.bgra.as_chunks_mut::<4>().0[i]);
            let bands = Cell::new(0);
            let fast = encode_png_fast(&b, || {
                bands.set(bands.get() + 1);
                false
            })
            .unwrap();
            assert_eq!(bands.get(), h.div_ceil(BAND_ROWS), "corner {i}");
            let rgba = |fast| encode_png_with(&b, fast, png::ColorType::Rgba, &|| false, None).ok();
            assert_eq!(Some(fast), rgba(true), "corner {i} fast");
            assert_eq!(Some(encode_png(&b)), rgba(false), "corner {i} default");
            b.bgra.as_chunks_mut::<4>().0[i] = corner;
        }
    }

    /// The decoder as it was (a second full-size buffer, pixel by pixel): what
    /// [`decode_png`] must give, and its time before.
    fn decode_png_two_pass(bytes: &[u8]) -> Option<Bitmap> {
        // The default limit (64 MiB) is below a picture spanning several 4K monitors.
        let limits = png::Limits { bytes: 1 << 30 };
        let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().ok()?;
        // png's limits leave out the output buffer, sized from the header alone.
        let (w, h) = (reader.info().width, reader.info().height);
        let len = reader.output_buffer_size()?;
        if !decodable(w, h) || len as u64 > MAX_DECODED_BYTES {
            return None;
        }
        let mut buf = vec![0; len];
        let info = reader.next_frame(&mut buf).ok()?;
        let samples = info.color_type.samples();
        let size = Size {
            w: info.width,
            h: info.height,
        };
        let mut bgra = Vec::with_capacity(size.w as usize * size.h as usize * 4);
        for y in 0..info.height as usize {
            let row = buf
                .get(y * info.line_size..)?
                .get(..info.width as usize * samples)?;
            for s in row.chunks_exact(samples) {
                let (r, g, b, a) = match *s {
                    [v] => (v, v, v, 255),
                    [v, a] => (v, v, v, a),
                    [r, g, b] => (r, g, b, 255),
                    [r, g, b, a] => (r, g, b, a),
                    _ => return None,
                };
                bgra.extend_from_slice(&premultiply([b, g, r, a]));
            }
        }
        Some(Bitmap { size, bgra })
    }

    /// Every colour type and bit depth, widths not a multiple of 4: the
    /// one-pass decoder gives what the two-pass one gave.
    #[test]
    fn decode_matches_the_two_pass_decoder_for_every_colour_type() {
        use png::{BitDepth, ColorType};
        let (w, h) = (13u32, 7u32);
        let kinds = [
            (ColorType::Grayscale, BitDepth::Eight, 1),
            (ColorType::Grayscale, BitDepth::Sixteen, 2),
            (ColorType::GrayscaleAlpha, BitDepth::Eight, 2),
            (ColorType::Rgb, BitDepth::Eight, 3),
            (ColorType::Rgb, BitDepth::Sixteen, 6),
            (ColorType::Rgba, BitDepth::Eight, 4),
            (ColorType::Rgba, BitDepth::Sixteen, 8),
        ];
        for (colour, depth, bytes_pp) in kinds {
            let data: Vec<u8> = (0..w * h * bytes_pp)
                .map(|i| (i.wrapping_mul(37) ^ (i >> 3)) as u8)
                .collect();
            let mut png_bytes = Vec::new();
            {
                let mut e = png::Encoder::new(&mut png_bytes, w, h);
                e.set_color(colour);
                e.set_depth(depth);
                let mut wr = e.write_header().unwrap();
                wr.write_image_data(&data).unwrap();
            }
            let want = decode_png_two_pass(&png_bytes);
            assert!(want.is_some(), "{colour:?} {depth:?}");
            assert_eq!(decode_png(&png_bytes), want, "{colour:?} {depth:?}");
        }
        // Opaque and partly transparent pictures of odd widths, through the encoders.
        for w in [1, 3, 5, 6, 7, 9] {
            for b in [opaque(w, 5), pattern(w, 5)] {
                let bytes = encode_png(&b);
                assert_eq!(decode_png(&bytes), decode_png_two_pass(&bytes));
                assert_eq!(decode_png(&bytes).as_ref(), Some(&b));
            }
        }
    }

    /// Provisional timing of a 4K picture, opaque (RGB) and with one transparent pixel
    /// (RGBA). In release, as the conversion is not optimised in debug: `cargo nextest run
    /// -p snip-output --features manual-benches --cargo-profile release --run-ignored only
    /// --no-capture png_4k`
    #[cfg(feature = "manual-benches")]
    #[test]
    #[ignore = "timing, run by hand"]
    fn png_4k_timing() {
        use std::time::Instant;
        let (w, h) = (3840u32, 2160u32);
        let mut b = Bitmap::new(Size { w, h });
        // Gradients, a fine xor texture and a band of hashed noise: neither flat nor random.
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                let noise = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 24;
                let px = if (y / 270) % 3 == 1 {
                    [noise as u8, (x ^ y) as u8, (y * 255 / h) as u8, 255]
                } else {
                    [
                        (x * 255 / w) as u8,
                        (y * 255 / h) as u8,
                        ((x ^ y) & 0x3F) as u8,
                        255,
                    ]
                };
                b.bgra[at..at + 4].copy_from_slice(&px);
            }
        }
        let mut cut = b.clone();
        cut.bgra[..4].fill(0);
        let best = |f: &dyn Fn() -> Vec<u8>| {
            let mut times = Vec::new();
            let mut len = 0;
            for _ in 0..3 {
                let t = Instant::now();
                len = f().len();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            (times.into_iter().fold(f64::MAX, f64::min), len)
        };
        for (name, pic) in [("opaque, RGB", &b), ("one transparent pixel, RGBA", &cut)] {
            let (ms, len) = best(&|| encode_png(pic));
            println!("encode_png      {name}: {ms:.1} ms, {len} bytes");
            let (ms, len) = best(&|| encode_png_fast(pic, || false).unwrap());
            println!("encode_png_fast {name}: {ms:.1} ms, {len} bytes");
        }
    }

    #[test]
    fn a_stopped_encode_gives_no_png_and_ends_at_once() {
        // Several bands of rows; told to stop when it asks the second time.
        let b = pattern(8, BAND_ROWS as u32 * 4);
        let asked = Cell::new(0);
        let stop = || {
            asked.set(asked.get() + 1);
            asked.get() >= 2
        };
        assert_eq!(encode_png_fast(&b, stop), None);
        assert_eq!(asked.get(), 2, "went on after being told to stop");
    }

    #[test]
    fn jpg_puts_transparent_pixels_on_white() {
        // Left half transparent, right half opaque black.
        let mut b = Bitmap::new(Size { w: 32, h: 16 });
        for y in 0..16 {
            for x in 16..32 {
                b.bgra[((y * 32 + x) * 4 + 3) as usize] = 255;
            }
        }
        let bytes = encode_jpg(&b, 95);
        assert_eq!(bytes.get(..2), Some(&[0xFF, 0xD8][..]), "not a JPEG");
        let decoded = crate::encode::decode_with_wic(&bytes).unwrap();
        assert_eq!(decoded.size, b.size);
        let white = decoded.pixel(4, 8).unwrap();
        let black = decoded.pixel(27, 8).unwrap();
        assert!(white[..3].iter().all(|c| *c >= 245), "left half {white:?}");
        assert!(black[..3].iter().all(|c| *c <= 10), "right half {black:?}");
    }

    #[test]
    fn multi_band_jpg_round_trips() {
        // Taller than BAND_ROWS so WIC receives several WritePixels bands.
        let (w, h) = (64u32, BAND_ROWS as u32 * 3 + 5);
        let mut b = Bitmap::new(Size { w, h });
        for y in 0..h {
            for x in 0..w {
                let at = ((y * w + x) * 4) as usize;
                let px = if y < BAND_ROWS as u32 {
                    [0, 0, 0, 0] // transparent -> white
                } else if y < BAND_ROWS as u32 * 2 {
                    [20, 40, 220, 255] // opaque red
                } else {
                    [220, 40, 20, 255] // opaque blue
                };
                b.bgra[at..at + 4].copy_from_slice(&px);
            }
        }
        let bytes = encode_jpg(&b, 95);
        let decoded = crate::encode::decode_with_wic(&bytes).unwrap();
        assert_eq!(decoded.size, b.size);
        let top = decoded.pixel(32, 4).unwrap();
        let mid = decoded.pixel(32, BAND_ROWS as u32 + 8).unwrap();
        let bot = decoded.pixel(32, BAND_ROWS as u32 * 2 + 8).unwrap();
        assert!(top[..3].iter().all(|&c| c >= 245), "top {top:?}");
        assert!(mid[2] >= 200 && mid[0] <= 40, "mid {mid:?}");
        assert!(bot[0] >= 200 && bot[2] <= 40, "bot {bot:?}");
    }

    #[test]
    fn empty_malformed_and_one_by_one_bitmaps_are_handled() {
        let bad = Bitmap {
            size: Size { w: 4, h: 4 },
            bgra: vec![0; 12],
        };
        for b in [Bitmap::new(Size { w: 0, h: 0 }), bad] {
            assert!(encode_png(&b).is_empty(), "{:?}", b.size);
            assert!(encode_png_fast(&b, || false).is_none(), "{:?}", b.size);
            assert!(encode_jpg(&b, 90).is_empty(), "{:?}", b.size);
        }

        for (px, want_colour) in [
            ([10, 20, 30, 255], png::ColorType::Rgb),
            ([0, 0, 0, 0], png::ColorType::Rgba),
            ([10, 20, 30, 51], png::ColorType::Rgba),
        ] {
            let one = Bitmap {
                size: Size { w: 1, h: 1 },
                bgra: px.to_vec(),
            };
            check_png(&one, want_colour);
            let jpg = encode_jpg(&one, 95);
            assert_eq!(jpg.get(..2), Some(&[0xFF, 0xD8][..]));
            let dec = crate::encode::decode_with_wic(&jpg).unwrap();
            assert_eq!(dec.size, one.size);
        }
    }

    /// The reciprocal table in `unpremultiply` matches exact integer division for every
    /// `(c, a)` pair in `0..=255 x 0..=255`, including invalid out-of-range `c > a`.
    #[test]
    fn unpremultiply_matches_division_for_every_channel_and_alpha() {
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                let want = match a {
                    0 => 0,
                    255 => c,
                    _ => {
                        let a32 = u32::from(a);
                        ((u32::from(c.min(a)) * 255 + a32 / 2) / a32) as u8
                    }
                };
                assert_eq!(
                    unpremultiply([c, c, c, a]),
                    [want, want, want, a],
                    "c={c}, a={a}"
                );
            }
        }
    }

    /// Every `(c, a)` pair once (colours above alpha included), with runs of 1 to 40 opaque
    /// or fully transparent pixels (the transparent ones with colour left in them) in
    /// between, so that every kind of SIMD block (all opaque, all clear, mixed) turns up at
    /// every alignment.
    pub(crate) fn alpha_corpus() -> Vec<u8> {
        let mut seed = 0x2545_F491u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut out = Vec::new();
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                out.extend_from_slice(&[c, c.wrapping_mul(7), c ^ 0x5A, a]);
                if c % 32 == 31 {
                    let n = next();
                    let alpha = if n & 0x100 == 0 { 255 } else { 0 };
                    for _ in 0..n % 40 + 1 {
                        let v = next();
                        out.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8, alpha]);
                    }
                }
            }
        }
        out
    }

    /// Runs `f` (one row of BGRA in, one of the same length out) on all of `corpus` and on
    /// slices of it of many lengths and alignments, and checks every pixel against `want`.
    pub(crate) fn check_rows(
        name: &str,
        corpus: &[u8],
        f: &dyn Fn(&[u8], &mut [u8]),
        want: &dyn Fn([u8; 4]) -> [u8; 4],
    ) {
        let pixels = corpus.len() / 4;
        let mut slices = vec![(0, pixels)];
        let lens = (0..=40).chain([63, 64, 65, 127, 128, 129]);
        for start in (0..pixels.saturating_sub(200)).step_by(16_381) {
            for off in 0..8 {
                slices.extend(lens.clone().map(|len| (start + off, len)));
            }
        }
        let mut got = Vec::with_capacity(corpus.len());
        for (start, len) in slices {
            let src = &corpus[start * 4..(start + len) * 4];
            got.clear();
            got.resize(src.len(), 0xA5);
            f(src, &mut got);
            for (i, (g, s)) in got
                .as_chunks::<4>()
                .0
                .iter()
                .zip(src.as_chunks::<4>().0)
                .enumerate()
            {
                assert_eq!(
                    *g,
                    want(*s),
                    "{name}: start {start} len {len} pixel {i} of {s:?}"
                );
            }
        }
    }

    /// Each SIMD level of each converter, called directly (so a PC without AVX2 or SSSE3
    /// runs code these tests have run too), gives what the per-pixel definition gives.
    #[test]
    fn every_simd_level_of_every_converter_matches_the_per_pixel_definition() {
        let corpus = alpha_corpus();
        let straight_rgba = |p: [u8; 4]| {
            let [b, g, r, a] = unpremultiply(p);
            [r, g, b, a]
        };
        let premul_bgra = |p: [u8; 4]| premultiply([p[2], p[1], p[0], p[3]]);
        let in_place = |g: fn(&mut [u8])| {
            move |src: &[u8], dst: &mut [u8]| {
                dst.copy_from_slice(src);
                g(dst);
            }
        };
        check_rows("to_rgba scalar", &corpus, &to_rgba_scalar, &straight_rgba);
        check_rows("to_rgba", &corpus, &to_rgba, &straight_rgba);
        let rgba_scalar = in_place(rgba_to_bgra_in_place_scalar);
        check_rows("rgba_to_bgra scalar", &corpus, &rgba_scalar, &premul_bgra);
        let rgba_any = in_place(rgba_to_bgra_in_place);
        check_rows("rgba_to_bgra", &corpus, &rgba_any, &premul_bgra);
        #[cfg(target_arch = "x86_64")]
        {
            if std::arch::is_x86_feature_detected!("ssse3") {
                // SAFETY: SSSE3 is there (checked above).
                let f = |s: &[u8], d: &mut [u8]| unsafe { to_rgba_ssse3(s, d) };
                check_rows("to_rgba ssse3", &corpus, &f, &straight_rgba);
                // SAFETY: as above.
                let f = in_place(|p| unsafe { rgba_to_bgra_in_place_ssse3(p) });
                check_rows("rgba_to_bgra ssse3", &corpus, &f, &premul_bgra);
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 is there (checked above).
                let f = |s: &[u8], d: &mut [u8]| unsafe { to_rgba_avx2(s, d) };
                check_rows("to_rgba avx2", &corpus, &f, &straight_rgba);
                // SAFETY: as above.
                let f = in_place(|p| unsafe { rgba_to_bgra_in_place_avx2(p) });
                check_rows("rgba_to_bgra avx2", &corpus, &f, &premul_bgra);
            }
        }

        // Over white, 4 bytes in and 3 out; RGB to BGRA in place, 3 in and 4 out.
        let over = |[b, g, r, a]: [u8; 4]| [b, g, r].map(|c| c.saturating_add(255 - a));
        type Row = fn(&[u8], &mut [u8]);
        type InPlace = fn(&mut [u8]);
        let mut levels: Vec<(&str, Row, InPlace)> = vec![(
            "scalar",
            bgra_to_bgr_over_white_scalar,
            rgb_to_bgra_in_place_scalar,
        )];
        levels.push(("dispatch", bgra_to_bgr_over_white, rgb_to_bgra_in_place));
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("ssse3") {
            fn over_ssse3(s: &[u8], d: &mut [u8]) {
                // SAFETY: the caller checked for SSSE3.
                unsafe { bgra_to_bgr_over_white_ssse3(s, d) }
            }
            fn rgb_ssse3(p: &mut [u8]) {
                // SAFETY: the caller checked for SSSE3.
                unsafe { rgb_to_bgra_in_place_ssse3(p) }
            }
            levels.push(("ssse3", over_ssse3, rgb_ssse3));
        }
        let pixels = corpus.len() / 4;
        for (name, to_bgr, rgb_to_bgra) in levels {
            for (start, len) in (0..=70).map(|l| (l * 13, l)).chain([(0, pixels)]) {
                let src = &corpus[start * 4..(start + len) * 4];
                let mut bgr = vec![0xA5; len * 3];
                to_bgr(src, &mut bgr);
                let want: Vec<u8> = src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|&p| over(p))
                    .collect();
                assert_eq!(bgr, want, "over white {name}: len {len}");

                let mut px = vec![0xA5; len * 4];
                px[..len * 3].copy_from_slice(&src[..len * 3]);
                rgb_to_bgra(&mut px);
                let want: Vec<u8> = src[..len * 3]
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|&[r, g, b]| [b, g, r, 255])
                    .collect();
                assert_eq!(px, want, "rgb to bgra {name}: len {len}");
            }
        }
    }
}
