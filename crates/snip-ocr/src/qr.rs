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
    crate::thread::count_call();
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
    row_black: Vec<bool>,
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
            row_black: vec![false; w],
            avg_v: 0,
            avg_u: 0,
        }
    }

    /// Computes one row of binarized pixels (`true` = black) into `self.row_black`.
    ///
    /// Sweeps `fwd` (left-to-right) and `bwd` (right-to-left) together in two half-row loops so
    /// the two independent recurrence chains overlap in the CPU pipeline, while keeping the
    /// first half's writes disjoint (no `row_average.fill(0)`) and fusing thresholding into the
    /// second half.
    fn threshold_row(&mut self, row: &[u8], y: usize, flip: u8) {
        let (mut fwd, mut bwd) = if y & 1 == 0 {
            (self.avg_u, self.avg_v)
        } else {
            (self.avg_v, self.avg_u)
        };
        let w = row.len();
        let half = w / 2;
        let mid_off = w - half;

        if let Some(m) = self.decay32 {
            let denom = self.denom as u32;
            let mut f = fwd as u32;
            let mut b = bwd as u32;
            let (row_l, row_r) = (&row[..half], &row[mid_off..]);
            let (avg_l, avg_tail) = self.row_average_u32.split_at_mut(half);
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
                self.row_black[half] = (pm + 1) * denom <= (f + b) * 95;
            }
            let (blk_l, blk_tail) = self.row_black.split_at_mut(half);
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
                *br = (pl + 1) * denom <= (ar + f) * 95;
                *bl = (pr + 1) * denom <= (al + b) * 95;
            }
            fwd = u64::from(f);
            bwd = u64::from(b);
        } else {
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
                        self.row_black[half] = (px + 1) * denom <= (fwd + bwd) * 95;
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
                        self.row_black[left] = (px_l + 1) * denom <= sum_l * 95;
                        self.row_black[right] = (px_r + 1) * denom <= sum_r * 95;
                    }
                }};
            }

            if let Some(m) = self.decay64 {
                run_row!(|avg: u64, px: u64| {
                    ((u128::from(avg) * u128::from(m)) >> 64) as u64 + px
                });
            } else if s == 1 {
                run_row!(|_avg: u64, px: u64| px);
            } else {
                run_row!(|avg: u64, px: u64| avg * s_minus_1 / s + px);
            }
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
    let w = row_black.len();
    let full = w / 64;
    for (k, dst) in out_words.iter_mut().take(full).enumerate() {
        let mut word = 0u64;
        let base = k * 64;
        for i in 0..64 {
            word |= u64::from(row_black[base + i]) << i;
        }
        dst.write(word);
    }
    let rem = w - full * 64;
    if rem > 0 {
        let mut word = 0u64;
        for i in 0..rem {
            word |= u64::from(row_black[full * 64 + i]) << i;
        }
        out_words[full].write(word);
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
    let rem = w - full * 64;
    if rem > 0 {
        let mut word = 0u64;
        for i in 0..rem {
            word |= u64::from(row_black[full * 64 + i]) << i;
        }
        out_words[full].write(word);
    }
}

