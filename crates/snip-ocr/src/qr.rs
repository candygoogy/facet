//! QR code reading with `rqrr`.

use std::collections::{HashMap, HashSet};
use std::mem::MaybeUninit;
use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, PoisonError};

use rqrr::{Point, PreparedImage};
use snip_geometry::{Bitmap, Rect};

use crate::QrHit;

/// The smallest code is 21 modules a side, so a shorter side holds none.
const SMALLEST_SIDE: u32 = 21;

/// Minimum pixel count for running the fused parallel QR pipeline.
const PARALLEL_PIXELS: usize = 256 * 1024;

/// Minimum row count for splitting a picture into parallel horizontal stripes.
const PARALLEL_MIN_ROWS: usize = 32;

/// Number of horizontal stripes in the fused parallel threshold pass (matches
/// `snip_win::split_background`'s 4 threads: caller + 3 helpers).
const PARALLEL_STRIPES: usize = 4;

/// The most finder patterns (a code's three corner marks) a picture may show for `rqrr` to
/// be run on it: twenty codes. `rqrr` tries every pair of finders that line up, copying the
/// whole picture for each try, so a picture tiled with finders would hold the recognition
/// thread for minutes; with this many at most, its worst case stays around a second.
pub(crate) const MAX_FINDERS: usize = 60;

/// The most `rqrr` may paint while it looks for finder patterns, in whole pictures: it
/// paints each dark region a possible finder touches to measure it, remembers 251 of them,
/// and paints a forgotten one back and again. A page of text costs a few pictures.
const MAX_PAINTED: u64 = 40;

/// How many dark regions `rqrr` remembers at a time.
const REGIONS_KEPT: usize = 251;

/// The QR codes in `b`, with their rectangles in `b`'s pixels. On large pictures the normal
/// and inverted passes (for light codes on a dark background) run in parallel. Codes from
/// the normal pass come first. A code that does not decode is left out. Blocks for
/// a moment on a large picture, so the app calls it through [`crate::submit`].
pub fn read_qr(b: &Bitmap) -> Vec<QrHit> {
    let Some((w, h)) = check_bitmap(b) else {
        return Vec::new();
    };
    let s = (w / 8).max(1) as u64;
    if w * h >= PARALLEL_PIXELS
        && h >= PARALLEL_MIN_ROWS
        && (2..4096).contains(&s)
        && let Some(hits) = read_qr_parallel(&b.bgra, w, h)
    {
        return hits;
    }
    let luma = bgra_to_luma(&b.bgra);
    let mut hits = read_pass(&luma, w, h, 0);
    hits.extend(read_pass(&luma, w, h, 255));
    hits
}

/// Validates `b`'s dimensions and buffer length for QR scanning, returning `(w, h)`.
fn check_bitmap(b: &Bitmap) -> Option<(usize, usize)> {
    if b.size.w < SMALLEST_SIDE || b.size.h < SMALLEST_SIDE {
        return None;
    }
    let (w, h) = (b.size.w as usize, b.size.h as usize);
    let pixels = w.checked_mul(h)?;
    if pixels.checked_mul(4)? != b.bgra.len() {
        return None;
    }
    Some((w, h))
}

/// The luma of a premultiplied BGRA pixel laid over white (BT.601 weights in 256ths).
#[inline]
fn luma(&[b, g, r, a]: &[u8; 4]) -> u8 {
    let under = 255 - a;
    let b = u32::from(b.saturating_add(under));
    let g = u32::from(g.saturating_add(under));
    let r = u32::from(r.saturating_add(under));
    // BT.601 weights in 256ths; they add up to 256, so the result fits a byte.
    ((r * 77 + g * 150 + b * 29 + 128) >> 8) as u8
}

/// Converts premultiplied BGRA pixels laid over white to 8-bit BT.601 luma in one pass,
/// splitting large pictures across worker threads.
fn bgra_to_luma(bgra: &[u8]) -> Vec<u8> {
    let pixels = bgra.len() / 4;
    let mut out = Vec::with_capacity(pixels);
    // SAFETY: every byte of `spare[..pixels]` is written before `set_len(pixels)`.
    unsafe {
        let spare = &mut out.spare_capacity_mut()[..pixels];
        if pixels >= PARALLEL_PIXELS {
            let chunks = 4usize;
            let stride = pixels.div_ceil(chunks);
            let dst_addr = spare.as_mut_ptr() as usize;
            let ok = snip_win::split_background(chunks, &|i| {
                let start = (i * stride).min(pixels);
                let end = ((i + 1) * stride).min(pixels);
                if start < end {
                    // SAFETY: each `i` writes a disjoint `[start..end]` subslice of
                    // `spare[..pixels]`; `snip_win::split_background` joins all workers before returning.
                    let dst = std::slice::from_raw_parts_mut(
                        (dst_addr as *mut std::mem::MaybeUninit<u8>).add(start),
                        end - start,
                    );
                    fill_luma(&bgra[start * 4..end * 4], dst);
                }
            });
            if !ok {
                fill_luma(bgra, spare);
            }
        } else {
            fill_luma(bgra, spare);
        }
        out.set_len(pixels);
    }
    out
}

fn fill_luma(bgra: &[u8], out: &mut [std::mem::MaybeUninit<u8>]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { fill_luma_avx2(bgra, out) };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe { fill_luma_ssse3(bgra, out) };
            return;
        }
    }
    fill_luma_scalar(bgra, out);
}

