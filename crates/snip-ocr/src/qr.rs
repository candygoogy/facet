//! QR code reading with `rqrr`.

use std::panic::AssertUnwindSafe;

use rqrr::{Point, PreparedImage};
use snip_geometry::{Bitmap, Rect};

use crate::QrHit;

/// The smallest code is 21 modules a side, so a shorter side holds none.
const SMALLEST_SIDE: u32 = 21;

/// Minimum pixel count for running the normal and inverted QR passes in parallel.
const PARALLEL_PIXELS: usize = 256 * 1024;

/// The QR codes in `b`, with their rectangles in `b`'s pixels. On large pictures the normal
/// and inverted passes (for light codes on a dark background) run in parallel, preferring the
/// normal pass's hits when it finds any. A code that does not decode is left out. Blocks for
/// a moment on a large picture, so the app calls it through [`crate::submit`].
pub fn read_qr(b: &Bitmap) -> Vec<QrHit> {
    crate::thread::count_call();
    let Some((w, h)) = check_bitmap(b) else {
        return Vec::new();
    };
    let luma = bgra_to_luma(&b.bgra);
    if w * h >= PARALLEL_PIXELS {
        let normal = std::sync::Mutex::new(None);
        let inverted = std::sync::Mutex::new(None);
        let _ = snip_win::split(2, &|i| {
            let flip = if i == 0 { 0 } else { 255 };
            let hits = read_pass(&luma, w, h, flip);
            let slot = if i == 0 { &normal } else { &inverted };
            *slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hits);
        });
        let hits = normal
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or_else(|| read_pass(&luma, w, h, 0));
        if !hits.is_empty() {
            return hits;
        }
        return inverted
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or_else(|| read_pass(&luma, w, h, 255));
    }
    let hits = read_pass(&luma, w, h, 0);
    if !hits.is_empty() {
        return hits;
    }
    read_pass(&luma, w, h, 255)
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
            let ok = snip_win::split(chunks, &|i| {
                let start = (i * stride).min(pixels);
                let end = ((i + 1) * stride).min(pixels);
                if start < end {
                    // SAFETY: each `i` writes a disjoint `[start..end]` subslice of
                    // `spare[..pixels]`; `snip_win::split` joins all workers before returning.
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

/// The codes `rqrr` finds in `luma` (`w`×`h`), each luma value XORed with `flip` first.
fn read_pass(luma: &[u8], w: usize, h: usize, flip: u8) -> Vec<QrHit> {
    // `rqrr` reads pixels it did not make; should it panic on one, that pass finds nothing
    // instead of taking the recognition thread down. `catch_panic` also tells Core's crash
    // handler that this panic is handled, so Core is not restarted for it.
    snip_win::catch_panic(AssertUnwindSafe(|| {
        let mut thresh = AdaptiveThreshold::new(w);
        let mut img = PreparedImage::prepare_from_bitmap(w, h, |x, y| {
            if x == 0 {
                thresh.threshold_row(&luma[y * w..(y + 1) * w], y, flip);
            }
            thresh.row_black[x]
        });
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
}
