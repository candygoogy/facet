//! QR code reading with `rqrr`.

use std::panic::AssertUnwindSafe;

use rqrr::{Point, PreparedImage};
use snip_geometry::{Bitmap, Rect};

use crate::QrHit;

/// The smallest code is 21 modules a side, so a shorter side holds none.
const SMALLEST_SIDE: u32 = 21;

/// The QR codes in `b`, with their rectangles in `b`'s pixels. Reads luma directly from
/// `b` without allocating a full-frame greyscale buffer, and runs an inverted pass (for
/// light codes on a dark background) only when the normal pass found no codes. A code that
/// does not decode is left out. Blocks for a moment on a large picture, so the app calls it
/// through [`crate::submit`].
pub fn read_qr(b: &Bitmap) -> Vec<QrHit> {
    crate::thread::count_call();
    let Some((w, h)) = check_bitmap(b) else {
        return Vec::new();
    };
    let luma = bgra_to_luma(&b.bgra);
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

/// Converts premultiplied BGRA pixels laid over white to 8-bit BT.601 luma in one pass.
fn bgra_to_luma(bgra: &[u8]) -> Vec<u8> {
    let pixels = bgra.len() / 4;
    let mut out = Vec::with_capacity(pixels);
    // SAFETY: `fill_luma` writes every byte of `spare[..pixels]`.
    unsafe {
        let spare = out.spare_capacity_mut();
        fill_luma(bgra, &mut spare[..pixels]);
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
/// (three runtime 64-bit integer divisions per pixel). Using the exact identity
/// `avg * (s - 1) / s == avg - (avg + s - 1) / s` with a precomputed ceiling reciprocal
/// for `/ s` and replacing the threshold division with `(px + 1) * (200 * s) <= row_avg * 95`
/// removes every division from the per-pixel loop while producing identical pixels.
///
/// For widths up to 32,767 (`2 <= s <= 4095`), the 32-bit reciprocal fits in `u64`
/// (`imul r64, r64`, no `rax:rdx` serialization between the two parallel sweeps) and
/// `row_average` fits in `u32` (15 KiB at 4K, L1-resident).
struct AdaptiveThreshold {
    s: u64,
    s_minus_1: u64,
    /// `ceil(2^32 / s)` when `2 <= s < 4096` (fast `imul r64` path).
    magic32: Option<u64>,
    /// `ceil(2^64 / s)` when `4096 <= s < 2^28`.
    magic64: Option<u64>,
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
        let magic32 = (2..4096)
            .contains(&s)
            .then(|| ((1u64 << 32) + s_minus_1) / s);
        let magic64 = (magic32.is_none() && (2..(1u64 << 28)).contains(&s))
            .then(|| (((1u128 << 64) + u128::from(s_minus_1)) / u128::from(s)) as u64);
        Self {
            s,
            s_minus_1,
            magic32,
            magic64,
            denom: 200 * s,
            row_average_u32: if magic32.is_some() {
                vec![0; w]
            } else {
                Vec::new()
            },
            row_average_u64: if magic32.is_some() {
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

        if let Some(m) = self.magic32 {
            let s1 = self.s_minus_1 as u32;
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
                let ql = ((u64::from(f + s1) * m) >> 32) as u32;
                let qr = ((u64::from(b + s1) * m) >> 32) as u32;
                f = f - ql + pl;
                b = b - qr + pr;
                *al = f;
                *ar = b;
            }
            if w & 1 == 1 {
                let pm = u32::from(row[half] ^ flip);
                let qf = ((u64::from(f + s1) * m) >> 32) as u32;
                let qb = ((u64::from(b + s1) * m) >> 32) as u32;
                f = f - qf + pm;
                b = b - qb + pm;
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
                let ql = ((u64::from(f + s1) * m) >> 32) as u32;
                let qr = ((u64::from(b + s1) * m) >> 32) as u32;
                f = f - ql + pl;
                b = b - qr + pr;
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

            if let Some(m) = self.magic64 {
                run_row!(|avg: u64, px: u64| {
                    let q = ((u128::from(avg + s_minus_1) * u128::from(m)) >> 64) as u64;
                    avg - q + px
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
        for len in [0usize, 1, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 257] {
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
}