#[inline]
fn fill_luma_scalar(bgra: &[u8], out: &mut [std::mem::MaybeUninit<u8>]) {
    for (dst, px) in out.iter_mut().zip(bgra.as_chunks::<4>().0) {
        dst.write(luma(px));
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn fill_luma_avx2(bgra: &[u8], out: &mut [std::mem::MaybeUninit<u8>]) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_packus_epi16, _mm_storeu_si128, _mm256_add_epi32, _mm256_adds_epu8,
        _mm256_castsi256_si128, _mm256_extracti128_si256, _mm256_hadd_epi32, _mm256_loadu_si256,
        _mm256_madd_epi16, _mm256_packus_epi32, _mm256_permute4x64_epi64, _mm256_set1_epi8,
        _mm256_set1_epi32, _mm256_setr_epi8, _mm256_setr_epi16, _mm256_shuffle_epi8,
        _mm256_srli_epi32, _mm256_sub_epi8, _mm256_unpackhi_epi8, _mm256_unpacklo_epi8,
    };

    let n = out.len().min(bgra.len() / 4);
    let blocks = n / 16;
    let zero = _mm256_set1_epi32(0);
    let all_ff = _mm256_set1_epi8(-1);
    let c128 = _mm256_set1_epi32(128);
    let shuf_a = _mm256_setr_epi8(
        3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15, 3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11,
        11, 15, 15, 15, 15,
    );
    let weights = _mm256_setr_epi16(
        29, 150, 77, 0, 29, 150, 77, 0, 29, 150, 77, 0, 29, 150, 77, 0,
    );
    let src_ptr = bgra.as_ptr();
    let dst_ptr = out.as_mut_ptr().cast::<u8>();

    for k in 0..blocks {
        // SAFETY: `k < blocks` ensures `k * 64 + 64 <= bgra.len()` and `k * 16 + 16 <= out.len()`.
        unsafe {
            let v0 = _mm256_loadu_si256(src_ptr.add(k * 64).cast::<__m256i>());
            let v1 = _mm256_loadu_si256(src_ptr.add(k * 64 + 32).cast::<__m256i>());

            // Premultiplied over white: `c.saturating_add(255 - a)`.
            let under0 = _mm256_sub_epi8(all_ff, _mm256_shuffle_epi8(v0, shuf_a));
            let over0 = _mm256_adds_epu8(v0, under0);
            let under1 = _mm256_sub_epi8(all_ff, _mm256_shuffle_epi8(v1, shuf_a));
            let over1 = _mm256_adds_epu8(v1, under1);

            let lo0 = _mm256_madd_epi16(_mm256_unpacklo_epi8(over0, zero), weights);
            let hi0 = _mm256_madd_epi16(_mm256_unpackhi_epi8(over0, zero), weights);
            let y0 = _mm256_srli_epi32(_mm256_add_epi32(_mm256_hadd_epi32(lo0, hi0), c128), 8);

            let lo1 = _mm256_madd_epi16(_mm256_unpacklo_epi8(over1, zero), weights);
            let hi1 = _mm256_madd_epi16(_mm256_unpackhi_epi8(over1, zero), weights);
            let y1 = _mm256_srli_epi32(_mm256_add_epi32(_mm256_hadd_epi32(lo1, hi1), c128), 8);

            // Pack 16 i32 lumas -> 16 u16 in linear order -> 16 u8.
            let p16 = _mm256_permute4x64_epi64(_mm256_packus_epi32(y0, y1), 0xD8);
            let p8 = _mm_packus_epi16(
                _mm256_castsi256_si128(p16),
                _mm256_extracti128_si256(p16, 1),
            );
            _mm_storeu_si128(dst_ptr.add(k * 16).cast::<__m128i>(), p8);
        }
    }
    fill_luma_scalar(&bgra[blocks * 64..], &mut out[blocks * 16..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn fill_luma_ssse3(bgra: &[u8], out: &mut [std::mem::MaybeUninit<u8>]) {
    use std::arch::x86_64::{
        __m128i, _mm_add_epi32, _mm_adds_epu8, _mm_hadd_epi32, _mm_loadu_si128, _mm_madd_epi16,
        _mm_packs_epi32, _mm_packus_epi16, _mm_set1_epi8, _mm_set1_epi32, _mm_setr_epi8,
        _mm_setr_epi16, _mm_shuffle_epi8, _mm_srli_epi32, _mm_storel_epi64, _mm_sub_epi8,
        _mm_unpackhi_epi8, _mm_unpacklo_epi8,
    };

    let n = out.len().min(bgra.len() / 4);
    let blocks = n / 8;
    let zero = _mm_set1_epi32(0);
    let all_ff = _mm_set1_epi8(-1);
    let c128 = _mm_set1_epi32(128);
    let shuf_a = _mm_setr_epi8(3, 3, 3, 3, 7, 7, 7, 7, 11, 11, 11, 11, 15, 15, 15, 15);
    let weights = _mm_setr_epi16(29, 150, 77, 0, 29, 150, 77, 0);
    let src_ptr = bgra.as_ptr();
    let dst_ptr = out.as_mut_ptr().cast::<u8>();

    for k in 0..blocks {
        // SAFETY: `k < blocks` ensures `k * 32 + 32 <= bgra.len()` and `k * 8 + 8 <= out.len()`.
        unsafe {
            let v0 = _mm_loadu_si128(src_ptr.add(k * 32).cast::<__m128i>());
            let v1 = _mm_loadu_si128(src_ptr.add(k * 32 + 16).cast::<__m128i>());

            let over0 = _mm_adds_epu8(v0, _mm_sub_epi8(all_ff, _mm_shuffle_epi8(v0, shuf_a)));
            let over1 = _mm_adds_epu8(v1, _mm_sub_epi8(all_ff, _mm_shuffle_epi8(v1, shuf_a)));

            let lo0 = _mm_madd_epi16(_mm_unpacklo_epi8(over0, zero), weights);
            let hi0 = _mm_madd_epi16(_mm_unpackhi_epi8(over0, zero), weights);
            let y0 = _mm_srli_epi32(_mm_add_epi32(_mm_hadd_epi32(lo0, hi0), c128), 8);

            let lo1 = _mm_madd_epi16(_mm_unpacklo_epi8(over1, zero), weights);
            let hi1 = _mm_madd_epi16(_mm_unpackhi_epi8(over1, zero), weights);
            let y1 = _mm_srli_epi32(_mm_add_epi32(_mm_hadd_epi32(lo1, hi1), c128), 8);

            let p16 = _mm_packs_epi32(y0, y1);
            let p8 = _mm_packus_epi16(p16, zero);
            _mm_storel_epi64(dst_ptr.add(k * 8).cast::<__m128i>(), p8);
        }
    }
    fill_luma_scalar(&bgra[blocks * 32..], &mut out[blocks * 8..]);
}

/// Exact division-free adaptive threshold state matching `rqrr::PreparedImage::prepare`
/// bit-for-bit.
///
/// `rqrr`'s `prepare` runs `avg = avg * (s - 1) / s + px` and `px < row_avg * 95 / (200 * s)`
/// (three runtime 64-bit integer divisions per pixel). Since `0 <= avg <= 255 * s` by
/// induction, multiplying directly by `ceil(2^32 * (s - 1) / s)` for `2 <= s < 4096`
/// (`255 * 4095 * 4094 < 2^32`) or `ceil(2^64 * (s - 1) / s)` for `4096 <= s < 2^28`
/// (`255 * s * (s - 1) < 2^64`) gives the exact quotient `avg * (s - 1) / s` in a single
/// multiply-shift (`imul -> shr -> add`, 5-cycle recurrence instead of 7), and replacing the
/// threshold division with `(px + 1) * (200 * s) <= row_avg * 95` removes every division
/// from the per-pixel loop while producing identical pixels.
///
/// For widths up to 32,767 (`2 <= s <= 4095`), the 32-bit reciprocal fits in `u64`
/// (`imul r64, r64`, no `rax:rdx` serialization between the two parallel sweeps) and
/// `row_average` fits in `u32` (15 KiB at 4K, L1-resident).
struct AdaptiveThreshold {
    s: u64,
    s_minus_1: u64,
    /// `ceil(2^32 * (s - 1) / s)` when `2 <= s < 4096` (fast 5-cycle `imul r64` path).
    decay32: Option<u64>,
    /// `ceil(2^64 * (s - 1) / s)` when `4096 <= s < 2^28`.
    decay64: Option<u64>,
    denom: u64,
    row_average_u32: Vec<u32>,
    row_average_u64: Vec<u64>,
    row_black: Vec<u8>,
    avg_v: u64,
    avg_u: u64,
}

impl AdaptiveThreshold {
    fn new(w: usize) -> Self {
        let s = (w / 8).max(1) as u64;
        let s_minus_1 = s - 1;
        let decay32 = (2..4096)
            .contains(&s)
            .then(|| ((s_minus_1 << 32) + s_minus_1) / s);
        let decay64 = (decay32.is_none() && (2..(1u64 << 28)).contains(&s)).then(|| {
            (((u128::from(s_minus_1) << 64) + u128::from(s_minus_1)) / u128::from(s)) as u64
        });
        Self {
            s,
            s_minus_1,
            decay32,
            decay64,
            denom: 200 * s,
            row_average_u32: if decay32.is_some() {
                vec![0; w]
            } else {
                Vec::new()
            },
            row_average_u64: if decay32.is_some() {
                Vec::new()
            } else {
                vec![0; w]
            },
            row_black: vec![0; w],
            avg_v: 0,
            avg_u: 0,
        }
    }

    /// Computes one row of binarized pixels (`1` = black) into `self.row_black`.
    ///
    /// Sweeps `fwd` (left-to-right) and `bwd` (right-to-left) together in two half-row loops so
    /// the two independent recurrence chains overlap in the CPU pipeline, while keeping the
    /// first half's writes disjoint (no `row_average.fill(0)`) and fusing thresholding into the
    /// second half.
    fn threshold_row(&mut self, row: &[u8], y: usize, flip: u8) {
        if let Some(m) = self.decay32 {
            let mut avg = (self.avg_u as u32, self.avg_v as u32);
            threshold_row_single_u32(
                row,
                y,
                flip,
                m,
                self.denom as u32,
                &mut avg,
                &mut self.row_average_u32,
                &mut self.row_black,
            );
            self.avg_u = u64::from(avg.0);
            self.avg_v = u64::from(avg.1);
            return;
        }
        let (mut fwd, mut bwd) = if y & 1 == 0 {
            (self.avg_u, self.avg_v)
        } else {
            (self.avg_v, self.avg_u)
        };
        let w = row.len();
        let half = w / 2;
        let mid_off = w - half;

        let denom = self.denom;
        let s = self.s;
        let s_minus_1 = self.s_minus_1;
        macro_rules! run_row {
            ($advance:expr) => {{
                let advance = $advance;
                for i in 0..half {
                    let left = i;
                    let right = w - 1 - i;
                    fwd = advance(fwd, u64::from(row[left] ^ flip));
                    bwd = advance(bwd, u64::from(row[right] ^ flip));
                    self.row_average_u64[left] = fwd;
                    self.row_average_u64[right] = bwd;
                }
                if w & 1 == 1 {
                    let px = u64::from(row[half] ^ flip);
                    fwd = advance(fwd, px);
                    bwd = advance(bwd, px);
                    self.row_black[half] = u8::from((px + 1) * denom <= (fwd + bwd) * 95);
                }
                for i in 0..half {
                    let left = mid_off + i;
                    let right = half - 1 - i;
                    let px_l = u64::from(row[left] ^ flip);
                    let px_r = u64::from(row[right] ^ flip);
                    fwd = advance(fwd, px_l);
                    bwd = advance(bwd, px_r);
                    let sum_l = self.row_average_u64[left] + fwd;
                    let sum_r = self.row_average_u64[right] + bwd;
                    self.row_black[left] = u8::from((px_l + 1) * denom <= sum_l * 95);
                    self.row_black[right] = u8::from((px_r + 1) * denom <= sum_r * 95);
                }
            }};
        }

        if let Some(m) = self.decay64 {
            run_row!(|avg: u64, px: u64| { ((u128::from(avg) * u128::from(m)) >> 64) as u64 + px });
        } else if s == 1 {
            run_row!(|_avg: u64, px: u64| px);
        } else {
            run_row!(|avg: u64, px: u64| avg * s_minus_1 / s + px);
        }

        if y & 1 == 0 {
            self.avg_u = fwd;
            self.avg_v = bwd;
        } else {
            self.avg_v = fwd;
            self.avg_u = bwd;
        }
    }
}

/// Bit-packed binarised image (`1` bit per pixel, row-padded to whole `u64` words).
struct BitImage {
    row_words: usize,
    words: Vec<u64>,
}

impl BitImage {
    #[inline]
    fn get(&self, x: usize, y: usize) -> bool {
        let word = self.words[y * self.row_words + (x >> 6)];
        ((word >> (x & 63)) & 1) != 0
    }
}

/// Exact match of `rqrr::LineScanner::test_for_capstone` on five consecutive run lengths
/// (`black, white, black, white, black`).
#[inline]
fn test_11311(lb: &[usize; 5]) -> bool {
    let avg = (lb[0] + lb[1] + lb[3] + lb[4]) >> 2;
    let err = (avg * 3) >> 2;
    let lo = avg - err;
    let hi = avg + err;
    let mid = 3 * avg;
    lb[0] >= lo
        && lb[0] <= hi
        && lb[1] >= lo
        && lb[1] <= hi
        && lb[2] >= mid - err
        && lb[2] <= mid + err
        && lb[3] >= lo
        && lb[3] <= hi
        && lb[4] >= lo
        && lb[4] <= hi
}

/// Converts one BGRA row into an initialized luma slice using [`fill_luma`].
#[inline]
fn fill_luma_row(bgra_row: &[u8], out: &mut [u8]) {
    // SAFETY: `MaybeUninit<u8>` has identical layout to `u8`, and `fill_luma` only writes
    // initialized `u8` values into the slice.
    let uninit = unsafe {
        std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<MaybeUninit<u8>>(), out.len())
    };
    fill_luma(bgra_row, uninit);
}

/// Packs `0`/`1` pixel bytes in `row_black` into `out_words` (one bit per pixel, LSB first).
fn pack_row(row_black: &[u8], out_words: &mut [MaybeUninit<u64>]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: runtime-checked AVX2 support above.
        unsafe { pack_row_avx2(row_black, out_words) };
        return;
    }
    pack_row_scalar(row_black, out_words);
}

fn pack_row_scalar(row_black: &[u8], out_words: &mut [MaybeUninit<u64>]) {
    for (pixels, dst) in row_black.chunks(64).zip(out_words) {
        let mut word = 0u64;
        for (i, &pixel) in pixels.iter().enumerate() {
            word |= u64::from(pixel) << i;
        }
        dst.write(word);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_row_avx2(row_black: &[u8], out_words: &mut [MaybeUninit<u64>]) {
    use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_slli_epi16};
    let w = row_black.len();
    let full = w / 64;
    let ptr = row_black.as_ptr();
    for (k, dst) in out_words.iter_mut().take(full).enumerate() {
        // SAFETY: `k < w / 64` ensures `k * 64 + 64 <= row_black.len()`.
        let word = unsafe {
            let v0 = _mm256_loadu_si256(ptr.add(k * 64).cast::<__m256i>());
            let v1 = _mm256_loadu_si256(ptr.add(k * 64 + 32).cast::<__m256i>());
            let m0 = _mm256_movemask_epi8(_mm256_slli_epi16(v0, 7)) as u32;
            let m1 = _mm256_movemask_epi8(_mm256_slli_epi16(v1, 7)) as u32;
            u64::from(m0) | (u64::from(m1) << 32)
        };
        dst.write(word);
    }
    pack_row_scalar(&row_black[full * 64..], &mut out_words[full..]);
}

/// Counts horizontal `1:1:3:1:1` finder candidates in one bit-packed row, matching
/// `rqrr::LineScanner` transition-for-transition (including the trailing virtual white pixel at
/// `x = w`).
#[inline]
fn scan_row_words(row: &[u64], w: usize) -> usize {
    let mut hits = 0;
    let mut lengths = [0; 5];
    let mut seen = 0usize;
    row_runs(row, w, |_, len, black| {
        lengths.rotate_left(1);
        lengths[4] = len;
        seen += 1;
        if black && seen >= 5 && test_11311(&lengths) {
            hits += 1;
        }
    });
    hits
}

/// Fused normal (`flip = 0`) and inverted (`flip = 255`) adaptive threshold for one row on
/// the `decay32` fast path: interleaving all four independent recurrence chains (`f0, b0, f1,
/// b1`) hides multiply-shift latency while reading `row` once from L1 cache.
#[inline]
#[allow(clippy::too_many_arguments, reason = "fused two-pass row kernel state")]
fn threshold_row_both_u32(
    row: &[u8],
    y: usize,
    m: u64,
    denom: u32,
    avg0: &mut (u32, u32),
    avg1: &mut (u32, u32),
    row_avg0: &mut [u32],
    row_avg1: &mut [u32],
    row_black0: &mut [u8],
    row_black1: &mut [u8],
) {
    let w = row.len();
    let half = w / 2;
    let mid_off = w - half;
    let (mut f0, mut b0) = if y & 1 == 0 {
        (avg0.0, avg0.1)
    } else {
        (avg0.1, avg0.0)
    };
    let (mut f1, mut b1) = if y & 1 == 0 {
        (avg1.0, avg1.1)
    } else {
        (avg1.1, avg1.0)
    };

    let (row_l, row_r) = (&row[..half], &row[mid_off..]);
    let (avg0_l, avg0_tail) = row_avg0.split_at_mut(half);
    let avg0_r = &mut avg0_tail[mid_off - half..];
    let (avg1_l, avg1_tail) = row_avg1.split_at_mut(half);
    let avg1_r = &mut avg1_tail[mid_off - half..];

    for i in 0..half {
        let ri = half - 1 - i;
        let rl = u32::from(row_l[i]);
        let rr = u32::from(row_r[ri]);
        f0 = ((u64::from(f0) * m) >> 32) as u32 + rl;
        b0 = ((u64::from(b0) * m) >> 32) as u32 + rr;
        f1 = ((u64::from(f1) * m) >> 32) as u32 + (rl ^ 255);
        b1 = ((u64::from(b1) * m) >> 32) as u32 + (rr ^ 255);
        avg0_l[i] = f0;
        avg0_r[ri] = b0;
        avg1_l[i] = f1;
        avg1_r[ri] = b1;
    }

    if w & 1 == 1 {
        let pm0 = u32::from(row[half]);
        let pm1 = pm0 ^ 255;
        f0 = ((u64::from(f0) * m) >> 32) as u32 + pm0;
        b0 = ((u64::from(b0) * m) >> 32) as u32 + pm0;
        f1 = ((u64::from(f1) * m) >> 32) as u32 + pm1;
        b1 = ((u64::from(b1) * m) >> 32) as u32 + pm1;
        row_black0[half] = u8::from((pm0 + 1) * denom <= (f0 + b0) * 95);
        row_black1[half] = u8::from((pm1 + 1) * denom <= (f1 + b1) * 95);
    }

    let (blk0_l, blk0_tail) = row_black0.split_at_mut(half);
    let blk0_r = &mut blk0_tail[mid_off - half..];
    let (blk1_l, blk1_tail) = row_black1.split_at_mut(half);
    let blk1_r = &mut blk1_tail[mid_off - half..];

    for i in 0..half {
        let ri = half - 1 - i;
        let pl0 = u32::from(row_r[i]);
        let pr0 = u32::from(row_l[ri]);
        let pl1 = pl0 ^ 255;
        let pr1 = pr0 ^ 255;
        f0 = ((u64::from(f0) * m) >> 32) as u32 + pl0;
        b0 = ((u64::from(b0) * m) >> 32) as u32 + pr0;
        f1 = ((u64::from(f1) * m) >> 32) as u32 + pl1;
        b1 = ((u64::from(b1) * m) >> 32) as u32 + pr1;
        blk0_r[i] = u8::from((pl0 + 1) * denom <= (avg0_r[i] + f0) * 95);
        blk0_l[ri] = u8::from((pr0 + 1) * denom <= (avg0_l[ri] + b0) * 95);
        blk1_r[i] = u8::from((pl1 + 1) * denom <= (avg1_r[i] + f1) * 95);
        blk1_l[ri] = u8::from((pr1 + 1) * denom <= (avg1_l[ri] + b1) * 95);
    }

    if y & 1 == 0 {
        *avg0 = (f0, b0);
        *avg1 = (f1, b1);
    } else {
        *avg0 = (b0, f0);
        *avg1 = (b1, f1);
    }
}

/// Single-pass `decay32` threshold for sequential reads and stripe-boundary fixups.
#[inline]
#[allow(clippy::too_many_arguments, reason = "single-pass row kernel state")]
fn threshold_row_single_u32(
    row: &[u8],
    y: usize,
    flip: u8,
    m: u64,
    denom: u32,
    avg: &mut (u32, u32),
    row_avg: &mut [u32],
    row_black: &mut [u8],
) {
    let w = row.len();
    let half = w / 2;
    let mid_off = w - half;
    let (mut f, mut b) = if y & 1 == 0 {
        (avg.0, avg.1)
    } else {
        (avg.1, avg.0)
    };
    let (row_l, row_r) = (&row[..half], &row[mid_off..]);
    let (avg_l, avg_tail) = row_avg.split_at_mut(half);
    let avg_r = &mut avg_tail[mid_off - half..];
    for (((&rl, &rr), al), ar) in row_l
        .iter()
        .zip(row_r.iter().rev())
        .zip(avg_l.iter_mut())
        .zip(avg_r.iter_mut().rev())
    {
        let pl = u32::from(rl ^ flip);
        let pr = u32::from(rr ^ flip);
        f = ((u64::from(f) * m) >> 32) as u32 + pl;
        b = ((u64::from(b) * m) >> 32) as u32 + pr;
        *al = f;
        *ar = b;
    }
    if w & 1 == 1 {
        let pm = u32::from(row[half] ^ flip);
        f = ((u64::from(f) * m) >> 32) as u32 + pm;
        b = ((u64::from(b) * m) >> 32) as u32 + pm;
        row_black[half] = u8::from((pm + 1) * denom <= (f + b) * 95);
    }
    let (blk_l, blk_tail) = row_black.split_at_mut(half);
    let blk_r = &mut blk_tail[mid_off - half..];
    for (((((&rr, &rl), &ar), &al), br), bl) in row_r
        .iter()
        .zip(row_l.iter().rev())
        .zip(avg_r.iter())
        .zip(avg_l.iter().rev())
        .zip(blk_r.iter_mut())
        .zip(blk_l.iter_mut().rev())
    {
        let pl = u32::from(rr ^ flip);
        let pr = u32::from(rl ^ flip);
        f = ((u64::from(f) * m) >> 32) as u32 + pl;
        b = ((u64::from(b) * m) >> 32) as u32 + pr;
        *br = u8::from((pl + 1) * denom <= (ar + f) * 95);
        *bl = u8::from((pr + 1) * denom <= (al + b) * 95);
    }
    if y & 1 == 0 {
        *avg = (f, b);
    } else {
        *avg = (b, f);
    }
}

/// Advances both `(avg0, avg1)` across a warmup row without materializing binarised pixels.
#[inline]
fn warmup_row_both_u32(row: &[u8], y: usize, m: u64, avg0: &mut (u32, u32), avg1: &mut (u32, u32)) {
    let (mut f0, mut b0) = if y & 1 == 0 {
        (avg0.0, avg0.1)
    } else {
        (avg0.1, avg0.0)
    };
    let (mut f1, mut b1) = if y & 1 == 0 {
        (avg1.0, avg1.1)
    } else {
        (avg1.1, avg1.0)
    };
    for (&rl, &rr) in row.iter().zip(row.iter().rev()) {
        let pl = u32::from(rl);
        let pr = u32::from(rr);
        f0 = ((u64::from(f0) * m) >> 32) as u32 + pl;
        b0 = ((u64::from(b0) * m) >> 32) as u32 + pr;
        f1 = ((u64::from(f1) * m) >> 32) as u32 + (pl ^ 255);
        b1 = ((u64::from(b1) * m) >> 32) as u32 + (pr ^ 255);
    }
    if y & 1 == 0 {
        *avg0 = (f0, b0);
        *avg1 = (f1, b1);
    } else {
        *avg0 = (b0, f0);
        *avg1 = (b1, f1);
    }
}

struct StripeResult {
    start_y: usize,
    end_y: usize,
    end_state: [(u32, u32); 2],
    row_starts: [Vec<(u32, u32)>; 2],
    row_hits: [Vec<usize>; 2],
    total_hits: [usize; 2],
}

/// Reconciles any stripe whose 2-row warmup state differed from the preceding stripe's exact
/// end state, stopping at the first row where `(avg_u, avg_v)` converges. Guarantees
/// bit-for-bit parity with sequential [`AdaptiveThreshold`] on every possible picture.
#[allow(
    clippy::too_many_arguments,
    reason = "fixup state for one polarity pass"
)]
fn fixup_stripe_boundaries(
    bgra: &[u8],
    w: usize,
    pass: usize,
    flip: u8,
    m: u64,
    denom: u32,
    bits: &mut BitImage,
    stripes: &mut [StripeResult],
) -> usize {
    let row_words = bits.row_words;
    let mut row_luma = Vec::new();
    let mut row_avg = Vec::new();
    let mut row_black = Vec::new();
    for i in 1..stripes.len() {
        let mut carry = stripes[i - 1].end_state[pass];
        let cur = &mut stripes[i];
        if carry == cur.row_starts[pass][0] {
            continue;
        }
        if row_avg.is_empty() {
            row_luma.resize(w, 0u8);
            row_avg.resize(w, 0u32);
            row_black.resize(w, 0u8);
        }
        let mut fixed_all = true;
        for (idx, y) in (cur.start_y..cur.end_y).enumerate() {
            if carry == cur.row_starts[pass][idx] {
                fixed_all = false;
                break;
            }
            fill_luma_row(&bgra[y * w * 4..(y + 1) * w * 4], &mut row_luma);
            threshold_row_single_u32(
                &row_luma,
                y,
                flip,
                m,
                denom,
                &mut carry,
                &mut row_avg,
                &mut row_black,
            );
            let dst_words = &mut bits.words[y * row_words..(y + 1) * row_words];
            // SAFETY: `MaybeUninit<u64>` has identical layout to `u64` and `pack_row`
            // writes every word in `0..row_words`.
            let uninit_dst = unsafe {
                std::slice::from_raw_parts_mut(
                    dst_words.as_mut_ptr().cast::<MaybeUninit<u64>>(),
                    row_words,
                )
            };
            pack_row(&row_black, uninit_dst);
            cur.row_hits[pass][idx] = scan_row_words(dst_words, w);
        }
        if fixed_all {
            cur.end_state[pass] = carry;
        }
        cur.total_hits[pass] = cur.row_hits[pass].iter().sum();
    }
    stripes.iter().map(|s| s.total_hits[pass]).sum()
}

