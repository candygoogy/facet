//! Pixel kernels shared by the crates that scale pictures down (snip-output's drag image,
//! snip-render's thumbnails).

/// Sums `rows` (1..=255 slices of equal length `dst.len()`) vertically into `dst`,
/// overwriting `dst` directly without requiring a prior zero-fill.
pub fn sum_rows_u16(rows: &[&[u8]], dst: &mut [u16]) {
    if rows.is_empty() {
        dst.fill(0);
        return;
    }
    // The SIMD levels read `dst.len()` bytes of every row unchecked: a shorter row must stop
    // here, in release too, rather than be read past its end.
    assert!(
        rows.len() <= 255 && rows.iter().all(|r| r.len() >= dst.len()),
        "sum_rows_u16: at most 255 rows, each at least as long as the sums"
    );
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 and every row length were checked above.
            unsafe { sum_rows_u16_avx2(rows, dst) };
            return;
        }
        // SAFETY: x86_64 has SSE2 and the assertion above checks every row length.
        unsafe { sum_rows_u16_sse2(rows, dst) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    sum_rows_u16_scalar(rows, dst);
}

#[cfg(target_arch = "x86_64")]
/// # Safety
/// The CPU must support AVX2 and every row must have at least `dst.len()` bytes.
#[target_feature(enable = "avx2")]
unsafe fn sum_rows_u16_avx2(rows: &[&[u8]], dst: &mut [u16]) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm256_add_epi16, _mm256_cvtepu8_epi16,
        _mm256_loadu_si256, _mm256_storeu_si256,
    };

    let len = dst.len();
    let blocks = len / 16;
    let dst_ptr = dst.as_mut_ptr();
    let mut first = true;
    let (quads, rem) = rows.as_chunks::<4>();

    for &[r0, r1, r2, r3] in quads {
        let (p0, p1, p2, p3) = (r0.as_ptr(), r1.as_ptr(), r2.as_ptr(), r3.as_ptr());
        if first {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r*.len()` and `dst.len()`.
                unsafe {
                    let s01 = _mm256_add_epi16(
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p0.add(off).cast::<__m128i>())),
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p1.add(off).cast::<__m128i>())),
                    );
                    let s23 = _mm256_add_epi16(
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p2.add(off).cast::<__m128i>())),
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p3.add(off).cast::<__m128i>())),
                    );
                    _mm256_storeu_si256(
                        dst_ptr.add(off).cast::<__m256i>(),
                        _mm256_add_epi16(s01, s23),
                    );
                }
            }
            for i in blocks * 16..len {
                dst[i] = u16::from(r0[i]) + u16::from(r1[i]) + u16::from(r2[i]) + u16::from(r3[i]);
            }
            first = false;
        } else {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r*.len()` and `dst.len()`.
                unsafe {
                    let s01 = _mm256_add_epi16(
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p0.add(off).cast::<__m128i>())),
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p1.add(off).cast::<__m128i>())),
                    );
                    let s23 = _mm256_add_epi16(
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p2.add(off).cast::<__m128i>())),
                        _mm256_cvtepu8_epi16(_mm_loadu_si128(p3.add(off).cast::<__m128i>())),
                    );
                    let cur = _mm256_loadu_si256(dst_ptr.add(off).cast::<__m256i>());
                    _mm256_storeu_si256(
                        dst_ptr.add(off).cast::<__m256i>(),
                        _mm256_add_epi16(cur, _mm256_add_epi16(s01, s23)),
                    );
                }
            }
            for i in blocks * 16..len {
                dst[i] += u16::from(r0[i]) + u16::from(r1[i]) + u16::from(r2[i]) + u16::from(r3[i]);
            }
        }
    }

    for &r in rem {
        let p = r.as_ptr();
        if first {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r.len()` and `dst.len()`.
                unsafe {
                    let v = _mm256_cvtepu8_epi16(_mm_loadu_si128(p.add(off).cast::<__m128i>()));
                    _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), v);
                }
            }
            for i in blocks * 16..len {
                dst[i] = u16::from(r[i]);
            }
            first = false;
        } else {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r.len()` and `dst.len()`.
                unsafe {
                    let v = _mm256_cvtepu8_epi16(_mm_loadu_si128(p.add(off).cast::<__m128i>()));
                    let cur = _mm256_loadu_si256(dst_ptr.add(off).cast::<__m256i>());
                    _mm256_storeu_si256(
                        dst_ptr.add(off).cast::<__m256i>(),
                        _mm256_add_epi16(cur, v),
                    );
                }
            }
            for i in blocks * 16..len {
                dst[i] += u16::from(r[i]);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
/// # Safety
/// The CPU must support SSE2 and every row must have at least `dst.len()` bytes.
#[target_feature(enable = "sse2")]
unsafe fn sum_rows_u16_sse2(rows: &[&[u8]], dst: &mut [u16]) {
    use std::arch::x86_64::{
        __m128i, _mm_add_epi16, _mm_loadu_si128, _mm_setzero_si128, _mm_storeu_si128,
        _mm_unpackhi_epi8, _mm_unpacklo_epi8,
    };

    let len = dst.len();
    let blocks = len / 16;
    let dst_ptr = dst.as_mut_ptr();
    let zero = _mm_setzero_si128();
    let mut first = true;

    for &r in rows {
        let p = r.as_ptr();
        if first {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r.len()` and `dst.len()`.
                unsafe {
                    let v = _mm_loadu_si128(p.add(off).cast::<__m128i>());
                    _mm_storeu_si128(
                        dst_ptr.add(off).cast::<__m128i>(),
                        _mm_unpacklo_epi8(v, zero),
                    );
                    _mm_storeu_si128(
                        dst_ptr.add(off + 8).cast::<__m128i>(),
                        _mm_unpackhi_epi8(v, zero),
                    );
                }
            }
            for i in blocks * 16..len {
                dst[i] = u16::from(r[i]);
            }
            first = false;
        } else {
            for k in 0..blocks {
                let off = k * 16;
                // SAFETY: `off + 16 <= len <= r.len()` and `dst.len()`.
                unsafe {
                    let v = _mm_loadu_si128(p.add(off).cast::<__m128i>());
                    let lo = _mm_add_epi16(
                        _mm_loadu_si128(dst_ptr.add(off).cast::<__m128i>()),
                        _mm_unpacklo_epi8(v, zero),
                    );
                    let hi = _mm_add_epi16(
                        _mm_loadu_si128(dst_ptr.add(off + 8).cast::<__m128i>()),
                        _mm_unpackhi_epi8(v, zero),
                    );
                    _mm_storeu_si128(dst_ptr.add(off).cast::<__m128i>(), lo);
                    _mm_storeu_si128(dst_ptr.add(off + 8).cast::<__m128i>(), hi);
                }
            }
            for i in blocks * 16..len {
                dst[i] += u16::from(r[i]);
            }
        }
    }
}

#[cfg(any(test, not(target_arch = "x86_64")))]
fn sum_rows_u16_scalar(rows: &[&[u8]], dst: &mut [u16]) {
    let Some((&first, rest)) = rows.split_first() else {
        dst.fill(0);
        return;
    };
    for (c, &v) in dst.iter_mut().zip(first) {
        *c = u16::from(v);
    }
    for &r in rest {
        for (c, &v) in dst.iter_mut().zip(r) {
            *c += u16::from(v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each SIMD level of `sum_rows_u16`, called directly (so a PC without AVX2 runs code
    /// these tests have run too), gives the plain column sums, for 1 to 9 rows and for 255
    /// rows of 255 (the most a `u16` holds), at lengths around every vector width.
    #[test]
    fn every_simd_level_of_sum_rows_u16_gives_the_column_sums() {
        type Sum = fn(&[&[u8]], &mut [u16]);
        let mut levels: Vec<(&str, Sum)> =
            vec![("scalar", sum_rows_u16_scalar), ("dispatch", sum_rows_u16)];
        #[cfg(target_arch = "x86_64")]
        {
            fn sse2(rows: &[&[u8]], dst: &mut [u16]) {
                // SAFETY: SSE2 is part of x86_64. All test rows and dst have the same length.
                unsafe { sum_rows_u16_sse2(rows, dst) }
            }
            levels.push(("sse2", sse2));
            if std::arch::is_x86_feature_detected!("avx2") {
                fn avx2(rows: &[&[u8]], dst: &mut [u16]) {
                    // SAFETY: the caller checked for AVX2. All test rows and dst have the same length.
                    unsafe { sum_rows_u16_avx2(rows, dst) }
                }
                levels.push(("avx2", avx2));
            }
        }
        let mut seed = 0x2545_F491u32;
        let data: Vec<u8> = (0..255 * 300)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 24) as u8
            })
            .collect();
        let full = vec![255u8; 300];
        for (name, f) in levels {
            for len in (0..=40).chain([47, 48, 49, 63, 64, 65, 300]) {
                let mut cases: Vec<Vec<&[u8]>> = (1..=9)
                    .map(|n| (0..n).map(|r| &data[r * 300..r * 300 + len]).collect())
                    .collect();
                cases.push(vec![&full[..len]; 255]);
                cases.push((0..255).map(|r| &data[r * 300..r * 300 + len]).collect());
                for rows in cases {
                    let want: Vec<u16> = (0..len)
                        .map(|i| rows.iter().map(|r| u16::from(r[i])).sum())
                        .collect();
                    let mut got = vec![0xA5A5; len];
                    f(&rows, &mut got);
                    assert_eq!(got, want, "{name}: len {len}, {} rows", rows.len());
                }
            }
        }
    }

    /// More rows than a `u16` sum holds, or a row shorter than the sums, is refused (the
    /// SIMD levels would wrap silently or read past the row), in release too.
    #[test]
    #[should_panic(expected = "sum_rows_u16")]
    fn sum_rows_u16_refuses_more_than_255_rows() {
        let row = [255u8; 16];
        let mut sums = [0u16; 16];
        sum_rows_u16(&[&row[..]; 256], &mut sums);
    }
}
