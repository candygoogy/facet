//! HDR to normal colours. Pure.
//!
//! An HDR monitor's desktop arrives as scRGB in half floats: linear light with sRGB primaries,
//! where 1.0 is 80 nits. Windows shows normal (SDR) content at the monitor's SDR white level,
//! so that level is what becomes white here. Brighter values are clipped, each channel on its
//! own, and values below 0 (colours outside sRGB) become 0.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// scRGB 1.0 in nits.
const SCRGB_ONE_NITS: f32 = 80.0;

/// Converts one scRGB pixel to 8-bit sRGB, keeping the channel order (`[r, g, b, a]` in gives
/// `[r, g, b, a]` out). `sdr_white_nits` is the monitor's SDR white level; a value that is not
/// a positive number counts as 80 nits. Never panics: NaN becomes 0 and infinity 255.
pub fn scrgb_to_srgb8(rgba: [f32; 4], sdr_white_nits: f32) -> [u8; 4] {
    let white = white_scale(sdr_white_nits);
    [
        encode(rgba[0] / white),
        encode(rgba[1] / white),
        encode(rgba[2] / white),
        alpha8(rgba[3]),
    ]
}

/// The scRGB value that is SDR white.
pub(crate) fn white_scale(sdr_white_nits: f32) -> f32 {
    if sdr_white_nits.is_finite() && sdr_white_nits > 0.0 {
        sdr_white_nits / SCRGB_ONE_NITS
    } else {
        1.0
    }
}

/// Linear light, 0 to 1, to an sRGB byte. Clips outside 0 to 1; NaN gives 0.
fn encode(v: f32) -> u8 {
    if v.is_nan() || v <= 0.0 {
        return 0;
    }
    if v >= 1.0 {
        return 255;
    }
    let srgb = if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Alpha, 0 to 1, to a byte. Clips; NaN gives 0.
fn alpha8(a: f32) -> u8 {
    if a.is_nan() || a <= 0.0 {
        return 0;
    }
    (a.min(1.0) * 255.0).round() as u8
}

/// IEEE half float bits to `f32`, exactly, via bit manipulation (no `powi`).
#[inline]
fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = u32::from((h >> 10) & 0x1f);
    let mant = u32::from(h & 0x3ff);
    match exp {
        0 => {
            // Subnormal (or signed zero): `sign * mant * 2^-24`.
            const TWO_POW_NEG24: f32 = f32::from_bits(0x3380_0000);
            let mag = (mant as f32) * TWO_POW_NEG24;
            if sign != 0 { -mag } else { mag }
        }
        0x1f if mant == 0 => f32::from_bits(sign | 0x7f80_0000),
        0x1f => f32::NAN,
        e => f32::from_bits(sign | ((e + 112) << 23) | (mant << 13)),
    }
}

/// [`scrgb_to_srgb8`] for every half-float value at once, for converting whole frames fast.
pub(crate) struct HalfToSrgb8 {
    colour: Box<[u8; 65_536]>,
    alpha: &'static [u8; 65_536],
}

fn build_alpha_table() -> Box<[u8; 65_536]> {
    // Negative half floats (`0x8000..=0xFFFF`) and positive NaNs (`0x7C01..=0x7FFF`) all map to 0;
    // `[1.0, +inf]` (`0x3C00..=0x7C00`) all map to 255.
    let mut v = vec![0u8; 65_536];
    for h in 0x0000u16..0x3c00 {
        v[usize::from(h)] = alpha8(half_to_f32(h));
    }
    v[0x3c00..=0x7c00].fill(255);
    // SAFETY-FREE: `v` has length 65_536.
    v.into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!())
}

fn alpha_table() -> &'static [u8; 65_536] {
    static ALPHA: OnceLock<Box<[u8; 65_536]>> = OnceLock::new();
    ALPHA.get_or_init(build_alpha_table)
}

impl HalfToSrgb8 {
    /// The tables for one SDR white level, cached for the most recent white level so
    /// repeated HDR freezes do not recompute 65,536 sRGB curves.
    pub(crate) fn for_white_level(sdr_white_nits: f32) -> Arc<Self> {
        static CACHE: Mutex<Option<(u32, Arc<HalfToSrgb8>)>> = Mutex::new(None);
        let key = white_scale(sdr_white_nits).to_bits();
        {
            let guard = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((cached_key, table)) = guard.as_ref()
                && *cached_key == key
            {
                return Arc::clone(table);
            }
        }
        let table = Arc::new(HalfToSrgb8::new(sdr_white_nits));
        let mut guard = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = Some((key, Arc::clone(&table)));
        table
    }