/// Computes bit-packed binarised images and horizontal finder candidate counts for both normal
/// (`flip = 0`) and inverted (`flip = 255`) passes in one fused 4-stripe parallel sweep over
/// `bgra`, avoiding any full-frame luma allocation. Returns `None` if a worker panicked.
fn threshold_both_parallel(
    bgra: &[u8],
    w: usize,
    h: usize,
) -> Option<(BitImage, usize, BitImage, usize)> {
    let s = (w / 8).max(1) as u64;
    let s_minus_1 = s - 1;
    let m = ((s_minus_1 << 32) + s_minus_1) / s;
    let denom = (200 * s) as u32;
    let row_words = w.div_ceil(64);
    let total_words = row_words.checked_mul(h)?;

    let mut words0: Vec<u64> = Vec::with_capacity(total_words);
    let mut words1: Vec<u64> = Vec::with_capacity(total_words);
    let stride_h = h.div_ceil(PARALLEL_STRIPES);
    let addr0 = words0.as_mut_ptr() as usize;
    let addr1 = words1.as_mut_ptr() as usize;
    let res: [Mutex<Option<StripeResult>>; PARALLEL_STRIPES] =
        std::array::from_fn(|_| Mutex::new(None));

    let ok = snip_win::split_background(PARALLEL_STRIPES, &|si| {
        let y0 = (si * stride_h).min(h);
        let y1 = ((si + 1) * stride_h).min(h);
        let mut row_luma = vec![0u8; w];
        let mut row_avg0 = vec![0u32; w];
        let mut row_avg1 = vec![0u32; w];
        let mut row_black0 = vec![0u8; w];
        let mut row_black1 = vec![0u8; w];
        let mut avg0 = (0u32, 0u32);
        let mut avg1 = (0u32, 0u32);
        let warm_start = y0.saturating_sub(2);
        for y in warm_start..y0 {
            fill_luma_row(&bgra[y * w * 4..(y + 1) * w * 4], &mut row_luma);
            warmup_row_both_u32(&row_luma, y, m, &mut avg0, &mut avg1);
        }
        let rows = y1 - y0;
        let mut row_starts0 = Vec::with_capacity(rows);
        let mut row_starts1 = Vec::with_capacity(rows);
        let mut row_hits0 = Vec::with_capacity(rows);
        let mut row_hits1 = Vec::with_capacity(rows);
        let mut total0 = 0usize;
        let mut total1 = 0usize;

        for y in y0..y1 {
            row_starts0.push(avg0);
            row_starts1.push(avg1);
            fill_luma_row(&bgra[y * w * 4..(y + 1) * w * 4], &mut row_luma);
            threshold_row_both_u32(
                &row_luma,
                y,
                m,
                denom,
                &mut avg0,
                &mut avg1,
                &mut row_avg0,
                &mut row_avg1,
                &mut row_black0,
                &mut row_black1,
            );
            // SAFETY: stripe `si` owns disjoint rows `y0..y1` of `words0` and `words1` (both
            // live until `snip_win::split_background` joins), and `pack_row` initializes all `row_words`.
            let (w0_slice, w1_slice) = unsafe {
                let u0 = std::slice::from_raw_parts_mut(
                    (addr0 as *mut MaybeUninit<u64>).add(y * row_words),
                    row_words,
                );
                pack_row(&row_black0, u0);
                let u1 = std::slice::from_raw_parts_mut(
                    (addr1 as *mut MaybeUninit<u64>).add(y * row_words),
                    row_words,
                );
                pack_row(&row_black1, u1);
                (
                    std::slice::from_raw_parts((addr0 as *const u64).add(y * row_words), row_words),
                    std::slice::from_raw_parts((addr1 as *const u64).add(y * row_words), row_words),
                )
            };
            let h0 = scan_row_words(w0_slice, w);
            total0 += h0;
            row_hits0.push(h0);

            let h1 = scan_row_words(w1_slice, w);
            total1 += h1;
            row_hits1.push(h1);
        }

        *res[si].lock().unwrap_or_else(PoisonError::into_inner) = Some(StripeResult {
            start_y: y0,
            end_y: y1,
            end_state: [avg0, avg1],
            row_starts: [row_starts0, row_starts1],
            row_hits: [row_hits0, row_hits1],
            total_hits: [total0, total1],
        });
    });

    if !ok {
        return None;
    }

    // SAFETY: `snip_win::split_background` succeeded and every row `0..h` fell into exactly one stripe
    // that wrote all `row_words` of `words0` and `words1`.
    unsafe {
        words0.set_len(total_words);
        words1.set_len(total_words);
    }

    let mut stripes: Vec<StripeResult> = res
        .into_iter()
        .filter_map(|m| m.into_inner().unwrap_or_else(PoisonError::into_inner))
        .collect();
    let mut bits0 = BitImage {
        row_words,
        words: words0,
    };
    let mut bits1 = BitImage {
        row_words,
        words: words1,
    };
    let hits0 = fixup_stripe_boundaries(bgra, w, 0, 0, m, denom, &mut bits0, &mut stripes);
    let hits1 = fixup_stripe_boundaries(bgra, w, 1, 255, m, denom, &mut bits1, &mut stripes);
    Some((bits0, hits0, bits1, hits1))
}

