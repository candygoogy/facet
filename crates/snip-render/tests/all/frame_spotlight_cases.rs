//! Focused edge-case tests for Frame and Spotlight in `snip-render`.

use std::sync::Arc;

use crate::common::{control_rect, rect, solid_bitmap};
use snip_draw::frame::{Background, Frame};
use snip_draw::spotlight::{Light, Spotlight};
use snip_draw::{Blur, BlurLook, Document, Object, Redaction, Tool, default_style};
use snip_geometry::frame::wallpaper::{Position, Wallpaper};
use snip_geometry::frame::{Layout, Ratio, Shape};
use snip_geometry::{Bitmap, Point, RectF, Region, Size, dip_to_px};
use snip_render::frame::{Picture, Prepared, compose, preview};
use snip_render::{
    Backend, ControlId, FlyoutKind, FrameItem, FramePanel, FrameSlider, RecordAction, Renderer,
    SpotItem, SpotPanel, TextTools, ToolbarKind, command_row, flatten, flyout, markup_toolbar,
};

fn wallpaper_bg(size: Size, bgra: [u8; 4], blur: u8) -> Background {
    let area = rect(0, 0, size.w as i32, size.h as i32);
    let image = Wallpaper::new(
        area,
        area,
        Position::Fill,
        [10, 20, 30],
        Some(solid_bitmap(size, bgra)),
    )
    .unwrap();
    Background::Wallpaper {
        image: Arc::new(image),
        blur,
    }
}

#[test]
fn one_pixel_frame_all_backgrounds_and_spotlight() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 1, h: 1 };
    let crop = rect(0, 0, 1, 1);
    let base = solid_bitmap(size, [20, 40, 220, 255]);
    let doc = Document::new(size);

    let backgrounds = [
        Background::Match(0),
        Background::Gradient(0),
        Background::Colour([30, 80, 140]),
        wallpaper_bg(Size { w: 16, h: 16 }, [90, 120, 150, 255], 0),
        wallpaper_bg(Size { w: 16, h: 16 }, [90, 120, 150, 255], 35),
        Background::None,
    ];
    for background in backgrounds {
        let frame = Frame {
            shape: Shape::default(),
            background,
        };
        let prep = Prepared::new(&frame, &doc, crop, Picture::Finished(&base)).unwrap();
        let out = prep.render().unwrap();
        assert_eq!(out.size, Size { w: 105, h: 105 });
        let p = prep.layout().picture();
        assert_eq!(
            out.pixel(p.left as u32, p.top as u32),
            Some([20, 40, 220, 255])
        );
        let fit = prep.preview(Size { w: 32, h: 32 }).unwrap();
        assert_eq!(fit.size, Size { w: 32, h: 32 });
        let edge = preview::Edge::new(prep.layout(), frame.shape);
        assert!(edge.bitmap().is_some());
        if !matches!(frame.background, Background::Colour(_) | Background::None) {
            let hue = preview::hue(&doc, prep.layout(), Picture::Finished(&base));
            assert!(
                preview::paper(&frame.background, out.size, hue, Size { w: 256, h: 256 }).is_some()
            );
        }
    }

    // 1x1 picture with Spotlight (blur 0 and blur 50) + Frame combined.
    // Spotlight rounds each light with radius capped at 0.5 * min(w, h) = 0.5 px, so on a 1x1
    // canvas the single pixel sits inside the inscribed circle: strictly brighter than 60% dim
    // ([8, 16, 88, 255]), identical for blur 0 and blur 50, and preserved verbatim inside Frame.
    let mut first_lit = None;
    for blur in [0, 50] {
        let mut spot_doc = Document::new(size);
        assert!(spot_doc.set_spotlight(
            Spotlight {
                lights: vec![Light {
                    rect: crop,
                    part: None,
                }],
                dim: 60,
                blur,
            },
            false,
        ));
        let flat = flatten(&r, &base, &spot_doc, Point::default(), &Region::Rect(crop)).unwrap();
        let px = flat.pixel(0, 0).unwrap();
        assert_eq!(px[3], 255);
        assert!(px[0] > 8 && px[0] <= 20, "blur={blur} px={px:?}");
        assert!(px[1] > 16 && px[1] <= 40, "blur={blur} px={px:?}");
        assert!(px[2] > 88 && px[2] <= 220, "blur={blur} px={px:?}");
        if let Some(prev) = first_lit {
            assert_eq!(
                px, prev,
                "1x1 Spotlight blur must not change the lone pixel"
            );
        } else {
            first_lit = Some(px);
        }
        let frame = Frame {
            shape: Shape::default(),
            background: Background::Colour([255, 255, 255]),
        };
        let framed = compose(flat, &spot_doc, crop, Some(&frame)).unwrap();
        assert_eq!(framed.size, Size { w: 105, h: 105 });
        assert_eq!(framed.pixel(52, 52), Some(px));
        assert_eq!(framed.pixel(0, 0), Some([255, 255, 255, 255]));
    }
}