    /// The tables for one SDR white level.
    pub(crate) fn new(sdr_white_nits: f32) -> Self {
        // From +0 to +infinity, half bits and the resulting bytes are both ordered.
        // Equal bounds cover an entire run of one byte. Split only where the byte can
        // change, evaluating the usual curve directly for the last few entries.
        fn fill(out: &mut [u8], start: usize, low: u8, high: u8, at: &impl Fn(usize) -> u8) {
            if low == high {
                out.fill(low);
                return;
            }
            if out.len() <= 8 {
                for (i, byte) in out.iter_mut().enumerate() {
                    *byte = at(start + i);
                }
                return;
            }
            let mid = out.len() / 2;
            let (left, right) = out.split_at_mut(mid);
            let value = at(start + mid);
            fill(left, start, low, value, at);
            fill(right, start + mid, value, high, at);
        }

        let white = white_scale(sdr_white_nits);
        let at = |h: usize| encode(half_to_f32(h as u16) / white);
        // Negative values and NaNs stay zero.
        let mut v = vec![0u8; 65_536];
        fill(&mut v[..=0x7c00], 0, 0, 255, &at);
        let colour: Box<[u8; 65_536]> = v
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!());
        HalfToSrgb8 {
            colour,
            alpha: alpha_table(),
        }
    }

    /// Converts one row: `src` holds `R16G16B16A16_FLOAT` pixels as little-endian bytes,
    /// `dst` receives BGRA8 pixels. Stops at the shorter of the two.
    pub(crate) fn convert_row(&self, src: &[u8], dst: &mut [u8]) {
        let colour = &*self.colour;
        let alpha = self.alpha;
        for (s, d) in src
            .as_chunks::<8>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            let r = usize::from(u16::from_le_bytes([s[0], s[1]]));
            let g = usize::from(u16::from_le_bytes([s[2], s[3]]));
            let b = usize::from(u16::from_le_bytes([s[4], s[5]]));
            let a = usize::from(u16::from_le_bytes([s[6], s[7]]));
            *d = [colour[b], colour[g], colour[r], alpha[a]];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrgb_maps_to_srgb_bytes() {
        for (rgba, sdr_white_nits, expected) in [
            // SDR white: 200 nits = 2.5 in scRGB.
            ([2.5, 2.5, 2.5, 1.0], 200.0, [255, 255, 255, 255]),
            ([0.0, 0.0, 0.0, 1.0], 200.0, [0, 0, 0, 255]),
            // Linear 0.214 is sRGB 127.5: the sRGB curve, not a straight line.
            ([0.535, 0.535, 0.535, 1.0], 200.0, [127, 127, 127, 255]),
            // Highlights clip without wrapping.
            ([12.0, 6.0, 3.0, 1.0], 200.0, [255, 255, 255, 255]),
            // Outside sRGB, NaN and infinity: no panic.
            ([-1.0, f32::NAN, f32::INFINITY, 0.5], 80.0, [0, 0, 255, 128]),
            // A white level that is not a positive number counts as 80 nits.
            ([1.0, 1.0, 1.0, 1.0], f32::NAN, [255, 255, 255, 255]),
        ] {
            assert_eq!(scrgb_to_srgb8(rgba, sdr_white_nits), expected, "{rgba:?}");
        }
    }

    #[test]
    fn table_row_matches_the_function_and_swaps_to_bgra() {
        let table = HalfToSrgb8::new(200.0);
        // Pixels: (r 2.5, g 0.5, b -1, a 1) and (r NaN, g inf, b 1, a 0.5).
        let halves: [u16; 8] = [
            0x4100, 0x3800, 0xbc00, 0x3c00, 0x7e00, 0x7c00, 0x3c00, 0x3800,
        ];
        let src: Vec<u8> = halves.iter().flat_map(|h| h.to_le_bytes()).collect();
        let mut dst = [0u8; 8];
        table.convert_row(&src, &mut dst);
        let expected = [[2.5, 0.5, -1.0, 1.0], [f32::NAN, f32::INFINITY, 1.0, 0.5]];
        for (i, rgba) in expected.into_iter().enumerate() {
            let [r, g, b, a] = scrgb_to_srgb8(rgba, 200.0);
            assert_eq!(dst[i * 4..i * 4 + 4], [b, g, r, a], "pixel {i}");
        }
    }

    #[test]
    fn table_cache_reuses_same_white_level_and_updates_on_change() {
        let a = HalfToSrgb8::for_white_level(200.0);
        let b = HalfToSrgb8::for_white_level(200.0);
        assert!(Arc::ptr_eq(&a, &b));
        let c = HalfToSrgb8::for_white_level(240.0);
        assert!(!Arc::ptr_eq(&a, &c));
    }

    #[test]
    fn bit_half_decode_and_tables_match_powi_reference_for_all_65536_values() {
        fn half_to_f32_ref(h: u16) -> f32 {
            let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
            let exponent = i32::from((h >> 10) & 0x1f);
            let mantissa = f32::from(h & 0x3ff);
            let magnitude = match exponent {
                0 => mantissa * 2f32.powi(-24),
                0x1f if mantissa == 0.0 => f32::INFINITY,
                0x1f => f32::NAN,
                e => (1.0 + mantissa / 1024.0) * 2f32.powi(e - 15),
            };
            sign * magnitude
        }

        for h in 0..=u16::MAX {
            let got = half_to_f32(h);
            let want = half_to_f32_ref(h);
            if want.is_nan() {
                assert!(got.is_nan(), "h={h:#06x}");
            } else {
                assert_eq!(got.to_bits(), want.to_bits(), "h={h:#06x}");
            }
            assert_eq!(
                alpha_table()[usize::from(h)],
                alpha8(want),
                "alpha h={h:#06x}"
            );
        }

        for nits in [
            80.0,
            200.0,
            400.0,
            0.001,
            10_000.0,
            f32::from_bits(1),
            f32::MAX,
            0.0,
            -1.0,
            f32::INFINITY,
            f32::NAN,
        ] {
            let white = white_scale(nits);
            let table = HalfToSrgb8::new(nits);
            for h in 0..=u16::MAX {
                let want = encode(half_to_f32_ref(h) / white);
                assert_eq!(table.colour[usize::from(h)], want, "nits={nits} h={h:#06x}");
            }
        }
    }
}