/// Runs `rqrr` over the full-size binarised image `bits`. Feeding the full frame preserves
/// `rqrr`'s perspective refinement (which scales adjustments by current translation terms, so
/// cropping or shifting the origin can lose marginal codes or shift their bounds).
/// Check the region budget before allocating the full [`PreparedImage`].
fn detect_full(bits: &BitImage, w: usize, h: usize) -> Vec<QrHit> {
    match Regions::of(bits, w, h).check(w, h) {
        RegionsCheck::TooFew => return Vec::new(),
        RegionsCheck::TooMany => {
            tracing::info!("qr: far more finder patterns than codes could hold; not read");
            return Vec::new();
        }
        RegionsCheck::Run => {}
    }
    #[cfg(test)]
    tests::handed_over(bits, w, h);
    snip_win::catch_panic(AssertUnwindSafe(|| {
        let mut img = PreparedImage::prepare_from_bitmap(w, h, |x, y| bits.get(x, y));
        img.detect_grids()
            .into_iter()
            .filter_map(|grid| {
                let (_, text) = grid.decode().ok()?;
                Some(QrHit {
                    text,
                    rect: bounds(&grid.bounds, w, h),
                })
            })
            .collect()
    }))
    .unwrap_or_default()
}

/// Fused parallel path for large bitmaps: skips `rqrr` completely when a polarity pass has
/// fewer than 3 horizontal finder candidates, feeds full-size bitmaps for every qualifying
/// polarity, and runs both detections in parallel when both qualify.
fn read_qr_parallel(bgra: &[u8], w: usize, h: usize) -> Option<Vec<QrHit>> {
    let (bits0, hits0, bits1, hits1) = threshold_both_parallel(bgra, w, h)?;
    let hits = match (hits0 >= 3, hits1 >= 3) {
        (false, false) => Vec::new(),
        (true, false) => detect_full(&bits0, w, h),
        (false, true) => detect_full(&bits1, w, h),
        (true, true) => {
            let normal = Mutex::new(None);
            let inverted = Mutex::new(None);
            let _ = snip_win::split_background(2, &|i| {
                if i == 0 {
                    *normal.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(detect_full(&bits0, w, h));
                } else {
                    *inverted.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(detect_full(&bits1, w, h));
                }
            });
            let mut hits = normal
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)
                .unwrap_or_default();
            let light = inverted
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)
                .unwrap_or_default();
            hits.extend(light);
            hits
        }
    };
    Some(hits)
}