#[test]
fn tall_65536_frame_and_spotlight_render() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 16, h: 65_536 };
    let crop = rect(0, 0, 16, 65_536);
    let base = solid_bitmap(size, [100, 150, 200, 255]);
    let doc = Document::new(size);

    // Tight frame (space=0, ratio=Auto) works at 65,536 height across all backgrounds,
    // including tiled wallpaper (blur=1) and downsampled pin preview.
    let tight = Shape {
        space: 0,
        corners: 8,
        shadow: 55,
        ratio: Ratio::Auto,
    };
    let looks = [
        Background::None,
        Background::Colour([15, 25, 35]),
        Background::Gradient(1),
        Background::Match(0),
        wallpaper_bg(Size { w: 64, h: 64 }, [50, 80, 110, 255], 1),
        wallpaper_bg(Size { w: 64, h: 64 }, [50, 80, 110, 255], 35),
    ];
    for background in looks {
        let frame = Frame {
            shape: tight,
            background,
        };
        let prep = Prepared::new(&frame, &doc, crop, Picture::Finished(&base)).unwrap();
        assert_eq!(prep.layout().size(), size);
        for y in [0, 8, 4096, 32_768, 65_535] {
            let row = prep.tile(rect(0, y, 16, y + 1)).unwrap().bgra;
            if y == 32_768 {
                assert_eq!(&row[8 * 4..9 * 4], &[100, 150, 200, 255]);
            }
            assert!(
                row.as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| px[..3].iter().all(|&c| c <= px[3]))
            );
        }
        if matches!(frame.background, Background::Wallpaper { .. }) {
            let paper =
                preview::paper(&frame.background, size, None, Size { w: 2560, h: 1600 }).unwrap();
            assert!(paper.size.w >= 1 && paper.size.h <= 1600);
        }
        if matches!(frame.background, Background::Colour(_)) {
            let fitted = prep
                .preview(Size {
                    w: 16_384,
                    h: 16_384,
                })
                .unwrap();
            assert_eq!(fitted.size, Size { w: 4, h: 16_384 });
        }
    }

    // Spotlight on 16x65,536 across the 4096-row band seam with blur 0 and blur 60.
    for blur in [0, 60] {
        let mut spot_doc = Document::new(size);
        // Light straddles the 4096-px band boundary (rows 4000..4200).
        assert!(spot_doc.set_spotlight(
            Spotlight {
                lights: vec![Light {
                    rect: rect(0, 4000, 16, 4200),
                    part: None,
                }],
                dim: 60,
                blur,
            },
            false,
        ));
        let out = flatten(&r, &base, &spot_doc, Point::default(), &Region::Rect(crop)).unwrap();
        assert_eq!(out.size, size);
        // Bright inside the light on both sides of the 4096 band seam.
        assert_eq!(out.pixel(8, 4095), Some([100, 150, 200, 255]));
        assert_eq!(out.pixel(8, 4096), Some([100, 150, 200, 255]));
        // Dimmed outside the light at top, near seam, and bottom.
        for y in [10, 3900, 4300, 65_530] {
            assert_eq!(
                out.pixel(8, y),
                Some([40, 60, 80, 255]),
                "blur={blur} y={y}"
            );
        }
    }
}

#[test]
fn transparent_picture_frame_and_spotlight() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 80, h: 60 };
    let crop = rect(0, 0, 80, 60);
    let clear = Bitmap::new(size);
    let doc = Document::new(size);

    // Fully transparent picture with Background::None stays transparent inside (no shadow inside),
    // while shadow still renders outside the picture bounds.
    let none_frame = Frame {
        shape: Shape::default(),
        background: Background::None,
    };
    let none_out = compose(clear.clone(), &doc, crop, Some(&none_frame)).unwrap();
    let layout = Layout::new(crop, Shape::default()).unwrap();
    let p = layout.picture();
    assert_eq!(
        none_out.pixel((p.left + 20) as u32, (p.top + 20) as u32),
        Some([0, 0, 0, 0])
    );
    assert!(
        none_out
            .pixel((p.left + 20) as u32, (p.bottom + 2) as u32)
            .unwrap()[3]
            > 0
    );
    assert!(
        none_out
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[..3].iter().all(|&c| c <= px[3]))
    );

    // Fully transparent picture with solid Colour shows the background colour cleanly inside
    // (no shadow inside), and Match falls back to neutral gradient without failing.
    let colour_frame = Frame {
        shape: Shape::default(),
        background: Background::Colour([80, 120, 200]),
    };
    let colour_out = compose(clear.clone(), &doc, crop, Some(&colour_frame)).unwrap();
    assert_eq!(
        colour_out.pixel((p.left + 20) as u32, (p.top + 20) as u32),
        Some([200, 120, 80, 255])
    );
    let match_frame = Frame {
        shape: Shape::default(),
        background: Background::Match(0),
    };
    assert!(compose(clear.clone(), &doc, crop, Some(&match_frame)).is_some());

    // Semi-transparent + fully transparent regions under Spotlight (blur 0 & 50) + Frame::None.
    let mut mixed = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let at = ((y * size.w + x) * 4) as usize;
            let px = if x < 40 {
                [0, 0, 0, 0]
            } else {
                [100, 50, 25, 128]
            };
            mixed.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    for blur in [0, 50] {
        let mut spot_doc = Document::new(size);
        assert!(spot_doc.set_spotlight(
            Spotlight {
                lights: vec![Light {
                    rect: rect(20, 10, 60, 50),
                    part: None,
                }],
                dim: 60,
                blur,
            },
            false,
        ));
        let flat = flatten(&r, &mixed, &spot_doc, Point::default(), &Region::Rect(crop)).unwrap();
        // Fully transparent interior stays transparent (not darkened to opaque black).
        assert_eq!(flat.pixel(25, 30), Some([0, 0, 0, 0]));
        assert_eq!(flat.pixel(2, 2), Some([0, 0, 0, 0]));
        // Premultiplied alpha invariant holds across every pixel.
        assert!(
            flat.bgra
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[..3].iter().all(|&c| c <= px[3]))
        );
        let framed = compose(flat, &spot_doc, crop, Some(&none_frame)).unwrap();
        assert!(
            framed
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[..3].iter().all(|&c| c <= px[3]))
        );
    }
}

