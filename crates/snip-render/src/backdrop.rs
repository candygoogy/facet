//! The overlay's Studio Vignette backdrop model: cool-slate tint, theme-aware scrim
//! strength, elliptical vignette curve, and Bayer-dithered padded texture generation.

use snip_geometry::{Bitmap, Size};

/// Cool-slate scrim colour (`#070A10`) in RGB order.
pub const DIM_RGB: [u8; 3] = [7, 10, 16];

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

/// 4×4 ordered Bayer threshold matrix (`0..16`) for 8-bit gradient dithering.
const BAYER_4X4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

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

    for oy in 0..out_h {
        let iy = oy.saturating_sub(pad).min(size.h - 1);
        let v = (iy as f32 + 0.5) * inv_h;
        let bayer_row = &BAYER_4X4[(iy & 3) as usize];
        let row_offset = oy as usize * out_w as usize * 4;

        for ox in 0..out_w {
            let ix = ox.saturating_sub(pad).min(size.w - 1);
            let u = (ix as f32 + 0.5) * inv_w;
            let bayer = (f32::from(bayer_row[(ix & 3) as usize]) + 0.5) / 16.0 - 0.5;
            let a_f = (vignette_alpha(u, v, center, edge) + bayer / 255.0).clamp(0.0, 1.0);
            let a = (a_f * 255.0).round() as u8;
            let af = f32::from(a) / 255.0;
            let r = ((f32::from(DIM_RGB[0]) * af).round() as u8).min(a);
            let g = ((f32::from(DIM_RGB[1]) * af).round() as u8).min(a);
            let b = ((f32::from(DIM_RGB[2]) * af).round() as u8).min(a);

            let at = row_offset + ox as usize * 4;
            if let Some(px) = bitmap.bgra.get_mut(at..at + 4) {
                px.copy_from_slice(&[b, g, r, a]);
            }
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
        assert_eq!(dim_bgra(128), [16, 10, 7, 128]);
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
}