/// The codes `rqrr` finds in `luma` (`w`×`h`), each luma value XORed with `flip` first:
/// the picture binarised as the fused path does it, then [`detect_full`].
fn read_pass(luma: &[u8], w: usize, h: usize, flip: u8) -> Vec<QrHit> {
    detect_full(&binarise(luma, w, h, flip), w, h)
}

fn binarise(luma: &[u8], w: usize, h: usize, flip: u8) -> BitImage {
    let row_words = w.div_ceil(64);
    let total = row_words * h;
    let mut words = Vec::with_capacity(total);
    let mut thresh = AdaptiveThreshold::new(w);
    for (y, out) in words.spare_capacity_mut()[..total]
        .chunks_exact_mut(row_words)
        .enumerate()
    {
        thresh.threshold_row(&luma[y * w..(y + 1) * w], y, flip);
        pack_row(&thresh.row_black, out);
    }
    // SAFETY: pack_row writes every word of each complete row, including its partial last word.
    unsafe { words.set_len(total) };
    BitImage { row_words, words }
}

/// Visits the runs from left to right, skipping uniform words whole.
#[inline]
fn row_runs(row: &[u64], w: usize, mut run: impl FnMut(usize, usize, bool)) {
    let mut start = 0;
    let mut black = row.first().is_some_and(|word| word & 1 != 0);
    for (i, &word) in row.iter().enumerate() {
        let base = i * 64;
        let uniform = if black { u64::MAX } else { 0 };
        if word == uniform {
            continue;
        }
        let mut changes = word ^ ((word << 1) | u64::from(black));
        while changes != 0 {
            let x = base + changes.trailing_zeros() as usize;
            if x >= w {
                break;
            }
            run(start, x - start, black);
            start = x;
            black = !black;
            changes &= changes - 1;
        }
    }
    if w > start {
        run(start, w - start, black);
    }
}