/// Counts horizontal `1:1:3:1:1` finder candidates in one bit-packed row, matching
/// `rqrr::LineScanner` transition-for-transition (including the trailing virtual white pixel at
/// `x = w`).
#[inline]
fn scan_row_words(row: &[u64], w: usize) -> usize {
    if w == 0 {
        return 0;
    }
    let mut hits = 0usize;
    let mut lb = [0usize; 5];
    let mut last_black = (row[0] & 1) != 0;
    let mut run = 0usize;
    let mut changes = 0usize;
    let mut base_x = 0usize;

    let full_words = w / 64;
    for &word in &row[..full_words] {
        let uniform = if last_black { u64::MAX } else { 0 };
        if word == uniform {
            run += 64;
            base_x += 64;
            continue;
        }
        let prev = (word << 1) | u64::from(last_black);
        let mut diff = word ^ prev;
        let mut cursor = 0usize;
        while diff != 0 {
            let tz = diff.trailing_zeros() as usize;
            run += tz - cursor;
            if base_x + tz > 0 {
                last_black = !last_black;
                lb[0] = lb[1];
                lb[1] = lb[2];
                lb[2] = lb[3];
                lb[3] = lb[4];
                lb[4] = run;
                run = 0;
                changes += 1;
                if !last_black && changes >= 5 && test_11311(&lb) {
                    hits += 1;
                }
            }
            cursor = tz;
            diff &= diff - 1;
        }
        run += 64 - cursor;
        base_x += 64;
    }

    let rem = w - full_words * 64;
    if rem > 0 {
        let mask = (1u64 << rem) - 1;
        let word = row[full_words] & mask;
        let prev = ((word << 1) | u64::from(last_black)) & mask;
        let mut diff = (word ^ prev) & mask;
        let mut cursor = 0usize;
        while diff != 0 {
            let tz = diff.trailing_zeros() as usize;
            run += tz - cursor;
            if base_x + tz > 0 {
                last_black = !last_black;
                lb[0] = lb[1];
                lb[1] = lb[2];
                lb[2] = lb[3];
                lb[3] = lb[4];
                lb[4] = run;
                run = 0;
                changes += 1;
                if !last_black && changes >= 5 && test_11311(&lb) {
                    hits += 1;
                }
            }
            cursor = tz;
            diff &= diff - 1;
        }
        run += rem - cursor;
    }

    if last_black {
        lb[0] = lb[1];
        lb[1] = lb[2];
        lb[2] = lb[3];
        lb[3] = lb[4];
        lb[4] = run;
        changes += 1;
        if changes >= 5 && test_11311(&lb) {
            hits += 1;
        }
    }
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

/// Single-pass `decay32` threshold into `row_black` (used only on rare stripe-boundary fixup rows).
#[inline]
#[allow(
    clippy::too_many_arguments,
    reason = "single-pass fixup row kernel state"
)]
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
    est_start: [(u32, u32); 2],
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
        if carry == cur.est_start[pass] {
            continue;
        }
        if row_avg.is_empty() {
            row_luma.resize(w, 0u8);
            row_avg.resize(w, 0u32);
            row_black.resize(w, 0u8);
        }
        let mut recompute_hits = false;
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
            recompute_hits = true;
        }
        if fixed_all {
            cur.end_state[pass] = carry;
        }
        if recompute_hits {
            cur.total_hits[pass] = cur.row_hits[pass].iter().sum();
        }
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
        if y0 >= y1 {
            return;
        }
        let mut row_luma = vec![0u8; w];
        let mut row_avg0 = vec![0u32; w];
        let mut row_avg1 = vec![0u32; w];
        let mut row_black0 = vec![0u8; w];
        let mut row_black1 = vec![0u8; w];
        let mut avg0 = (0u32, 0u32);
        let mut avg1 = (0u32, 0u32);
        if y0 > 0 {
            let warm_start = y0.saturating_sub(2);
            for y in warm_start..y0 {
                fill_luma_row(&bgra[y * w * 4..(y + 1) * w * 4], &mut row_luma);
                warmup_row_both_u32(&row_luma, y, m, &mut avg0, &mut avg1);
            }
        }
        let est_start = [avg0, avg1];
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
            est_start,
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
/// cropping or shifting the origin can lose marginal codes or shift their bounds). `places` is
/// how many places along its rows look like a finder, if they are counted: with fewer than 3
/// no code can exist, and on large frames (or with many candidates) [`Regions`] checks both
/// the lower bound (< 3 capstones: no QR grid can form) and the upper cap before allocating
/// `rqrr`'s 1-byte-per-pixel [`PreparedImage`].
fn detect_full(bits: &BitImage, w: usize, h: usize, places: Option<usize>) -> Vec<QrHit> {
    if places.is_some_and(|n| n < 3) {
        return Vec::new();
    }
    let few = places.is_some_and(|n| n <= MAX_FINDERS);
    if !few || w.saturating_mul(h) >= PARALLEL_PIXELS {
        match Regions::of(bits, w, h).check(w, h) {
            RegionsCheck::TooFew => return Vec::new(),
            RegionsCheck::TooMany => {
                tracing::info!("qr: far more finder patterns than codes could hold; not read");
                return Vec::new();
            }
            RegionsCheck::Run => {}
        }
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
        (true, false) => detect_full(&bits0, w, h, Some(hits0)),
        (false, true) => detect_full(&bits1, w, h, Some(hits1)),
        (true, true) => {
            let normal = Mutex::new(None);
            let inverted = Mutex::new(None);
            let _ = snip_win::split_background(2, &|i| {
                if i == 0 {
                    *normal.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(detect_full(&bits0, w, h, Some(hits0)));
                } else {
                    *inverted.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(detect_full(&bits1, w, h, Some(hits1)));
                }
            });
            let mut hits = normal
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)
                .unwrap_or_else(|| detect_full(&bits0, w, h, Some(hits0)));
            let light = inverted
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)
                .unwrap_or_else(|| detect_full(&bits1, w, h, Some(hits1)));
            hits.extend(light);
            hits
        }
    };
    Some(hits)
}

/// The codes `rqrr` finds in `luma` (`w`×`h`), each luma value XORed with `flip` first:
/// the picture binarised as the fused path does it, then [`detect_full`].
fn read_pass(luma: &[u8], w: usize, h: usize, flip: u8) -> Vec<QrHit> {
    let row_words = w.div_ceil(64);
    let mut words = vec![0u64; row_words * h];
    let mut thresh = AdaptiveThreshold::new(w);
    for (y, out) in words.chunks_exact_mut(row_words).enumerate() {
        thresh.threshold_row(&luma[y * w..(y + 1) * w], y, flip);
        for (x, &black) in thresh.row_black.iter().enumerate() {
            out[x >> 6] |= u64::from(black) << (x & 63);
        }
    }
    detect_full(&BitImage { row_words, words }, w, h, None)
}

