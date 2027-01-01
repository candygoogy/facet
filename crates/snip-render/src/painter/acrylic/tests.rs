use snip_geometry::{Bitmap, Size};

use super::*;
use crate::renderer::{Backend, Renderer};

const RECIPE: Recipe = Recipe {
    blur_dip: 8.0,
    saturation: 1.0,
    luminosity: [0x2c, 0x2c, 0x2c, 0xf5],
    tint: [0x2c, 0x2c, 0x2c, 0x26],
    noise: 0.02,
    blend: true,
};

#[test]
fn large_high_sigma_acrylic_downscales_and_keeps_clipped_parity() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 540, h: 300 };
    let mut bmp = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let i = ((y * size.w + x) * 4) as usize;
            let check = ((x / 20) + (y / 20)) % 2 == 0;
            bmp.bgra[i..i + 4].copy_from_slice(&[
                if check { 0xd0 } else { 0x30 },
                (y * 255 / size.h) as u8,
                (x * 255 / size.w) as u8,
                0xff,
            ]);
        }
    }
    let img = r.image(&bmp).unwrap();
    let backdrop = Backdrop::new(0.4);
    // 520 x 260 = 135_200 >= DOWNSCALE_MIN_PIXELS with sigma = 30.0 >= DOWNSCALE_MIN_SIGMA.
    let area = Rect {
        left: 10,
        top: 20,
        right: 530,
        bottom: 280,
    };
    let panel = RectF {
        left: 42.0,
        top: 52.0,
        right: 320.0,
        bottom: 112.0,
    };
    let recipe = Recipe {
        blur_dip: 30.0,
        ..RECIPE
    };
    let under = Under {
        image: &img,
        origin: Point { x: 0, y: 0 },
        backdrop: &backdrop,
        dim: 0.4,
        hole: &[],
    };

    let mut whole_t = r.offscreen(size).unwrap();
    let mut p = whole_t.begin().unwrap();
    assert!(p.acrylic(&under, panel, 8.0, area, &recipe, 30.0));
    p.finish().unwrap();
    let whole = whole_t.read_back().unwrap();

    {
        let s = backdrop.state.borrow();
        assert_eq!(s.surfaces.len(), 1);
        assert_eq!(s.surfaces[0].scale, DOWNSCALE_STEP as f32);
    }

    // Clipped partial repaint over the same cached downscaled backdrop must match whole.
    let mut parts_t = r.offscreen(size).unwrap();
    let mut p = parts_t.begin().unwrap();
    for (left, right) in [(0.0, 180.0), (180.0, size.w as f32)] {
        let band = RectF {
            left,
            top: 0.0,
            right,
            bottom: size.h as f32,
        };
        p.clip(band, |p| {
            assert!(p.acrylic(&under, panel, 8.0, area, &recipe, 30.0));
        });
    }
    p.finish().unwrap();
    let parts = parts_t.read_back().unwrap();
    assert_eq!(whole.bgra, parts.bgra);
}

#[test]
fn clipping_preserves_the_shadow_and_width_changes_reuse_it() {
    let r = Renderer::new(Backend::Software).unwrap();
    let canvas = Size { w: 720, h: 200 };
    let mut t_sliced = r.offscreen(canvas).unwrap();
    let mut t_clipped = r.offscreen(canvas).unwrap();

    let (scale, h, widths) = (150, 45, &[140u32, 480]);
    let s = scale as f32 / 100.0;
    let radius = 8.0 * s;
    let layers = [
        ShadowLayer {
            dy: 8.0 * s,
            sigma: 8.0 * s,
            color: [0, 0, 0, 0x3d],
        },
        ShadowLayer {
            dy: 0.0,
            sigma: 1.0 * s,
            color: [0, 0, 0, 0x2e],
        },
    ];
    let sliced_backdrop = Backdrop::new(0.0);
    for &w in widths {
        for &(x, y, opacity) in &[(70.0f32, 70.0f32, 1.0f32), (70.3, 70.7, 0.5)] {
            let shape = RectF {
                left: x,
                top: y,
                right: x + w as f32,
                bottom: y + h as f32,
            };
            // Sliced path (normal `soft_shadow`).
            let mut p = t_sliced.begin().unwrap();
            p.clear([0, 0, 0, 0]);
            p.soft_shadow(&sliced_backdrop, shape, radius, &layers, opacity);
            p.finish().unwrap();
            let actual = t_sliced.read_back().unwrap();

            // Clipped partial repaint over the same 3-slice shadow must be bit-identical.
            let mid_x = (x + w as f32 / 2.0).round();
            let mut p = t_clipped.begin().unwrap();
            p.clear([0, 0, 0, 0]);
            for band in [
                RectF {
                    left: 0.0,
                    top: 0.0,
                    right: mid_x,
                    bottom: canvas.h as f32,
                },
                RectF {
                    left: mid_x,
                    top: 0.0,
                    right: canvas.w as f32,
                    bottom: canvas.h as f32,
                },
            ] {
                p.clip(band, |p| {
                    p.soft_shadow(&sliced_backdrop, shape, radius, &layers, opacity);
                });
            }
            p.finish().unwrap();
            let clipped = t_clipped.read_back().unwrap();
            assert_eq!(
                actual.bgra, clipped.bgra,
                "clipped 3-slice shadow must be bit-identical at scale={scale}% w={w} pos=({x},{y})"
            );
        }
    }
    // All widths of the same `(h, radius, layers)` share 1 cached template.
    assert_eq!(
        sliced_backdrop.state.borrow().shadows_made,
        1,
        "expected 1 cached shadow template at scale={scale}%"
    );
    // Painting another width with the cached template allocates nothing.
    let extra = RectF {
        left: 70.0,
        top: 70.0,
        right: 70.0 + (widths[0] + 47) as f32,
        bottom: 70.0 + h as f32,
    };
    let mut p = t_sliced.begin().unwrap();
    let allocs = crate::allocations::during(|| {
        p.soft_shadow(&sliced_backdrop, extra, radius, &layers, 1.0);
    });
    p.finish().unwrap();
    assert_eq!(allocs, 0);
    assert_eq!(sliced_backdrop.state.borrow().shadows_made, 1);
}
