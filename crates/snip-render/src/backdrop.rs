//! The overlay's Studio Vignette backdrop model: cool-slate tint, theme-aware scrim
//! strength, elliptical vignette curve, and Bayer-dithered padded texture generation.

use snip_geometry::{Bitmap, Size};

/// Cool-slate scrim colour (`#07090C`) in RGB order.
pub const DIM_RGB: [u8; 3] = [7, 9, 12];

/// Center scrim opacity in dark theme.
pub const DIM_DARK_CENTER: f32 = 0.48;

/// Center scrim opacity in light theme (`+0.06` over dark so chrome stays legible over
/// bright pages).
pub const DIM_LIGHT_CENTER: f32 = 0.54;

/// Additional scrim opacity from the vignette center to the outer edge.
pub const DIM_VIGNETTE_BOOST: f32 = 0.16;

/// Resolution of the inner vignette texture stretched across a monitor by
/// DirectComposition's bilinear sampler.
pub const VIGNETTE_SIZE: Size = Size { w: 256, h: 144 };

/// Power exponent for [`vignette_t`], chosen so `d = 0.58` maps to `0.35` while staying
/// infinitely smooth (`C^1` at `0`, strictly monotonic on `[0, 1]`, no kink).
const VIGNETTE_GAMMA: f32 = 1.927;