/// The dark regions of a picture, and the places in it where `rqrr` looks for a finder: what
/// tells how much work a read is before it starts, as nothing can stop it once it runs.
struct Regions {
    /// Each region's joined ones ([`Regions::root`]), and the pixels of each.
    parent: Vec<u32>,
    pixels: Vec<u64>,
    /// In the order `rqrr` comes to them, each 1:1:3:1:1 of dark and light along a row: the
    /// regions of its first, middle and last dark run.
    places: Vec<[u32; 3]>,
}

/// What a read costs `rqrr` until it has its finders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Work {
    /// The finders it takes.
    finders: usize,
    /// The pixels it paints.
    painted: u64,
}

/// Outcome of the pre-`rqrr` capstone and paint-work check on [`Regions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegionsCheck {
    /// Fewer than 3 distinct capstones passed `rqrr::is_capstone`, so `rqrr::detect_grids`
    /// cannot form even one 3-capstone QR grid.
    TooFew,
    /// Within `[3, MAX_FINDERS]` capstones and within the paint-work budget: hand to `rqrr`.
    Run,
    /// Exceeds [`MAX_FINDERS`] or [`MAX_PAINTED`]: skip `rqrr` to avoid quadratic stalls.
    TooMany,
}

impl Regions {
    /// The regions of `bits` (`w`×`h`), joined up, down, left and right.
    fn of(bits: &BitImage, w: usize, h: usize) -> Regions {
        let mut all = Regions {
            parent: Vec::new(),
            pixels: Vec::new(),
            places: Vec::new(),
        };
        // The dark runs of the row above and of this one: start, end, region.
        let mut above: Vec<(usize, usize, u32)> = Vec::new();
        let mut here: Vec<(usize, usize, u32)> = Vec::new();
        for y in 0..h {
            here.clear();
            let mut lengths = [0usize; 5];
            let mut seen = 0usize;
            let mut i = 0usize;
            let row = &bits.words[y * bits.row_words..(y + 1) * bits.row_words];
            row_runs(row, w, |start, len, black| {
                lengths.rotate_left(1);
                lengths[4] = len;
                seen += 1;
                if !black {
                    return;
                }
                let end = start + len;
                while i < above.len() && above[i].1 <= start {
                    i += 1;
                }
                let mut region = None;
                let mut k = i;
                while k < above.len() && above[k].0 < end {
                    let up = all.root(above[k].2);
                    region = Some(region.map_or(up, |r| all.join(r, up)));
                    k += 1;
                }
                let region = region.unwrap_or_else(|| {
                    let new = u32::try_from(all.parent.len()).unwrap_or(u32::MAX);
                    all.parent.push(new);
                    all.pixels.push(0);
                    new
                });
                all.pixels[region as usize] += len as u64;
                here.push((start, end, region));
                if seen >= 5
                    && test_11311(&lengths)
                    && let [.., a, b, c] = here[..]
                {
                    all.places.push([a.2, b.2, c.2]);
                }
            });
            std::mem::swap(&mut above, &mut here);
        }
        all
    }