/// Calls `run(start, len, black)` for each run of one colour in row `y` of `bits`
/// (`w` wide), left to right; uniform words are skipped whole.
fn row_runs(bits: &BitImage, y: usize, w: usize, mut run: impl FnMut(usize, usize, bool)) {
    let row = &bits.words[y * bits.row_words..(y + 1) * bits.row_words];
    let mut start = 0usize;
    let mut black = row.first().is_some_and(|w0| w0 & 1 != 0);
    let mut x = 0usize;
    while x < w {
        let word = row[x >> 6];
        let bit = x & 63;
        let uniform = if black { u64::MAX } else { 0 };
        if bit == 0 && word == uniform && x + 64 <= w {
            x += 64;
            continue;
        }
        // The next pixel of the other colour in this word, if any.
        let other = (word ^ uniform) >> bit;
        if other == 0 {
            x = (x - bit + 64).min(w);
            continue;
        }
        let next = (x + other.trailing_zeros() as usize).min(w);
        if next >= w {
            break;
        }
        run(start, next - start, black);
        start = next;
        black = !black;
        x = next;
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
            row_runs(bits, y, w, |start, len, black| {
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

    /// Checks whether `rqrr` can find a QR code in the `w`×`h` picture within [`MAX_FINDERS`]
    /// and [`MAX_PAINTED`]. Every QR grid requires 3 distinct capstones, and [`Regions::work`]
    /// models `rqrr::is_capstone` (same 4-connected dark regions, ratio bounds `10 < r < 70`,
    /// and ring claiming) so `rqrr::capstones_from_image` can never exceed `work.finders`.
    fn check(&mut self, w: usize, h: usize) -> RegionsCheck {
        if self.places.len() < 3 {
            return RegionsCheck::TooFew;
        }
        // Fast lower-bound check without allocating `kept` or running the 251-entry LRU scan:
        // `taken` and `work.finders` do not depend on `kept`, so if fewer than 3 distinct
        // capstones exist across all `places`, `rqrr` cannot form any QR grid.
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
        if self.places.is_empty() {
            return work;
        }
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
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn luma_ref(&[b, g, r, a]: &[u8; 4]) -> u8 {
        let under = 255 - u32::from(a);
        let [b, g, r] = [b, g, r].map(|c| (u32::from(c) + under).min(255));
        ((r * 77 + g * 150 + b * 29 + 128) >> 8) as u8
    }

    #[test]
    fn simd_luma_matches_scalar_for_opaque_transparent_and_all_tail_lengths() {
        for len in [
            0usize,
            1,
            3,
            7,
            8,
            9,
            15,
            16,
            17,
            31,
            32,
            33,
            257,
            PARALLEL_PIXELS + 17,
        ] {
            let mut seed = 0x9E37_79B9u32 ^ (len as u32);
            let mut bgra = vec![0u8; len * 4];
            for px in bgra.as_chunks_mut::<4>().0 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let a = match seed & 3 {
                    0 => 255,
                    1 => 0,
                    _ => (seed >> 24) as u8,
                };
                *px = [(seed >> 2) as u8, (seed >> 10) as u8, (seed >> 18) as u8, a];
            }
            let expected: Vec<u8> = bgra.as_chunks::<4>().0.iter().map(luma_ref).collect();
            assert_eq!(bgra_to_luma(&bgra), expected, "dispatch len={len}");

            #[cfg(target_arch = "x86_64")]
            {
                if std::arch::is_x86_feature_detected!("ssse3") {
                    let mut out = vec![std::mem::MaybeUninit::uninit(); len];
                    // SAFETY: runtime-checked SSSE3 support above.
                    unsafe { fill_luma_ssse3(&bgra, &mut out) };
                    let got: Vec<u8> = out
                        .into_iter()
                        // SAFETY: `fill_luma_ssse3` initialized all `len` entries.
                        .map(|m| unsafe { m.assume_init() })
                        .collect();
                    assert_eq!(got, expected, "ssse3 len={len}");
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut out = vec![std::mem::MaybeUninit::uninit(); len];
                    // SAFETY: runtime-checked AVX2 support above.
                    unsafe { fill_luma_avx2(&bgra, &mut out) };
                    let got: Vec<u8> = out
                        .into_iter()
                        // SAFETY: `fill_luma_avx2` initialized all `len` entries.
                        .map(|m| unsafe { m.assume_init() })
                        .collect();
                    assert_eq!(got, expected, "avx2 len={len}");
                }
            }
        }
    }

    #[test]
    fn adaptive_threshold_matches_rqrr_prepare_bit_for_bit() {
        for (w, h) in [(7, 5), (16, 8), (21, 21), (37, 29), (257, 64), (640, 48)] {
            let mut seed = 0x1234_5678u32 ^ (w as u32 * 31) ^ (h as u32);
            let luma: Vec<u8> = (0..w * h)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed >> 11) as u8
                })
                .collect();
            for flip in [0u8, 255u8] {
                let reference =
                    PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x] ^ flip);
                let mut thresh = AdaptiveThreshold::new(w);
                let fast = PreparedImage::prepare_from_bitmap(w, h, |x, y| {
                    if x == 0 {
                        thresh.threshold_row(&luma[y * w..(y + 1) * w], y, flip);
                    }
                    thresh.row_black[x]
                });
                for y in 0..h {
                    for x in 0..w {
                        assert_eq!(
                            fast.get_pixel_at(x, y),
                            reference.get_pixel_at(x, y),
                            "mismatch at ({x},{y}) for {w}x{h} flip={flip}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn decay_reciprocals_match_integer_division_at_boundary_widths() {
        for s in [
            2u64, 3, 5, 7, 15, 16, 17, 100, 240, 480, 1023, 1024, 4094, 4095,
        ] {
            let t = AdaptiveThreshold::new((s * 8) as usize);
            let m = t.decay32.expect("2..4096 uses decay32");
            let max_f = 255 * s;
            // Test every `k * s - 1`, `k * s`, and `k * s + 1` across the full reachable range.
            for k in 0..=255 {
                let base = k * s;
                for f in [base.saturating_sub(1), base, (base + 1).min(max_f)] {
                    let got = (f * m) >> 32;
                    let want = f * (s - 1) / s;
                    assert_eq!(got, want, "decay32 mismatch s={s} f={f}");
                }
            }
        }
        for s in [4096u64, 4097, 8192, 65_535] {
            let t = AdaptiveThreshold::new((s * 8) as usize);
            let m = t.decay64.expect("4096..2^28 uses decay64");
            let max_f = 255 * s;
            for k in 0..=255 {
                let base = k * s;
                for f in [base.saturating_sub(1), base, (base + 1).min(max_f)] {
                    let got = ((u128::from(f) * u128::from(m)) >> 64) as u64;
                    let want = f * (s - 1) / s;
                    assert_eq!(got, want, "decay64 mismatch s={s} f={f}");
                }
            }
        }
    }

    /// A white picture tiled with finder patterns of `module` pixels a module, two
    /// modules apart.
    fn finder_field(w: u32, h: u32, module: i32) -> Bitmap {
        let mut b = Bitmap {
            size: snip_geometry::Size { w, h },
            bgra: vec![255; w as usize * h as usize * 4],
        };
        let pitch = 9 * module;
        let mut square = |x0: i32, y0: i32, side: i32, grey: u8| {
            for y in y0..(y0 + side).min(h as i32) {
                for x in x0..(x0 + side).min(w as i32) {
                    let i = (y as usize * w as usize + x as usize) * 4;
                    b.bgra[i..i + 3].fill(grey);
                }
            }
        };
        for y in (0..h as i32).step_by(pitch as usize) {
            for x in (0..w as i32).step_by(pitch as usize) {
                square(x, y, 7 * module, 0);
                square(x + module, y + module, 5 * module, 255);
                square(x + 2 * module, y + 2 * module, 3 * module, 0);
            }
        }
        b
    }

    /// `text`'s code drawn dark on `b` at (`left`, `top`), `module` pixels a module.
    fn draw_code(b: &mut Bitmap, text: &str, left: usize, top: usize, module: usize) {
        let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).unwrap();
        let n = code.size() as usize;
        for y in 0..n * module {
            for x in 0..n * module {
                if code.get_module((x / module) as i32, (y / module) as i32) {
                    let i = ((top + y) * b.size.w as usize + left + x) * 4;
                    b.bgra[i..i + 3].fill(0);
                }
            }
        }
    }

    /// The binarised picture the fused path would hand `rqrr`, normal polarity.
    fn bits_of(b: &Bitmap) -> BitImage {
        let (w, h) = (b.size.w as usize, b.size.h as usize);
        let luma = bgra_to_luma(&b.bgra);
        let row_words = w.div_ceil(64);
        let mut words = vec![0u64; row_words * h];
        let mut thresh = AdaptiveThreshold::new(w);
        for (y, out) in words.chunks_exact_mut(row_words).enumerate() {
            thresh.threshold_row(&luma[y * w..(y + 1) * w], y, 0);
            for (x, &black) in thresh.row_black.iter().enumerate() {
                out[x >> 6] |= u64::from(black) << (x & 63);
            }
        }
        BitImage { row_words, words }
    }

    /// The pictures handed to `rqrr` in this process: their sizes, and how many of their rows
    /// cross the middle of a finder pattern, counted once for each it crosses.
    static HANDED_OVER: Mutex<Vec<((usize, usize), usize)>> = Mutex::new(Vec::new());

    /// Notes that `bits` (`w`×`h`) goes to `rqrr`. Counted here from the pixels alone, by
    /// nothing the limits under test use.
    pub(super) fn handed_over(bits: &BitImage, w: usize, h: usize) {
        let crossed = |y: usize| -> usize {
            if w == 0 {
                return 0;
            }
            let row = &bits.words[y * bits.row_words..(y + 1) * bits.row_words];
            let mut r = [0usize; 5];
            let mut count = 0usize;
            let mut cur = (row[0] & 1) != 0;
            let mut run = 0usize;
            let mut hits = 0usize;
            let mut push = |len: usize, is_dark: bool| {
                r.rotate_left(1);
                r[4] = len;
                count += 1;
                if is_dark && count >= 5 && [r[1], r[2], r[3], r[4]] == [r[0], 3 * r[0], r[0], r[0]]
                {
                    hits += 1;
                }
            };
            let full = w / 64;
            for (wi, &word) in row.iter().take(full).enumerate() {
                let uniform = if cur { u64::MAX } else { 0 };
                if word == uniform {
                    run += 64;
                    continue;
                }
                let prev = (word << 1) | u64::from(cur);
                let mut diff = word ^ prev;
                let mut cursor = 0usize;
                while diff != 0 {
                    let tz = diff.trailing_zeros() as usize;
                    run += tz - cursor;
                    if wi > 0 || tz > 0 {
                        push(run, cur);
                        cur = !cur;
                        run = 0;
                    }
                    cursor = tz;
                    diff &= diff - 1;
                }
                run += 64 - cursor;
            }
            let rem = w - full * 64;
            if rem > 0 {
                let mask = (1u64 << rem) - 1;
                let word = row[full] & mask;
                let prev = ((word << 1) | u64::from(cur)) & mask;
                let mut diff = (word ^ prev) & mask;
                let mut cursor = 0usize;
                while diff != 0 {
                    let tz = diff.trailing_zeros() as usize;
                    run += tz - cursor;
                    if full > 0 || tz > 0 {
                        push(run, cur);
                        cur = !cur;
                        run = 0;
                    }
                    cursor = tz;
                    diff &= diff - 1;
                }
                run += rem - cursor;
            }
            push(run, cur);
            hits
        };
        let crossed = (0..h).map(crossed).sum();
        HANDED_OVER.lock().unwrap().push(((w, h), crossed));
    }

    /// The codes in `b`, and how many pictures its search handed to `rqrr`; an error as soon
    /// as there are more than `most`, or one shows a field of finder patterns, as `rqrr` may
    /// take minutes over it. No clock decides, so a busy machine changes nothing.
    fn read_counted(b: Bitmap, most: usize) -> Result<(Vec<QrHit>, usize), Vec<usize>> {
        /// Three rows through each of the sixty finders of twenty codes.
        const ROWS: usize = 180;
        let size = (b.size.w as usize, b.size.h as usize);
        let handed = || -> Vec<usize> {
            let all = HANDED_OVER.lock().unwrap();
            all.iter().filter(|p| p.0 == size).map(|p| p.1).collect()
        };
        let bad = |handed: &[usize]| handed.len() > most || handed.iter().any(|&r| r > ROWS);
        assert!(handed().is_empty(), "{size:?} is another test's size too");
        let read = std::thread::spawn(move || read_qr(&b));
        while !read.is_finished() && !bad(&handed()) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let handed = handed();
        if bad(&handed) {
            return Err(handed);
        }
        Ok((read.join().unwrap(), handed.len()))
    }

    /// A picture tiled with finder patterns is not handed to `rqrr`, whose time grows
    /// faster than the square of their number: the read ends at once with nothing, on the
    /// small path and the fused one, up to a whole 4K screen of them, in either polarity (the
    /// gaps between them look like finders too when inverted, each part of one huge region).
    /// The odd sizes are this test's own.
    #[test]
    fn a_field_of_finder_patterns_is_not_read() {
        // The last number: how many polarities still go to `rqrr`. It is the inverted one, where
        // that is quick; with pixels this small on a 4K screen it is not.
        for (w, h, module, most) in [
            (320u32, 241u32, 1i32, 1),
            (320, 243, 3, 1),
            (640, 481, 2, 1),
            (960, 541, 3, 1),
            (3840, 2161, 1, 0),
            (3840, 2167, 5, 1),
        ] {
            let read = read_counted(finder_field(w, h, module), most);
            eprintln!("{w} x {h}, {module} px: {read:?}");
            assert!(
                matches!(&read, Ok((hits, _)) if hits.is_empty()),
                "{w} x {h}, {module} px: {read:?}"
            );
        }
        // The count is taken on both paths: a picture of one code does go to `rqrr`.
        for (w, h) in [(320u32, 247u32), (960, 547)] {
            let mut b = Bitmap {
                size: snip_geometry::Size { w, h },
                bgra: vec![255; w as usize * h as usize * 4],
            };
            draw_code(&mut b, "https://example.com", 40, 40, 4);
            let (hits, handed) = read_counted(b, 2).unwrap();
            assert!(
                hits.len() == 1 && handed > 0,
                "{w} x {h}: {hits:?}, {handed}"
            );
        }
    }

    /// Real layouts are still read whole: a screen above `PARALLEL_PIXELS` with twelve codes
    /// of several sizes in rows and columns (36 finders), and finders are counted one per
    /// corner mark.
    #[test]
    fn a_screen_of_many_codes_is_still_read() {
        // What `rqrr` alone finds on the binarised picture, as Facet read it before the cap.
        let rqrr_alone = |bits: &BitImage, w: usize, h: usize| -> Vec<String> {
            let mut img = PreparedImage::prepare_from_bitmap(w, h, |x, y| bits.get(x, y));
            let mut t: Vec<String> = img
                .detect_grids()
                .into_iter()
                .filter_map(|g| g.decode().ok().map(|(_, t)| t))
                .collect();
            t.sort();
            t
        };
        let texts_of = |hits: Vec<QrHit>| -> Vec<String> {
            let mut t: Vec<String> = hits.into_iter().map(|q| q.text).collect();
            t.sort();
            t
        };
        // A screen with three codes of different sizes, as a page shows them; then a screen
        // well above `PARALLEL_PIXELS` (1.23 MP) with twelve, staggered.
        type Layout = (u32, u32, Vec<(usize, usize, usize)>);
        let layouts: [Layout; 2] = [
            (960, 540, vec![(70, 80, 4), (430, 150, 6), (740, 310, 3)]),
            (
                1280,
                960,
                (0..12)
                    .map(|i| {
                        let (row, col) = (i / 4, i % 4);
                        (
                            40 + col * 300 + row * 17,
                            40 + row * 300 + col * 23,
                            [3, 4, 5, 6][col],
                        )
                    })
                    .collect(),
            ),
        ];
        for (w, h, codes) in layouts {
            let mut b = Bitmap {
                size: snip_geometry::Size { w, h },
                bgra: vec![255; w as usize * h as usize * 4],
            };
            let mut texts = Vec::new();
            for (i, &(x, y, module)) in codes.iter().enumerate() {
                let text = format!("https://example.com/sheet/{i}");
                draw_code(&mut b, &text, x, y, module);
                texts.push(text);
            }
            texts.sort();
            let bits = bits_of(&b);
            let most = Work {
                finders: usize::MAX,
                painted: u64::MAX,
            };
            let counted = Regions::of(&bits, w as usize, h as usize)
                .work(most)
                .finders;
            // Three finders a code; a pattern in a code's data that looks like one may count
            // too, but no more than one a code, so these stay well under the cap.
            let n = codes.len();
            assert!(
                (3 * n..=4 * n).contains(&counted) && counted < MAX_FINDERS,
                "{w}x{h}: {counted} finders counted for {n} codes"
            );
            // The cap takes nothing away: the read finds what `rqrr` alone finds.
            let alone = rqrr_alone(&bits, w as usize, h as usize);
            let ours = texts_of(detect_full(&bits, w as usize, h as usize, None));
            assert_eq!(ours, alone, "{w}x{h}");
            let read = texts_of(read_qr(&b));
            eprintln!(
                "{w}x{h}: {n} codes, {counted} finders, rqrr alone reads {}, read_qr {}",
                alone.len(),
                read.len()
            );
            assert!(alone.iter().all(|t| read.contains(t)), "{w}x{h}: {read:?}");
            if n <= 3 {
                assert_eq!(read, texts, "{w}x{h}");
            }
        }
    }

    #[test]
    fn reads_light_and_dark_codes_together() {
        for (w, h) in [(400, 180), (800, 480)] {
            let mut b = Bitmap {
                size: snip_geometry::Size { w, h },
                bgra: vec![255; w as usize * h as usize * 4],
            };
            draw_code(&mut b, "https://example.com", 40, 40, 3);
            draw_code(&mut b, "tel:+390905550142", 260, 40, 3);
            for row in b.bgra.chunks_exact_mut(w as usize * 4) {
                for pixel in row[200 * 4..].as_chunks_mut::<4>().0 {
                    for c in &mut pixel[..3] {
                        *c = 255 - *c;
                    }
                }
            }
            let hits = read_qr(&b);
            assert_eq!(hits.len(), 2, "{w}x{h}: {hits:?}");
            assert_eq!(hits[0].text, "https://example.com");
            assert!(hits[0].rect.right < 200);
            assert_eq!(hits[1].text, "tel:+390905550142");
            assert!(hits[1].rect.left > 200);
        }
    }

    #[test]
    fn parallel_qr_prefers_normal_pass_and_finds_inverted_on_large_bitmap() {
        use qrcodegen::{QrCode, QrCodeEcc};
        use snip_geometry::Size;

        let paint_code = |b: &mut Bitmap, text: &str, left: i32, top: i32, dark: [u8; 4]| {
            let code = QrCode::encode_text(text, QrCodeEcc::Medium).unwrap();
            let n = code.size();
            let module = 4;
            for y in 0..n * module {
                for x in 0..n * module {
                    if code.get_module(x / module, y / module) {
                        let i = ((top + y) as usize * b.size.w as usize + (left + x) as usize) * 4;
                        b.bgra[i..i + 4].copy_from_slice(&dark);
                    }
                }
            }
        };

        // 640x512 = 327,680 >= PARALLEL_PIXELS.
        let (w, h) = (640u32, 512u32);
        let mut dark_bg = Bitmap {
            size: Size { w, h },
            bgra: [0, 0, 0, 255].repeat(w as usize * h as usize),
        };
        paint_code(
            &mut dark_bg,
            "https://example.com/inv-par",
            80,
            80,
            [255; 4],
        );
        let hits = read_qr(&dark_bg);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].text, "https://example.com/inv-par");

        let mut light_bg = Bitmap {
            size: Size { w, h },
            bgra: [255; 4].repeat(w as usize * h as usize),
        };
        paint_code(
            &mut light_bg,
            "https://example.com/norm-par",
            80,
            80,
            [0, 0, 0, 255],
        );
        let hits = read_qr(&light_bg);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].text, "https://example.com/norm-par");
    }

    #[test]
    fn parallel_threshold_and_word_scanner_match_reference_bit_for_bit() {
        // Test non-multiple-of-64 widths, odd/even widths, and a bright-to-constant-grey step
        // that forces stripe-boundary fixup to reconcile upper vs lower fixed points.
        for (w, h) in [(63usize, 40usize), (64, 41), (65, 48), (129, 64), (257, 72)] {
            let mut bgra = vec![0u8; w * h * 4];
            let mut seed = 0x517C_C1B7u32 ^ (w as u32 * 17) ^ (h as u32);
            for y in 0..h {
                for x in 0..w {
                    let v = if y < h / 3 {
                        250u8
                    } else if y < (2 * h) / 3 {
                        240u8
                    } else {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        (seed >> 9) as u8
                    };
                    let i = (y * w + x) * 4;
                    bgra[i..i + 4].copy_from_slice(&[v, v, v, 255]);
                }
            }
            let luma = bgra_to_luma(&bgra);
            let (bits0, hits0, bits1, hits1) = threshold_both_parallel(&bgra, w, h).unwrap();

            for (flip, bits, hits) in [(0u8, &bits0, hits0), (255u8, &bits1, hits1)] {
                let reference =
                    PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x] ^ flip);
                let mut ref_hits = 0usize;
                for y in 0..h {
                    let mut lb = [0usize; 5];
                    let mut last = reference.get_pixel_at(0, y) != 0;
                    let mut run = 1usize;
                    let mut changes = 0usize;
                    for x in 0..w {
                        let want = reference.get_pixel_at(x, y) != 0;
                        assert_eq!(
                            bits.get(x, y),
                            want,
                            "bit mismatch ({x},{y}) {w}x{h} flip={flip}"
                        );
                        if x > 0 {
                            if want == last {
                                run += 1;
                            } else {
                                last = want;
                                lb.rotate_left(1);
                                lb[4] = run;
                                run = 1;
                                changes += 1;
                                if !last && changes >= 5 && test_11311(&lb) {
                                    ref_hits += 1;
                                }
                            }
                        }
                    }
                    if last {
                        lb.rotate_left(1);
                        lb[4] = run;
                        changes += 1;
                        if changes >= 5 && test_11311(&lb) {
                            ref_hits += 1;
                        }
                    }
                }
                assert_eq!(
                    hits, ref_hits,
                    "candidate count mismatch {w}x{h} flip={flip}"
                );
            }
        }

        // Also check word scanner explicitly on patterns starting at 0, crossing word 64, and
        // ending flush at `w` (virtual trailing white pixel).
        for w in [7usize, 63, 64, 65, 76, 128, 131] {
            let mut row = vec![0u8; w];
            for (i, b) in [1u8, 0, 1, 1, 1, 0, 1].into_iter().enumerate() {
                if i < w {
                    row[i] = b;
                }
                if w >= 7 {
                    row[w - 7 + i] = b;
                }
                if w >= 76 {
                    row[61 + i] = b;
                }
            }
            let row_words = w.div_ceil(64);
            let mut scalar_words = vec![MaybeUninit::uninit(); row_words];
            pack_row_scalar(&row, &mut scalar_words);
            let scalar_words: Vec<u64> = scalar_words
                .into_iter()
                // SAFETY: `pack_row_scalar` initialized all `row_words` entries.
                .map(|m| unsafe { m.assume_init() })
                .collect();

            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                let mut avx_words = vec![MaybeUninit::uninit(); row_words];
                // SAFETY: runtime-checked AVX2 support above.
                unsafe { pack_row_avx2(&row, &mut avx_words) };
                let avx_words: Vec<u64> = avx_words
                    .into_iter()
                    // SAFETY: `pack_row_avx2` initialized all `row_words` entries.
                    .map(|m| unsafe { m.assume_init() })
                    .collect();
                assert_eq!(avx_words, scalar_words, "pack_row_avx2 w={w}");
            }

            let got = scan_row_words(&scalar_words, w);
            let want = if w >= 76 {
                3
            } else if w >= 14 {
                2
            } else {
                1
            };
            assert_eq!(got, want, "expected {want} 1:1:3:1:1 hits for w={w}");
        }
    }

    #[test]
    fn parallel_qr_matches_full_frame_coords_including_rotated_and_corner() {
        use qrcodegen::{QrCode, QrCodeEcc};
        use snip_geometry::Size;

        let (w, h) = (700u32, 500u32); // 350,000 >= PARALLEL_PIXELS
        let code = QrCode::encode_text("https://example.com/rot45", QrCodeEcc::Medium).unwrap();
        let n = code.size() as f64;
        let mut rotated = Bitmap {
            size: Size { w, h },
            bgra: [240, 240, 240, 255].repeat(w as usize * h as usize),
        };
        let (cx, cy, module) = (480.0, 270.0, 4.0);
        let rad = 45.0f64.to_radians();
        let (ca, sa) = (rad.cos(), rad.sin());
        for y in 120..420u32 {
            for x in 330..630u32 {
                let dx = x as f64 - cx;
                let dy = y as f64 - cy;
                let u = (dx * ca + dy * sa) / module + n * 0.5;
                let v = (-dx * sa + dy * ca) / module + n * 0.5;
                if u >= -4.0 && u < n + 4.0 && v >= -4.0 && v < n + 4.0 {
                    let dark = u >= 0.0
                        && u < n
                        && v >= 0.0
                        && v < n
                        && code.get_module(u.floor() as i32, v.floor() as i32);
                    let c = if dark { 15u8 } else { 250u8 };
                    let i = (y as usize * w as usize + x as usize) * 4;
                    rotated.bgra[i..i + 4].copy_from_slice(&[c, c, c, 255]);
                }
            }
        }
        let par_hits = read_qr(&rotated);
        let luma = bgra_to_luma(&rotated.bgra);
        let seq_hits = read_pass(&luma, w as usize, h as usize, 0);
        assert_eq!(par_hits.len(), 1);
        assert_eq!(par_hits, seq_hits);
    }

    #[test]
    fn parallel_qr_matches_full_frame_on_marginal_rotated_codes() {
        use qrcodegen::{QrCode, QrCodeEcc};
        use snip_geometry::Size;

        let (w, h) = (1024usize, 512usize);
        let code = QrCode::encode_text("facet test", QrCodeEcc::Medium).unwrap();
        let n = code.size() as f64;
        // Astra review cases 48 (normal lost), 35 (inverted lost), and 51 (inverted bounds shift).
        for (label, cx, cy, angle, module, flip) in [
            ("case48-normal", 516i32, 248i32, 6.0f64, 2.94f64, 0u8),
            ("case35-inverted", 745, 225, 55.0, 4.05, 255),
            ("case51-bounds", 537, 281, 57.0, 4.53, 255),
        ] {
            let bg = 240 ^ flip;
            let fg = 15 ^ flip;
            let mut b = Bitmap {
                size: Size {
                    w: w as u32,
                    h: h as u32,
                },
                bgra: [bg, bg, bg, 255].repeat(w * h),
            };
            let (sin, cos) = angle.to_radians().sin_cos();
            for y in (cy - 110)..(cy + 110) {
                for x in (cx - 110)..(cx + 110) {
                    let dx = (x - cx) as f64;
                    let dy = (y - cy) as f64;
                    let u = (dx * cos + dy * sin) / module + n * 0.5;
                    let v = (-dx * sin + dy * cos) / module + n * 0.5;
                    if u >= 0.0 && v >= 0.0 && u < n && v < n && code.get_module(u as i32, v as i32)
                    {
                        let j = (y as usize * w + x as usize) * 4;
                        b.bgra[j..j + 3].fill(fg);
                    }
                }
            }
            let par_hits = read_qr(&b);
            let luma = bgra_to_luma(&b.bgra);
            let mut seq_hits = read_pass(&luma, w, h, 0);
            if seq_hits.is_empty() {
                seq_hits = read_pass(&luma, w, h, 255);
            }
            assert_eq!(seq_hits.len(), 1, "{label}: expected reference hit");
            assert_eq!(
                par_hits, seq_hits,
                "{label}: parallel diverged from full-frame"
            );
        }
    }

    #[test]
    fn fewer_than_three_capstones_are_not_handed_to_rqrr() {
        use snip_geometry::Size;
        // 640x517 >= PARALLEL_PIXELS with unique size for HANDED_OVER tracking.
        let (w, h) = (640u32, 517u32);
        let mut b = Bitmap {
            size: Size { w, h },
            bgra: [240, 240, 240, 255].repeat(w as usize * h as usize),
        };
        // Draw 20 isolated horizontal 1:1:3:1:1 stripes (zero real concentric capstones).
        for k in 0..20usize {
            let y = 40 + k * 20;
            let x0 = 60 + (k % 4) * 120;
            for &(dx, len) in &[(0usize, 2usize), (4, 6), (12, 2)] {
                for x in (x0 + dx)..(x0 + dx + len) {
                    let i = (y * w as usize + x) * 4;
                    b.bgra[i..i + 3].fill(15);
                }
            }
        }
        let (hits, handed) = read_counted(b, 0).expect("must not hand <3 capstones to rqrr");
        assert!(hits.is_empty());
        assert_eq!(handed, 0);
    }
}