#[test]
fn light_over_black_box_blur_and_pixelate_keeps_secrets_hidden() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 200, h: 120 };
    let crop = rect(0, 0, 200, 120);
    let light = rect(20, 20, 160, 100);
    let box_area = rect(50, 35, 120, 85);

    let mut base_a = solid_bitmap(size, [180, 120, 60, 255]);
    let mut base_b = base_a.clone();
    // Put completely different secret pixels inside `box_area` in base_a vs base_b, two
    // colours in turn: a blur or mosaic of one flat colour is rightly that colour.
    let secret_a = [[0, 0, 255, 255], [255, 0, 0, 255]];
    let secret_b = [[255, 255, 0, 255], [0, 255, 255, 255]];
    for y in box_area.top..box_area.bottom {
        for x in box_area.left..box_area.right {
            let i = (y as usize * size.w as usize + x as usize) * 4;
            let turn = (x + y) as usize % 2;
            base_a.bgra[i..i + 4].copy_from_slice(&secret_a[turn]);
            base_b.bgra[i..i + 4].copy_from_slice(&secret_b[turn]);
        }
    }

    // 1. Light directly over a Black box (with Spotlight blur 0 and 90).
    for blur in [0, 90] {
        let mut doc = Document::new(size);
        assert!(doc.set_spotlight(
            Spotlight {
                lights: vec![Light {
                    rect: light,
                    part: None,
                }],
                dim: 60,
                blur,
            },
            false,
        ));
        doc.add(Object::Redaction(Redaction {
            rect: RectF::from(box_area),
        }));
        let out_a = flatten(&r, &base_a, &doc, Point::default(), &Region::Rect(crop)).unwrap();
        let out_b = flatten(&r, &base_b, &doc, Point::default(), &Region::Rect(crop)).unwrap();
        assert_eq!(out_a, out_b, "secret leaked with spotlight blur={blur}");
        // Inside the light AND inside the black box: solid opaque black.
        assert_eq!(out_a.pixel(80, 60), Some([0, 0, 0, 255]));
        // Inside the light, outside the black box: bright original.
        assert_eq!(out_a.pixel(30, 30), Some([180, 120, 60, 255]));
        // Outside the light: dimmed.
        assert_eq!(out_a.pixel(5, 5), Some([72, 48, 24, 255]));
    }

    // 2. Light directly over Blur and Pixelate (Spotlight blur=90):
    // pixels outside the obscured region never depend on secrets inside it.
    for look in [BlurLook::Blur, BlurLook::Pixelate] {
        let mut doc = Document::new(size);
        assert!(doc.set_spotlight(
            Spotlight {
                lights: vec![Light {
                    rect: light,
                    part: None,
                }],
                dim: 60,
                blur: 90,
            },
            false,
        ));
        doc.add(Object::Blur(Blur {
            rect: RectF::from(box_area),
            look,
            strength: 5,
        }));
        let out_a = flatten(&r, &base_a, &doc, Point::default(), &Region::Rect(crop)).unwrap();
        let out_b = flatten(&r, &base_b, &doc, Point::default(), &Region::Rect(crop)).unwrap();
        // Outside the light and outside the blur feather: unchanged by secret pixels.
        for (x, y) in [(5, 5), (10, 60), (180, 60), (100, 110)] {
            assert_eq!(
                out_a.pixel(x, y),
                out_b.pixel(x, y),
                "{look:?} at ({x},{y})"
            );
        }
        // Inside the blur box, no pixel is a raw secret one, nor black instead of a blur.
        for y in box_area.top + 12..box_area.bottom - 12 {
            for x in box_area.left + 12..box_area.right - 12 {
                for (out, secret) in [(&out_a, secret_a), (&out_b, secret_b)] {
                    let px = out.pixel(x as u32, y as u32).unwrap();
                    assert!(!secret.contains(&px), "{look:?} at ({x},{y}): {px:?}");
                    assert!(
                        px[..3].iter().any(|&c| c > 60),
                        "{look:?} at ({x},{y}) black"
                    );
                }
            }
        }
    }
}