    fn root(&mut self, mut i: u32) -> u32 {
        while self.parent[i as usize] != i {
            let up = self.parent[self.parent[i as usize] as usize];
            self.parent[i as usize] = up;
            i = up;
        }
        i
    }

    fn join(&mut self, a: u32, b: u32) -> u32 {
        let (a, b) = (self.root(a), self.root(b));
        if a == b {
            return a;
        }
        let (kept, gone) = (a.min(b), a.max(b));
        self.parent[gone as usize] = kept;
        self.pixels[kept as usize] += std::mem::take(&mut self.pixels[gone as usize]);
        kept
    }

    /// Checks whether `rqrr` can find a grid within [`MAX_FINDERS`] and [`MAX_PAINTED`].
    fn check(&mut self, w: usize, h: usize) -> RegionsCheck {
        if self.places.len() < 3 {
            return RegionsCheck::TooFew;
        }
        // Finder counts are independent of the region cache. Check for three distinct
        // capstones before allocating `kept` and running the LRU scan.
        let mut found = [0u32; 3];
        let mut count = 0usize;
        for now in 0..self.places.len() {
            let [left, stone, ring] = self.places[now].map(|r| self.root(r));
            if left != ring
                || ring == stone
                || found[..count].contains(&ring)
                || found[..count].contains(&stone)
            {
                continue;
            }
            let share = self.pixels[stone as usize] * 100 / self.pixels[ring as usize].max(1);
            if share > 10 && share < 70 {
                found[count] = ring;
                count += 1;
                if count == 3 {
                    break;
                }
            }
        }
        if count < 3 {
            return RegionsCheck::TooFew;
        }
        let most = Work {
            finders: MAX_FINDERS,
            painted: MAX_PAINTED * (w * h) as u64,
        };
        let work = self.work(most);
        if work.finders > most.finders || work.painted > most.painted {
            RegionsCheck::TooMany
        } else {
            RegionsCheck::Run
        }
    }