/// 4×4 ordered Bayer dither offsets in `(-0.5..0.5) / 255.0` for 8-bit gradient dithering.
const BAYER_DITHER: [[f32; 4]; 4] = [
    [
        ((0.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((8.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((2.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((10.0 + 0.5) / 16.0 - 0.5) / 255.0,
    ],
    [
        ((12.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((4.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((14.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((6.0 + 0.5) / 16.0 - 0.5) / 255.0,
    ],
    [
        ((3.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((11.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((1.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((9.0 + 0.5) / 16.0 - 0.5) / 255.0,
    ],
    [
        ((15.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((7.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((13.0 + 0.5) / 16.0 - 0.5) / 255.0,
        ((5.0 + 0.5) / 16.0 - 0.5) / 255.0,
    ],
];

/// Center dim opacity for the active theme (`true` for dark, `false` for light).
pub fn dim_for_theme(dark: bool) -> f32 {
    if dark {
        DIM_DARK_CENTER
    } else {
        DIM_LIGHT_CENTER
    }
}

/// Edge dim opacity paired with `center`: `0.0` when `center <= 0.0`, otherwise
/// `(center + DIM_VIGNETTE_BOOST).min(0.92)`.
pub fn dim_edge(center: f32) -> f32 {
    if !center.is_finite() || center <= 0.0 {
        0.0
    } else {
        (center + DIM_VIGNETTE_BOOST).min(0.92)
    }
}

/// Straight BGRA `[b, g, r, alpha]` for the cool-slate scrim at `alpha`.
pub fn dim_bgra(alpha: u8) -> [u8; 4] {
    [DIM_RGB[2], DIM_RGB[1], DIM_RGB[0], alpha]
}

/// Elliptical vignette progress in `0.0..=1.0` at normalized monitor coordinates `(u, v)`,
/// matching `ellipse 84% 82% at 50% 48%`.
///
/// Maps radial distance `d = 0.0 -> 0.0`, `d = 0.58 -> ~0.35`, and `d = 1.0 -> 1.0`
/// monotonically without a kink.
pub fn vignette_t(u: f32, v: f32) -> f32 {
    let d = ((u - 0.50) / 0.84).hypot((v - 0.48) / 0.82);
    if !d.is_finite() {
        return 0.0;
    }
    d.clamp(0.0, 1.0).powf(VIGNETTE_GAMMA)
}

/// Vignette scrim opacity in `0.0..=1.0` at normalized coordinates `(u, v)`, interpolating
/// from `center` to `edge` along [`vignette_t`].
pub fn vignette_alpha(u: f32, v: f32, center: f32, edge: f32) -> f32 {
    let t = vignette_t(u, v);
    let a = center + (edge - center) * t;
    if !a.is_finite() {
        0.0
    } else {
        a.clamp(0.0, 1.0)
    }
}

/// Premultiplied BGRA bitmap of `(size.w + 2 * pad) × (size.h + 2 * pad)` holding the
/// Premultiplied BGRA pixel for every 8-bit alpha value under [`DIM_RGB`].
fn dim_premul_lut() -> &'static [[u8; 4]; 256] {
    static LUT: std::sync::OnceLock<[[u8; 4]; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let [r_base, g_base, b_base] = [
            f32::from(DIM_RGB[0]) / 255.0,
            f32::from(DIM_RGB[1]) / 255.0,
            f32::from(DIM_RGB[2]) / 255.0,
        ];
        std::array::from_fn(|a| {
            let a_u8 = a as u8;
            let af = f32::from(a_u8);
            let r = ((r_base * af).round() as u8).min(a_u8);
            let g = ((g_base * af).round() as u8).min(a_u8);
            let b = ((b_base * af).round() as u8).min(a_u8);
            [b, g, r, a_u8]
        })
    })
}

/// Studio Vignette gradient.
///
/// The inner `size` region samples pixel centers `(x + 0.5) / size.w`,
/// `(y + 0.5) / size.h` with 4×4 ordered Bayer dithering (`±0.5 / 255.0` on alpha before
/// rounding) to eliminate 8-bit OLED banding. Outer `pad` border pixels clamp to the
/// nearest inner edge pixel so DirectComposition linear filtering never samples adjacent
/// atlas surfaces.
pub fn vignette_bitmap(size: Size, center: f32, edge: f32, pad: u32) -> Bitmap {
    if size.w == 0 || size.h == 0 {
        return Bitmap::new(Size { w: 0, h: 0 });
    }
    let out_w = size.w.saturating_add(pad.saturating_mul(2));
    let out_h = size.h.saturating_add(pad.saturating_mul(2));
    let mut bitmap = Bitmap::new(Size { w: out_w, h: out_h });
    let inv_w = 1.0 / size.w as f32;
    let inv_h = 1.0 / size.h as f32;
    let span = edge - center;
    let finite_params = center.is_finite() && edge.is_finite();
    let stride = out_w as usize * 4;
    let pad_usize = pad as usize;
    let w_usize = size.w as usize;
    let h_usize = size.h as usize;
    let premul = dim_premul_lut();

    if !finite_params {
        // Non-finite parameters produce base_a = 0.0; only the Bayer dither can move alpha
        // above 0, which still rounds to 0 since |BAYER_DITHER| < 0.5 / 255.0.
        return bitmap;
    }

    // Precompute horizontal normalized ellipse coordinates once across all rows.
    let dx2: Vec<f32> = (0..w_usize)
        .map(|ix| {
            let u = (ix as f32 + 0.5) * inv_w;
            let dx = (u - 0.50) / 0.84;
            dx * dx
        })
        .collect();

    // The curve's value at each column of the row at hand.
    let mut curve = vec![0.0f32; w_usize];

    for iy in 0..h_usize {
        let v = (iy as f32 + 0.5) * inv_h;
        let dy = (v - 0.48) / 0.82;
        let dy2 = dy * dy;
        // The ellipse is centred across, so a column right of the middle lies as far from
        // it as its mirror on the left: where the two squared distances are the same bit
        // for bit (at the dim's width, all of them), the root and the power are worked out
        // once for the pair, which halves the cost of the bitmap.
        for ix in 0..w_usize {
            let mirror = w_usize - 1 - ix;
            curve[ix] = if mirror < ix && dx2[mirror].to_bits() == dx2[ix].to_bits() {
                curve[mirror]
            } else {
                let d2 = dx2[ix] + dy2;
                if d2 >= 1.0 {
                    1.0
                } else {
                    d2.sqrt().powf(VIGNETTE_GAMMA)
                }
            };
        }
        let bayer_row = &BAYER_DITHER[iy & 3];
        let row_start = (pad_usize + iy) * stride;
        let Some(row) = bitmap.bgra.get_mut(row_start..row_start + stride) else {
            break;
        };

        let inner_start = pad_usize * 4;
        let inner_end = inner_start + w_usize * 4;
        if let Some(inner) = row.get_mut(inner_start..inner_end) {
            for (ix, (px, &t)) in inner
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(&curve)
                .enumerate()
            {
                let base_a = (center + span * t).clamp(0.0, 1.0);
                let a_f = (base_a + bayer_row[ix & 3]).clamp(0.0, 1.0);
                let a = (a_f * 255.0).round() as u8;
                *px = premul[usize::from(a)];
            }
            if pad_usize > 0 {
                let first = [inner[0], inner[1], inner[2], inner[3]];
                let last_off = (w_usize - 1) * 4;
                let last = [
                    inner[last_off],
                    inner[last_off + 1],
                    inner[last_off + 2],
                    inner[last_off + 3],
                ];
                row[..inner_start].as_chunks_mut::<4>().0.fill(first);
                row[inner_end..].as_chunks_mut::<4>().0.fill(last);
            }
        }
    }

    // Clamp top and bottom pad rows directly from the nearest inner edge row.
    if pad_usize > 0 {
        let first_inner = pad_usize * stride;
        let last_inner = (pad_usize + h_usize - 1) * stride;
        for oy in 0..pad_usize {
            bitmap
                .bgra
                .copy_within(first_inner..first_inner + stride, oy * stride);
            let dst_bottom = (pad_usize + h_usize + oy) * stride;
            bitmap
                .bgra
                .copy_within(last_inner..last_inner + stride, dst_bottom);
        }
    }

    bitmap
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn vignette_t_is_zero_at_center_monotonic_and_matches_curve() {
        assert_eq!(vignette_t(0.50, 0.48), 0.0);
        // Radial distance d = 0.58 along +u: u = 0.50 + 0.58 * 0.84.
        let t_mid = vignette_t(0.50 + 0.58 * 0.84, 0.48);
        assert!(
            (t_mid - 0.35).abs() < 0.01,
            "expected ~0.35 at d=0.58, got {t_mid}"
        );
        // Radial distance d = 1.0 along +u: u = 0.50 + 0.84.
        let t_edge = vignette_t(0.50 + 0.84, 0.48);
        assert!(
            (t_edge - 1.0).abs() < 1e-6,
            "expected 1.0 at d=1.0, got {t_edge}"
        );

        // Strictly monotonic along rays from the center.
        let mut prev = -1.0_f32;
        for step in 0..=100 {
            let frac = step as f32 / 100.0;
            let u = 0.50 + frac * 0.84;
            let t = vignette_t(u, 0.48);
            assert!(
                t > prev,
                "not strictly monotonic at step {step}: {t} <= {prev}"
            );
            prev = t;
        }
    }

    #[test]
    fn dark_and_light_dim_levels_match_spec() {
        assert_eq!(dim_for_theme(true), DIM_DARK_CENTER);
        assert_eq!(dim_for_theme(false), DIM_LIGHT_CENTER);
        assert!((dim_edge(DIM_DARK_CENTER) - 0.64).abs() < 1e-6);
        assert!((dim_edge(DIM_LIGHT_CENTER) - 0.70).abs() < 1e-6);
        assert_eq!(dim_edge(0.0), 0.0);
        assert_eq!(dim_edge(-0.1), 0.0);
        assert_eq!(dim_edge(0.90), 0.92);

        let dark_c = vignette_alpha(
            0.50,
            0.48,
            dim_for_theme(true),
            dim_edge(dim_for_theme(true)),
        );
        let light_c = vignette_alpha(
            0.50,
            0.48,
            dim_for_theme(false),
            dim_edge(dim_for_theme(false)),
        );
        let dark_corner =
            vignette_alpha(0.0, 0.0, dim_for_theme(true), dim_edge(dim_for_theme(true)));
        let light_corner = vignette_alpha(
            0.0,
            0.0,
            dim_for_theme(false),
            dim_edge(dim_for_theme(false)),
        );
        assert!((dark_c - 0.48).abs() < 1e-6);
        assert!((light_c - 0.54).abs() < 1e-6);
        assert!(light_c > dark_c);
        assert!(dark_corner > dark_c);
        assert!(light_corner > dark_corner);
        assert_eq!(dim_bgra(128), [12, 9, 7, 128]);
    }

    #[test]
    fn vignette_bitmap_is_premultiplied_and_clamps_pad_border() {
        let pad = 1;
        let bmp = vignette_bitmap(
            VIGNETTE_SIZE,
            DIM_DARK_CENTER,
            dim_edge(DIM_DARK_CENTER),
            pad,
        );
        assert_eq!(
            bmp.size,
            Size {
                w: VIGNETTE_SIZE.w + 2 * pad,
                h: VIGNETTE_SIZE.h + 2 * pad,
            }
        );

        // Premultiplied BGRA invariant on every pixel.
        for y in 0..bmp.size.h {
            for x in 0..bmp.size.w {
                let [b, g, r, a] = bmp.pixel(x, y).unwrap();
                assert!(
                    b <= a && g <= a && r <= a,
                    "premultiplied invariant violated at ({x}, {y}): [{b}, {g}, {r}, {a}]"
                );
            }
        }

        // Corners darker (higher alpha) than center.
        let center_a = bmp
            .pixel(pad + VIGNETTE_SIZE.w / 2, pad + VIGNETTE_SIZE.h / 2)
            .unwrap()[3];
        let corner_a = bmp.pixel(pad, pad).unwrap()[3];
        assert!(
            corner_a > center_a,
            "expected corner {corner_a} > center {center_a}"
        );

        // Border pixels strictly equal their nearest inner edge pixel.
        let last_x = pad + VIGNETTE_SIZE.w - 1;
        let last_y = pad + VIGNETTE_SIZE.h - 1;
        for x in 0..VIGNETTE_SIZE.w {
            assert_eq!(bmp.pixel(pad + x, 0), bmp.pixel(pad + x, pad));
            assert_eq!(bmp.pixel(pad + x, last_y + 1), bmp.pixel(pad + x, last_y));
        }
        for y in 0..VIGNETTE_SIZE.h {
            assert_eq!(bmp.pixel(0, pad + y), bmp.pixel(pad, pad + y));
            assert_eq!(bmp.pixel(last_x + 1, pad + y), bmp.pixel(last_x, pad + y));
        }
        assert_eq!(bmp.pixel(0, 0), bmp.pixel(pad, pad));
        assert_eq!(bmp.pixel(last_x + 1, 0), bmp.pixel(last_x, pad));
        assert_eq!(bmp.pixel(0, last_y + 1), bmp.pixel(pad, last_y));
        assert_eq!(bmp.pixel(last_x + 1, last_y + 1), bmp.pixel(last_x, last_y));

        // Zero dim yields completely transparent zero pixels even with dithering.
        let zero = vignette_bitmap(Size { w: 16, h: 16 }, 0.0, dim_edge(0.0), 1);
        assert!(zero.bgra.iter().all(|&b| b == 0));
    }

    /// Each pixel is what the curve gives at its own place, also right of the middle,
    /// where the value comes from the mirrored column: at the dim's size, at an odd one
    /// and at one where left and right do not mirror exactly.
    #[test]
    fn vignette_bitmap_gives_each_pixel_its_own_value() {
        let (center, edge) = (DIM_DARK_CENTER, dim_edge(DIM_DARK_CENTER));
        // At the dim's width every column has its mirror's squared distance, bit for bit.
        let dx2 = |ix: u32| {
            let dx = ((ix as f32 + 0.5) * (1.0 / VIGNETTE_SIZE.w as f32) - 0.50) / 0.84;
            (dx * dx).to_bits()
        };
        assert!((0..VIGNETTE_SIZE.w).all(|ix| dx2(ix) == dx2(VIGNETTE_SIZE.w - 1 - ix)));
        for size in [VIGNETTE_SIZE, Size { w: 37, h: 21 }, Size { w: 100, h: 3 }] {
            let bitmap = vignette_bitmap(size, center, edge, 1);
            let (inv_w, inv_h) = (1.0 / size.w as f32, 1.0 / size.h as f32);
            let [r_base, g_base, b_base] = DIM_RGB.map(|c| f32::from(c) / 255.0);
            for iy in 0..size.h {
                let dy = ((iy as f32 + 0.5) * inv_h - 0.48) / 0.82;
                for ix in 0..size.w {
                    let dx = ((ix as f32 + 0.5) * inv_w - 0.50) / 0.84;
                    let d = (dx * dx + dy * dy).sqrt();
                    let t = d.clamp(0.0, 1.0).powf(VIGNETTE_GAMMA);
                    let base = (center + (edge - center) * t).clamp(0.0, 1.0);
                    let dither = BAYER_DITHER[iy as usize & 3][ix as usize & 3];
                    let a = ((base + dither).clamp(0.0, 1.0) * 255.0).round() as u8;
                    let af = f32::from(a);
                    let expected = [
                        ((b_base * af).round() as u8).min(a),
                        ((g_base * af).round() as u8).min(a),
                        ((r_base * af).round() as u8).min(a),
                        a,
                    ];
                    assert_eq!(
                        bitmap.pixel(ix + 1, iy + 1),
                        Some(expected),
                        "pixel {ix}, {iy} of {size:?}"
                    );
                }
            }
        }
    }
}