    /// What finding the finders costs `rqrr`, its own steps gone through on the regions
    /// (`is_capstone` and `get_region` in its source), up to just past `most`.
    fn work(&mut self, most: Work) -> Work {
        let mut work = Work {
            finders: 0,
            painted: 0,
        };
        // The regions remembered, each with when it was last looked at; those taken as a
        // finder's ring are never measured again.
        let mut kept: HashMap<u32, usize> = HashMap::new();
        let mut taken: HashSet<u32> = HashSet::new();
        for now in 0..self.places.len() {
            if work.finders > most.finders || work.painted > most.painted {
                break;
            }
            let [left, stone, ring] = self.places[now].map(|r| self.root(r));
            for region in [ring, stone] {
                if taken.contains(&region) {
                    continue;
                }
                if !kept.contains_key(&region) {
                    if kept.len() >= REGIONS_KEPT
                        && let Some(old) = kept.iter().min_by_key(|&(_, at)| *at).map(|(r, _)| *r)
                    {
                        kept.remove(&old);
                        if !taken.contains(&old) {
                            work.painted += self.pixels[old as usize];
                        }
                    }
                    work.painted += self.pixels[region as usize];
                }
                kept.insert(region, now);
            }
            if left != ring || ring == stone || taken.contains(&ring) || taken.contains(&stone) {
                continue;
            }
            let share = self.pixels[stone as usize] * 100 / self.pixels[ring as usize].max(1);
            if share > 10 && share < 70 {
                taken.insert(ring);
                work.finders += 1;
                work.painted += 2 * self.pixels[ring as usize];
            }
        }
        work
    }
}

/// The rectangle around a code's four corners, kept inside the `w`×`h` picture.
fn bounds(corners: &[Point; 4], w: usize, h: usize) -> Rect {
    let (w, h) = (
        i32::try_from(w).unwrap_or(i32::MAX),
        i32::try_from(h).unwrap_or(i32::MAX),
    );
    let xs = corners.map(|p| p.x.clamp(0, w));
    let ys = corners.map(|p| p.y.clamp(0, h));
    Rect {
        left: xs.into_iter().min().unwrap_or(0),
        top: ys.into_iter().min().unwrap_or(0),
        right: xs.into_iter().max().unwrap_or(0),
        bottom: ys.into_iter().max().unwrap_or(0),
    }
}

#[cfg(test)]
mod tests;
