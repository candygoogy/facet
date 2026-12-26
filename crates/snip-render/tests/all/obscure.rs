//! Blur and pixelate: what they hide, and that they leave everything else alone. Off-screen,
//! on the software backend, over made-up pictures (never a capture).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{monitor, p, paint_offscreen, rect};
use snip_draw::{
    Blur, BlurLook, Color, Document, Object, Shape, ShapeKind, blur_block, blur_feather,
    blur_sigma, pixel_block,
};
use snip_geometry::{
    Bitmap, Layout, Mode, Point, PointF, Pointer, Rect, RectF, Region, Selection, Size,
};
use snip_render::{
    Backdrop, Backend, Backing, DrawingView, MarkupView, Motion, OverlayView, Renderer, Target,
    ViewTransform, assert_picture, capture_bar, flatten, paint_document, paint_underlay,
    paint_underlay_parts,
};

const RED: Color = Color {
    r: 255,
    g: 0,
    b: 0,
    a: 255,
};
const BLUE: Color = Color {
    r: 0,
    g: 0x40,
    b: 255,
    a: 255,
};

fn rf(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
    RectF {
        left,
        top,
        right,
        bottom,
    }
}

fn blur(rect: RectF, look: BlurLook, strength: u8) -> Object {
    Object::Blur(Blur {
        rect,
        look,
        strength,
    })
}

fn line(a: PointF, b: PointF, color: Color, width: f32) -> Object {
    Object::Shape(Shape {
        kind: ShapeKind::Line,
        a,
        b,
        outline: color,
        width,
        fill: None,
        angle: 0.0,
    })
}

fn doc(size: Size, objects: Vec<Object>) -> Document {
    let mut d = Document::new(size);
    for o in objects {
        d.add(o);
    }
    d
}

/// A picture with a different colour in nearly every pixel, so any shift shows.
fn varied(size: Size) -> Bitmap {
    let mut b = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let at = ((y * size.w + x) * 4) as usize;
            let px = [
                (x * 7 + y * 3) as u8,
                (y * 5 + x) as u8,
                ((x ^ y) * 11) as u8,
                255,
            ];
            b.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    b
}

/// Black and white pixels, one pixel each.
fn checkerboard(size: Size) -> Bitmap {
    let mut b = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            let at = ((y * size.w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    b
}

/// The whole of `base` with the drawing flattened into it.
fn flat(r: &Renderer, base: &Bitmap, d: &Document) -> Bitmap {
    let out = Region::Rect(Rect {
        left: 0,
        top: 0,
        right: base.size.w as i32,
        bottom: base.size.h as i32,
    });
    flatten(r, base, d, Point { x: 0, y: 0 }, &out).unwrap()
}

fn close(a: [u8; 4], b: [u8; 4], by: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= by)
}

/// The mean colour of the pixels of `base` in `x0..x1`, `y0..y1`.
fn mean(base: &Bitmap, x0: u32, y0: u32, x1: u32, y1: u32) -> [u8; 4] {
    let mut sum = [0u64; 4];
    let mut n = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let px = base.pixel(x, y).unwrap();
            for c in 0..4 {
                sum[c] += u64::from(px[c]);
            }
            n += 1;
        }
    }
    sum.map(|s| ((s + n / 2) / n) as u8)
}

#[test]
fn pixelate_blocks_are_uniform() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 100, h: 100 };
    let base = checkerboard(size);
    let d = doc(
        size,
        vec![blur(rf(10.0, 10.0, 82.0, 82.0), BlurLook::Pixelate, 1)],
    );
    let f = flat(&r, &base, &d);
    let n = pixel_block(1);
    assert_eq!(72 % n, 0, "whole blocks only");
    for by in 0..72 / n {
        for bx in 0..72 / n {
            let (x0, y0) = (10 + bx * n, 10 + by * n);
            let want = mean(&base, x0, y0, x0 + n, y0 + n);
            let first = f.pixel(x0, y0).unwrap();
            assert!(
                close(first, want, 1),
                "block {bx},{by}: {first:?} not {want:?}"
            );
            for y in y0..y0 + n {
                for x in x0..x0 + n {
                    assert_eq!(f.pixel(x, y), Some(first), "block {bx},{by} at {x},{y}");
                }
            }
        }
    }
}

fn pixelation(size: Size, area: Rect, strength: u8) -> Document {
    doc(size, vec![blur(area.into(), BlurLook::Pixelate, strength)])
}

/// Blocks start at the rectangle's top left. The last row and column can be short.
fn blocks(area: Rect, side: u32) -> impl Iterator<Item = (u32, u32, u32, u32)> {
    let (right, bottom) = (area.right as u32, area.bottom as u32);
    (area.top as u32..bottom)
        .step_by(side as usize)
        .flat_map(move |y| {
            (area.left as u32..right)
                .step_by(side as usize)
                .map(move |x| (x, y, (x + side).min(right), (y + side).min(bottom)))
        })
}

#[test]
fn pixelate_averages_each_block_inside_the_rect() {
    // Odd and even block sides, with blocks cut by the right and bottom edges.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 140, h: 120 };
    let base = varied(size);
    let area = rect(13, 7, 113, 90);
    for strength in [1u8, 3] {
        let f = flat(&r, &base, &pixelation(size, area, strength));
        for (x0, y0, x1, y1) in blocks(area, pixel_block(strength)) {
            let want = mean(&base, x0, y0, x1, y1);
            for y in y0..y1 {
                for x in x0..x1 {
                    let got = f.pixel(x, y).unwrap();
                    assert!(
                        close(got, want, 1),
                        "strength {strength} at {x},{y}: {got:?}, block mean {want:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn outside_the_rect_and_its_band_is_untouched() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 160, h: 120 };
    let base = varied(size);
    let rect = rect(30, 20, 111, 93);
    for look in [BlurLook::Blur, BlurLook::Pixelate] {
        for strength in [1u8, 4, 10] {
            let d = doc(size, vec![blur(RectF::from(rect), look, strength)]);
            let f = flat(&r, &base, &d);
            // A blur's feather band lies outside its box; a pixelation has none.
            let band = match look {
                BlurLook::Blur => blur_feather(strength) as i32,
                BlurLook::Pixelate => 0,
            };
            let painted = Rect {
                left: rect.left - band,
                top: rect.top - band,
                right: rect.right + band,
                bottom: rect.bottom + band,
            };
            let mut changed_inside = 0;
            for y in 0..size.h {
                for x in 0..size.w {
                    let at = Point {
                        x: x as i32,
                        y: y as i32,
                    };
                    if rect.contains(at) {
                        changed_inside += usize::from(f.pixel(x, y) != base.pixel(x, y));
                    } else if !painted.contains(at) {
                        assert_eq!(
                            f.pixel(x, y),
                            base.pixel(x, y),
                            "{look:?} {strength} at {x},{y}"
                        );
                    }
                }
            }
            // And it does hide what is inside.
            let area = (rect.width() * rect.height()) as usize;
            assert!(
                changed_inside > area * 9 / 10,
                "{look:?} {strength}: only {changed_inside} of {area} pixels changed"
            );
        }
    }
}

/// `base` with the pixels of every block of side `n` (aligned to the picture's top left)
/// turned half a turn inside their block: the same block means, a different picture.
fn turned_in_blocks(base: &Bitmap, n: u32) -> Bitmap {
    let size = base.size;
    let mut out = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let (bx, by) = (x / n * n, y / n * n);
            let (sx, sy) = (bx + n - 1 - (x - bx), by + n - 1 - (y - by));
            let px = base.pixel(sx, sy).unwrap();
            let at = ((y * size.w + x) * 4) as usize;
            out.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    out
}

/// The largest difference of any colour channel between `a` and `b` inside `r`.
fn worst_inside(a: &Bitmap, b: &Bitmap, r: Rect) -> u8 {
    let mut worst = 0;
    for y in r.top as u32..r.bottom as u32 {
        for x in r.left as u32..r.right as u32 {
            let (p, q) = (a.pixel(x, y).unwrap(), b.pixel(x, y).unwrap());
            for c in 0..3 {
                worst = worst.max(p[c].abs_diff(q[c]));
            }
        }
    }
    worst
}

#[test]
fn a_blur_keeps_nothing_of_the_picture_but_its_block_means() {
    // Two pictures whose blocks have the same means but whose pixels differ everywhere:
    // inside the box the blur shows the same, so nothing finer than a block (Pixelate's at
    // that strength) can be read back from it.
    let r = Renderer::new(Backend::Software).unwrap();
    for strength in [1u8, snip_draw::BLUR_DEFAULT_STRENGTH, 10] {
        let n = blur_block(strength);
        assert!(n >= pixel_block(strength));
        // Whole blocks only, so no block is cut by the picture's edge.
        let size = Size {
            w: n * 12,
            h: n * 9,
        };
        let a = varied(size);
        let b = turned_in_blocks(&a, n);
        assert_ne!(a.bgra, b.bgra);
        let rect = rect(
            n as i32 * 3 + 5,
            n as i32 * 2 + 3,
            n as i32 * 9 - 4,
            n as i32 * 7 - 2,
        );
        let d = doc(
            size,
            vec![blur(RectF::from(rect), BlurLook::Blur, strength)],
        );
        let (fa, fb) = (flat(&r, &a, &d), flat(&r, &b, &d));
        // Sums of the same values in another order, kept in 16-bit floats: a level at most.
        let worst = worst_inside(&fa, &fb, rect);
        assert!(worst <= 1, "strength {strength}: off by {worst}");
    }
}

#[test]
fn a_blur_over_the_picture_s_edge_mixes_in_nothing_from_past_it() {
    // One colour everywhere stays that colour: the blocks past the picture's edge are empty,
    // not black, and those the edge cuts count for what they hold.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 205, h: 131 };
    let mut base = Bitmap::new(size);
    for px in base.bgra.as_chunks_mut::<4>().0 {
        *px = [200, 180, 220, 255];
    }
    for strength in [1u8, 3, 6, 10] {
        for (x0, y0) in [(0.0, 0.0), (6.0, 9.0), (-40.0, -70.0)] {
            let box_ = rf(x0, y0, 205.0 - x0, 131.0 - y0);
            let f = flat(
                &r,
                &base,
                &doc(size, vec![blur(box_, BlurLook::Blur, strength)]),
            );
            let worst = worst_inside(&f, &base, rect(0, 0, 205, 131));
            assert!(
                worst <= 2,
                "strength {strength}, box from {x0},{y0}: off by {worst}"
            );
        }
    }
}

#[test]
fn a_blur_moved_shows_the_same_where_it_still_covers() {
    // The blocks belong to the picture, not to the box: a box moved by a few pixels averages
    // the same blocks, so nothing new shows through its moving edge or middle.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 320, h: 240 };
    let base = varied(size);
    let strength = snip_draw::BLUR_DEFAULT_STRENGTH;
    let at = |dx: f32, dy: f32| {
        doc(
            size,
            vec![blur(
                rf(60.0 + dx, 50.0 + dy, 260.0 + dx, 190.0 + dy),
                BlurLook::Blur,
                strength,
            )],
        )
    };
    let still = flat(&r, &base, &at(0.0, 0.0));
    for (dx, dy) in [(5.0, 0.0), (0.0, 7.0), (-11.0, 3.0)] {
        let moved = flat(&r, &base, &at(dx, dy));
        let both = rect(
            60 + (dx as i32).max(0),
            50 + (dy as i32).max(0),
            260 + (dx as i32).min(0),
            190 + (dy as i32).min(0),
        );
        let worst = worst_inside(&still, &moved, both);
        assert!(worst <= 1, "moved by {dx},{dy}: off by {worst}");
    }
}

#[test]
fn a_red_line_at_the_edge_tints_the_box_no_more_than_its_block() {
    // Replaces "no more than the Gaussian": a colour at the box's edge reaches into it only
    // through the mean of its block, and the middle, blocks away, not at all.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 320, h: 160 };
    let mut base = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            // White, with a red line 4 px wide along the box's left edge.
            let px = if (38..42).contains(&x) {
                [0, 0, 255, 255]
            } else {
                [255, 255, 255, 255]
            };
            let at = ((y * size.w + x) * 4) as usize;
            base.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    for strength in [1u8, 4, 10] {
        let d = doc(
            size,
            vec![blur(rf(40.0, 40.0, 280.0, 120.0), BlurLook::Blur, strength)],
        );
        let f = flat(&r, &base, &d);
        let n = f64::from(blur_block(strength));
        // The line's share of the block that holds it (the line sits in one block or two).
        let share = 4.0 / n;
        for y in [60u32, 80, 100] {
            // The middle of the box, over 100 px from the line: no red at all.
            let px = f.pixel(160, y).unwrap();
            assert!(
                px[0] >= 254 && px[1] >= 254,
                "strength {strength} at 160,{y}: {px:?}"
            );
            for x in [41u32, 44, 50, 70] {
                let px = f.pixel(x, y).unwrap();
                let lost = 255.0 - f64::from(px[0]);
                assert!(
                    lost <= 255.0 * share * 1.15 + 6.0,
                    "strength {strength} at {x},{y}: {px:?}, the line's share {share}"
                );
            }
        }
    }
}

#[test]
fn the_default_blur_leaves_no_trace_of_text() {
    // Black 1 px strokes on white, as small text is, under the
    // Blur look at its default strength: no pixel inside the box stands out from its
    // neighbours as a stroke's edge does (255 levels).
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 200, h: 130 };
    let mut base = Bitmap::new(size);
    for px in base.bgra.as_chunks_mut::<4>().0 {
        *px = [255, 255, 255, 255];
    }
    let mut ink = |x: u32, y: u32| {
        let at = ((y * size.w + x) * 4) as usize;
        base.bgra[at..at + 4].copy_from_slice(&[0, 0, 0, 255]);
    };
    // Four lines of 18 glyphs, 7 x 11 px each, 9 px apart: a stem, a top, middle and
    // bottom bar of varied length, and on every other glyph a second stem.
    for line in 0..4u32 {
        for g in 0..18u32 {
            let (x0, y0) = (20 + g * 9, 30 + line * 18);
            for y in y0..y0 + 11 {
                ink(x0, y);
                if g % 2 == 1 {
                    ink(x0 + 6, y);
                }
            }
            for (bar, dy) in [0u32, 5, 10].into_iter().enumerate() {
                for x in x0..x0 + 3 + (g + bar as u32) % 5 {
                    ink(x, y0 + dy);
                }
            }
        }
    }
    let rect = rect(16, 26, 186, 106);
    let strength = snip_draw::BLUR_DEFAULT_STRENGTH;
    let d = doc(
        size,
        vec![blur(RectF::from(rect), BlurLook::Blur, strength)],
    );
    let f = flat(&r, &base, &d);
    // Between two neighbours, a Gaussian of any picture as wide as the strength's own
    // (`blur_sigma`) differs by at most 255 / (sigma * sqrt(2 pi)): 10.6 levels at the
    // default sigma, 9.6. A blur of block means is softer still; 5 levels for rounding.
    let sigma = f64::from(blur_sigma(strength));
    let limit = 255.0 / (sigma * (2.0 * std::f64::consts::PI).sqrt()) + 5.0;
    let mut worst = (0.0f64, 0, 0);
    for y in rect.top as u32..rect.bottom as u32 - 1 {
        for x in rect.left as u32..rect.right as u32 - 1 {
            let here = f.pixel(x, y).unwrap();
            for next in [f.pixel(x + 1, y).unwrap(), f.pixel(x, y + 1).unwrap()] {
                for c in 0..3 {
                    let step = f64::from(here[c].abs_diff(next[c]));
                    if step > worst.0 {
                        worst = (step, x, y);
                    }
                }
            }
        }
    }
    assert!(
        worst.0 <= limit,
        "a step of {} levels at {},{} (limit {limit:.1})",
        worst.0,
        worst.1,
        worst.2
    );
}

#[test]
fn the_band_fades_from_blurred_to_sharp() {
    // A one-pixel checkerboard: blurred it is mid grey, sharp it is black or white. Across
    // the band, column by column, the picture comes back step by step.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 200, h: 120 };
    let base = checkerboard(size);
    let strength = 10u8;
    let d = doc(
        size,
        vec![blur(rf(40.0, 20.0, 120.0, 100.0), BlurLook::Blur, strength)],
    );
    let f = flat(&r, &base, &d);
    let band = blur_feather(strength) as u32;
    // How far a column is from the sharp picture, over the rows level with the box.
    let away = |x: u32| -> f64 {
        (30..90)
            .map(|y| {
                let a = f.pixel(x, y).unwrap()[0];
                let b = base.pixel(x, y).unwrap()[0];
                f64::from(a.abs_diff(b))
            })
            .sum::<f64>()
            / 60.0
    };
    // Fully blurred just inside, sharp past the band, and never back towards blurred.
    assert!(away(119) > 100.0, "{}", away(119));
    assert_eq!(away(120 + band), 0.0);
    let mut last = away(119);
    for x in 120..120 + band {
        let now = away(x);
        assert!(now <= last + 1.0, "column {x}: {now} after {last}");
        last = now;
    }
    assert!(away(120 + band - 1) < 20.0, "{}", away(120 + band - 1));
}

#[test]
fn covers_earlier_objects_only() {
    // A red line, a blur and a pixelation over part of it, then a blue line: the red line
    // is hidden under both, the blue one stays sharp.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 240, h: 120 };
    let base = varied(size);
    let d = doc(
        size,
        vec![
            line(p(10.0, 40.0), p(230.0, 40.0), RED, 6.0),
            blur(rf(30.0, 15.0, 110.0, 105.0), BlurLook::Blur, 2),
            blur(rf(130.0, 15.0, 210.0, 105.0), BlurLook::Pixelate, 2),
            line(p(10.0, 80.0), p(230.0, 80.0), BLUE, 6.0),
        ],
    );
    let f = flat(&r, &base, &d);
    let red = [0, 0, 255, 255];
    let blue = [BLUE.b, BLUE.g, BLUE.r, 255];
    for x in [20, 70, 170, 220] {
        let under = (30..110).contains(&x) || (130..210).contains(&x);
        assert_eq!(f.pixel(x, 40) == Some(red), !under, "red at {x}");
        assert_eq!(f.pixel(x, 80), Some(blue), "blue at {x}");
    }
    assert_picture("blur-order", &f);
}

#[test]
fn pixelate_blocks_scale_with_the_view() {
    // At 200 % (the editor zoomed in) a block is twice as many target pixels: sizes are
    // picture pixels.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 60, h: 60 };
    let base = varied(size);
    let image = r.image(&base).unwrap();
    let d = doc(
        size,
        vec![blur(rf(0.0, 0.0, 54.0, 54.0), BlurLook::Pixelate, 1)],
    );
    let view = ViewTransform {
        scale: 2.0,
        offset: p(0.0, 0.0),
    };
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    let shown = paint_offscreen(&r, Size { w: 120, h: 120 }, |pt| {
        pt.scaled(2.0, 0.0, 0.0, |pt| {
            pt.bitmap(&image, rect(0, 0, 60, 60), rf(0.0, 0.0, 60.0, 60.0));
        });
        paint_document(pt, Some(&backing), &d, None, None, view);
    });
    let flat = flat(&r, &base, &d);
    for y in 0..108 {
        for x in 0..108 {
            assert_eq!(shown.pixel(x, y), flat.pixel(x / 2, y / 2), "at {x},{y}");
        }
    }
}

/// Small pixelated boxes in a small picture show zoomed out what is saved. The first one was
/// black with the picture scaled by the high-quality filter just before.
#[test]
fn small_pixelations_zoomed_out_show_what_is_saved() {
    let size = Size { w: 420, h: 300 };
    let base = varied(size);
    let boxes = [rf(90.0, 50.0, 160.0, 110.0), rf(180.0, 130.0, 300.0, 230.0)];
    let pixelated = boxes.map(|b| blur(b, BlurLook::Pixelate, 6));
    let n = pixel_block(6) as f32;
    let mark = line(p(100.0, 60.0), p(240.0, 180.0), RED, 6.0);
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        let image = r.image(&base).unwrap();
        let backing = Backing {
            image: &image,
            origin: Point { x: 0, y: 0 },
        };
        for marked in [false, true] {
            let mark = marked.then(|| mark.clone());
            let d = doc(size, mark.into_iter().chain(pixelated.clone()).collect());
            let saved = flat(&r, &base, &d);
            for scale in [0.33, 0.5, 0.67, 0.75] {
                let view = ViewTransform {
                    scale,
                    offset: p(0.0, 0.0),
                };
                let target = Size {
                    w: (420.0 * scale) as u32,
                    h: (300.0 * scale) as u32,
                };
                let shown = paint_offscreen(&r, target, |pt| {
                    let to = rf(0.0, 0.0, 420.0 * scale, 300.0 * scale);
                    pt.bitmap(&image, rect(0, 0, 420, 300), to);
                    paint_document(pt, Some(&backing), &d, None, None, view);
                });
                for b in &boxes {
                    let middles = |from: f32, to: f32| {
                        let blocks = ((to - from) / n) as u32;
                        (0..blocks).map(move |i| from + (i as f32 + 0.5) * n)
                    };
                    for y in middles(b.top, b.bottom) {
                        for x in middles(b.left, b.right) {
                            let is = shown.pixel((x * scale) as u32, (y * scale) as u32);
                            let want = saved.pixel(x as u32, y as u32);
                            assert!(
                                close(is.unwrap(), want.unwrap(), 1),
                                "{backend:?}, marked {marked}, {scale}: {is:?} at {x},{y}, not {want:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_blur_with_nothing_changed_under_it_is_not_made_again() {
    // The result is kept between frames by what makes it (the
    // blur, the objects before it, the picture); a stroke drawn in front changes none of
    // them, a zoom only how it is drawn.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 120, h: 120 };
    let image = r.image(&varied(size)).unwrap();
    let mut d = doc(
        size,
        vec![blur(rf(10.0, 10.0, 90.0, 90.0), BlurLook::Blur, 5)],
    );
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    let mut t = r.offscreen(size).unwrap();
    let paint = |t: &mut snip_render::Target, d: &Document, scale: f32| {
        let mut pt = t.begin().unwrap();
        let view = ViewTransform {
            scale,
            offset: p(0.0, 0.0),
        };
        paint_document(&mut pt, Some(&backing), d, None, None, view);
        pt.finish().unwrap();
    };
    paint(&mut t, &d, 1.0);
    paint(&mut t, &d, 1.0);
    d.add(line(p(5.0, 100.0), p(115.0, 100.0), RED, 4.0));
    paint(&mut t, &d, 1.0);
    paint(&mut t, &d, 2.0);
    assert_eq!(t.blurs_made(), 1);
}

/// A drawing with many blurs repainted whole (a zoom, a scroll, an undo) makes none of them
/// again: each is kept, not only the last few painted. Counted, not timed: with four kept,
/// 50 blurs were all made again on each such frame (about 5 ms at 4K, 200 ms when a stroke
/// was repainted whole across them).
#[test]
fn a_drawing_with_many_blurs_repaints_from_the_blurs_kept() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 400, h: 300 };
    let image = r.image(&varied(size)).unwrap();
    let blurs: Vec<Object> = (0..12)
        .map(|i| {
            let (x, y) = ((i % 4) as f32 * 95.0 + 5.0, (i / 4) as f32 * 95.0 + 5.0);
            let look = if i % 2 == 0 {
                BlurLook::Blur
            } else {
                BlurLook::Pixelate
            };
            blur(rf(x, y, x + 80.0, y + 80.0), look, 4)
        })
        .collect();
    let d = doc(size, blurs);
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    let mut t = r.offscreen(size).unwrap();
    for scale in [1.0, 1.0, 0.75, 0.5] {
        let mut pt = t.begin().unwrap();
        let view = ViewTransform {
            scale,
            offset: p(0.0, 0.0),
        };
        paint_document(&mut pt, Some(&backing), &d, None, None, view);
        pt.finish().unwrap();
        assert_eq!(t.blurs_made(), 12, "made again at {scale}");
    }
}

/// Bitmaps left from dragging a large blur don't end up under small finished ones, where a
/// few of them filled the room for kept results: every frame then made all blurs again.
#[test]
fn small_blurs_stay_kept_after_a_large_one_was_dragged() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 3840, h: 2160 };
    let image = r.image(&Bitmap::new(size)).unwrap();
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    // A 1/8-scale target still shows all 3840x2160 picture pixels, so the large dragged
    // blurs allocate full-4K scratch bitmaps while rasterizing 64x fewer target pixels.
    let mut t = r.offscreen(Size { w: 480, h: 270 }).unwrap();
    let view = ViewTransform {
        scale: 0.125,
        offset: p(0.0, 0.0),
    };
    let mut paint = |d: &Document, dragged: Option<&Object>| {
        let mut pt = t.begin().unwrap();
        paint_document(&mut pt, Some(&backing), d, dragged, None, view);
        pt.finish().unwrap();
        t.blurs_made()
    };
    let mark = line(p(100.0, 100.0), p(3700.0, 2000.0), RED, 9.0);
    for look in [BlurLook::Blur, BlurLook::Pixelate] {
        let large = blur(rf(20.0, 20.0, 3820.0, 2140.0), look, 10);
        paint(&doc(size, vec![mark.clone()]), Some(&large));
    }
    let small = (0..12).map(|i| {
        let x = i as f32 * 300.0 + 20.0;
        let look = if i % 2 == 0 {
            BlurLook::Blur
        } else {
            BlurLook::Pixelate
        };
        blur(rf(x, 200.0, x + 160.0, 290.0), look, 4)
    });
    let d = doc(size, small.collect());
    let made = paint(&d, None);
    assert_eq!(paint(&d, None), made, "made again");
}

#[test]
fn each_blur_depends_on_objects_through_its_own_position() {
    let renderer = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 120, h: 120 };
    let mut target = renderer.offscreen(size).unwrap();
    let mut d = Document::new(size);
    let area = rf(10.0, 10.0, 90.0, 90.0);
    d.add(blur(area, BlurLook::Blur, 3));
    let middle = d.add(line(p(15.0, 20.0), p(80.0, 20.0), RED, 4.0));
    d.add(blur(area, BlurLook::Pixelate, 3));
    let mut draw = |doc: &Document| {
        let mut pt = target.begin().unwrap();
        paint_document(&mut pt, None, doc, None, None, ViewTransform::IDENTITY);
        pt.finish().unwrap();
        target.blurs_made()
    };
    assert_eq!(draw(&d), 2);
    assert_eq!(draw(&d), 2);
    assert!(d.replace(middle, line(p(15.0, 45.0), p(80.0, 45.0), RED, 4.0)));
    // Only the second blur reads the moved line: it alone is made again, the first is kept.
    assert_eq!(draw(&d), 3);
    assert!(d.undo());
    // Undone, the line is back where the second blur's kept picture saw it.
    assert_eq!(draw(&d), 3);
}

#[test]
fn a_blur_dragged_larger_makes_few_scratch_bitmaps() {
    // A bitmap larger than every kept one is made half as large
    // again. A blur dragged from 100 to 2800 pixels in 300-pixel moves outgrows a 256-pixel
    // step on every frame: in 256-pixel steps alone its scratch bitmaps number 20; growing
    // makes 13, as the larger frames fit in what the earlier ones made. Few frames, as each
    // pixelates on the software renderer; smaller moves (under a step) would not tell the two
    // apart.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 2900, h: 2900 };
    let image = r.image(&Bitmap::new(size)).unwrap();
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    let d = Document::new(size);
    // A 1/10-scale target still shows all 2900x2900 picture pixels so every scratch bitmap
    // grows through the exact same picture-pixel sizes.
    let mut t = r.offscreen(Size { w: 290, h: 290 }).unwrap();
    let view = ViewTransform {
        scale: 0.1,
        offset: p(0.0, 0.0),
    };
    for side in (100..=2800).step_by(300) {
        // Being drawn: no stamp, nothing kept from frame to frame but the bitmaps.
        let b = blur(
            rf(10.0, 10.0, side as f32, side as f32),
            BlurLook::Pixelate,
            3,
        );
        let mut pt = t.begin().unwrap();
        paint_document(&mut pt, Some(&backing), &d, Some(&b), None, view);
        pt.finish().unwrap();
    }
    let made = t.scratch_made();
    assert!(made <= 14, "{made} scratch bitmaps made");
}

#[test]
fn trim_drops_the_scratch_bitmaps_and_the_ink() {
    // A hidden overlay or a closed editor gives its video memory back: after a blur and a
    // pen stroke, trim leaves no scratch bitmap and no ink tessellation kept.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 120, h: 120 };
    let image = r.image(&varied(size)).unwrap();
    let mut d = doc(
        size,
        vec![blur(rf(10.0, 10.0, 90.0, 90.0), BlurLook::Blur, 5)],
    );
    d.add(Object::Stroke(snip_draw::Stroke {
        points: vec![p(5.0, 100.0), p(60.0, 110.0), p(115.0, 100.0)].into(),
        color: RED,
        width: 4.0,
        highlighter: false,
    }));
    let mut t = r.offscreen(size).unwrap();
    let mut pt = t.begin().unwrap();
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    let view = ViewTransform {
        scale: 1.0,
        offset: p(0.0, 0.0),
    };
    paint_document(&mut pt, Some(&backing), &d, None, None, view);
    pt.finish().unwrap();
    let (scratch, ink) = t.kept();
    assert!(
        scratch > 0 && ink > 0,
        "painting keeps both: {scratch}, {ink}"
    );
    t.trim();
    assert_eq!(t.kept(), (0, 0));
    // The next frame makes again what it needs.
    let mut pt = t.begin().unwrap();
    paint_document(&mut pt, Some(&backing), &d, None, None, view);
    pt.finish().unwrap();
}

// The overlay: the drawing in the marks layer over the frozen picture.

const W: u32 = 400;
const H: u32 = 300;
const MONITOR: Rect = Rect {
    left: 0,
    top: 0,
    right: W as i32,
    bottom: H as i32,
};

fn drawing() -> Document {
    doc(
        Size { w: W, h: H },
        vec![
            line(p(60.0, 120.0), p(340.0, 160.0), RED, 8.0),
            blur(rf(80.0, 80.0, 200.0, 220.0), BlurLook::Blur, 6),
            blur(rf(170.0, 100.0, 300.0, 200.0), BlurLook::Pixelate, 3),
            line(p(60.0, 200.0), p(340.0, 120.0), BLUE, 5.0),
        ],
    )
}

/// The marks layer composed over the picture, as the desktop compositor shows it.
fn compose(marks: &Bitmap, picture: &Bitmap) -> Bitmap {
    let mut out = picture.clone();
    for (o, m) in out
        .bgra
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(marks.bgra.as_chunks::<4>().0)
    {
        let keep = 255 - u32::from(m[3]);
        for c in 0..4 {
            o[c] = (u32::from(m[c]) + (u32::from(o[c]) * keep + 127) / 255).min(255) as u8;
        }
    }
    out
}

/// Paint a complete underlay or repaint a dirty part on the target chosen by the test.
fn underlay(
    r: &Renderer,
    picture: &Bitmap,
    bounds: Rect,
) -> impl Fn(&mut Target, &Document, Option<Rect>) {
    let image = r.image(picture).unwrap();
    let backdrop = Backdrop::new(0.6);
    let m = monitor(MONITOR, 100);
    let bar = capture_bar(&m, Mode::Rectangle, true, false, false, false);
    let mut selection = Selection::new(
        Mode::Rectangle,
        Layout::new(vec![m]).unwrap(),
        Vec::new(),
        10,
    );
    let from = Point {
        x: bounds.left,
        y: bounds.top,
    };
    let to = Point {
        x: bounds.right,
        y: bounds.bottom,
    };
    for e in [Pointer::Down(from), Pointer::Move(to), Pointer::Up(to)] {
        selection.on_pointer(e);
    }
    move |target: &mut Target, d: &Document, part: Option<Rect>| {
        let view = OverlayView {
            selection: &selection,
            bar: &bar,
            strip: None,
            focus: None,
            monitor: MONITOR,
            dim: 0.6,
            size_label: None,
            dark: true,
            accent: [0xd4, 0x78, 0x00, 0xff],
            motion: Motion::settled(),
            backdrop: &backdrop,
            transparency: false,
            exiting: false,
            markup: MarkupView {
                drawing: Some(DrawingView {
                    caption_frame: None,
                    doc: d,
                    in_progress: None,
                    hidden: None,
                    selected: None,
                    handle_scale: 1.0,
                    revision: 1,
                    dirty: part.as_ref().map(std::slice::from_ref),
                }),
                ..Default::default()
            },
        };
        let mut pt = target.begin().unwrap();
        if let Some(rect) = part {
            paint_underlay_parts(&mut pt, &image, &view, &[rect]);
        } else {
            paint_underlay(&mut pt, &image, &view);
        }
        pt.finish().unwrap();
    }
}

#[test]
fn screen_equals_flatten() {
    let r = Renderer::new(Backend::Software).unwrap();
    let picture = varied(Size { w: W, h: H });
    let out = rect(40, 60, 360, 260);
    let paint = underlay(&r, &picture, out);
    let d = drawing();
    let mut t = r.offscreen(picture.size).unwrap();
    paint(&mut t, &d, None);
    let screen = compose(&t.read_back().unwrap(), &picture);
    let f = flatten(&r, &picture, &d, Point { x: 0, y: 0 }, &Region::Rect(out)).unwrap();
    let mut compared = 0;
    for y in out.top..out.bottom {
        for x in out.left..out.right {
            compared += 1;
            let s = screen.pixel(x as u32, y as u32).unwrap();
            let c = f
                .pixel((x - out.left) as u32, (y - out.top) as u32)
                .unwrap();
            // Premultiplied 8-bit layer composition over the picture can round by up to 2/255
            // at feathered blur edges compared with direct float-precision `flatten`.
            assert!(close(s, c, 2), "at {x},{y}: screen {s:?}, copy {c:?}");
        }
    }
    assert_eq!(compared, 320 * 200, "{compared}");
}

#[test]
fn a_part_repainted_over_blurs_matches_the_whole() {
    // A frame painted part by part (a stroke added across both blurs) comes out as the
    // frame painted whole.
    let r = Renderer::new(Backend::Software).unwrap();
    let picture = varied(Size { w: W, h: H });
    let paint = underlay(&r, &picture, rect(40, 60, 360, 260));
    let before = drawing();
    let mut after = before.clone();
    after.add(line(p(150.0, 150.0), p(250.0, 150.0), BLUE, 4.0));
    let part = rect(146, 146, 254, 154);
    let mut t = r.offscreen(picture.size).unwrap();
    paint(&mut t, &before, None);
    paint(&mut t, &after, Some(part));
    let partial = t.read_back().unwrap();
    let mut fresh = r.offscreen(picture.size).unwrap();
    paint(&mut fresh, &after, None);
    let whole = fresh.read_back().unwrap();
    for y in 0..H {
        for x in 0..W {
            let (a, b) = (partial.pixel(x, y).unwrap(), whole.pixel(x, y).unwrap());
            assert!(close(a, b, 1), "at {x},{y}: part {a:?}, whole {b:?}");
        }
    }
}

#[test]
fn large_pixelate_averages_blocks_and_matches_partial_repaint() {
    // Exercises the two-pass strip-decimated pixelate path (rect area > 16_384 px) across
    // odd, even and maximum block sides with cut right/bottom edges, partial dirty-tile
    // repaints, and `trim()` releasing the intermediate bitmap.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: W, h: H };
    let base = varied(size);
    let area = rect(23, 17, 348, 262);
    for strength in [1u8, 3, 10] {
        let f = flat(&r, &base, &pixelation(size, area, strength));
        for (bx, by, x1, y1) in blocks(area, pixel_block(strength)) {
            let want = mean(&base, bx, by, x1, y1);
            let first = f.pixel(bx, by).unwrap();
            assert!(
                close(first, want, 1),
                "strength {strength} block {bx},{by}: got {first:?}, mean {want:?}"
            );
            for y in [by, y1 - 1] {
                for x in [bx, x1 - 1] {
                    assert_eq!(
                        f.pixel(x, y),
                        Some(first),
                        "strength {strength} uniform block {bx},{by} at {x},{y}"
                    );
                }
            }
        }
    }

    // Cached partial repaint over a large pixelate box matches a full paint, and trim
    // releases the 16-bit float intermediate bitmap too.
    let paint = underlay(&r, &base, rect(10, 10, 390, 290));
    let before = pixelation(size, area, 4);
    let mut after = before.clone();
    after.add(line(p(100.0, 120.0), p(280.0, 120.0), BLUE, 4.0));
    let part = rect(96, 116, 284, 124);
    let mut t = r.offscreen(size).unwrap();
    paint(&mut t, &before, None);
    assert!(t.kept().0 > 0);
    paint(&mut t, &after, Some(part));
    let partial = t.read_back().unwrap();
    t.trim();
    assert_eq!(t.kept(), (0, 0));

    let mut fresh = r.offscreen(size).unwrap();
    paint(&mut fresh, &after, None);
    let whole = fresh.read_back().unwrap();
    for y in 0..H {
        for x in 0..W {
            assert_eq!(
                partial.pixel(x, y),
                whole.pixel(x, y),
                "large pixelate partial vs whole at {x},{y}"
            );
        }
    }
}

#[test]
fn large_pixelate_tiled_repaint_from_blank_recomputes_and_matches_flatten() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: W, h: H };
    let base = varied(size);
    let paint = underlay(&r, &base, rect(10, 10, 390, 290));

    // Record empty underlay so we only compare pixels belonging to the blur itself.
    let mut chrome_target = r.offscreen(size).unwrap();
    paint(&mut chrome_target, &Document::new(size), None);
    let chrome = chrome_target.read_back().unwrap();

    let (x0, y0, bw, bh) = (29i32, 21i32, 325i32, 245i32); // area = 79,625 > 16,384
    for strength in [1u8, 4, 10] {
        let d = pixelation(size, rect(x0, y0, x0 + bw, y0 + bh), strength);
        let expected = flat(&r, &base, &d);

        // Start from a fresh blank target so nothing is served from a full-frame blur cache.
        let mut target = r.offscreen(size).unwrap();
        let mut pt = target.begin().unwrap();
        pt.clear([0, 0, 0, 0]);
        pt.finish().unwrap();

        let mut tiles = 0usize;
        for left in (x0..x0 + bw).step_by(43) {
            for top in (y0..y0 + bh).step_by(37) {
                let part = Rect {
                    left,
                    top,
                    right: (left + 43).min(x0 + bw),
                    bottom: (top + 37).min(y0 + bh),
                };
                paint(&mut target, &d, Some(part));
                tiles += 1;
            }
        }
        assert_eq!(
            target.blurs_made(),
            tiles,
            "strength {strength}: expected every dirty tile to recompute the pixelate effect"
        );
        let partial = compose(&target.read_back().unwrap(), &base);
        for y in y0..y0 + bh {
            for x in x0..x0 + bw {
                let idx = ((y * W as i32 + x) * 4) as usize;
                if chrome.bgra[idx + 3] != 0 {
                    continue;
                }
                let got = partial.pixel(x as u32, y as u32).unwrap();
                let want = expected.pixel(x as u32, y as u32).unwrap();
                assert!(
                    close(got, want, 1),
                    "strength {strength} tiled vs flatten at ({x},{y}): got {got:?}, want {want:?}"
                );
            }
        }
    }
}

/// Text in four sizes, dark on light or light on dark: made up, for the blur pictures.
fn text_picture(dark: bool) -> (Bitmap, Vec<Object>) {
    let size = Size { w: 560, h: 220 };
    let (paper, ink) = if dark {
        (
            [0x1e, 0x1e, 0x1e, 255],
            Color {
                r: 0xe8,
                g: 0xe8,
                b: 0xe8,
                a: 255,
            },
        )
    } else {
        (
            [255, 255, 255, 255],
            Color {
                r: 0x1a,
                g: 0x1a,
                b: 0x1a,
                a: 255,
            },
        )
    };
    let mut base = Bitmap::new(size);
    for px in base.bgra.as_chunks_mut::<4>().0 {
        *px = paper;
    }
    let lines = [
        (11u16, "Account 4821 7730 0192  Sort 60-14-07  Ref QX-58213"),
        (14, "Invoice 2026-1188   Total due 1,375.90   Paid 0.00"),
        (18, "jane.doe@example.com   +1 555 0142 3861"),
        (26, "PIN 739205   Code 41 86 27"),
    ];
    let mut y = 14.0;
    let objects = lines
        .iter()
        .map(|&(px, text)| {
            let o = Object::Text(snip_draw::TextBox {
                rect: rf(16.0, y, 548.0, y + f32::from(px) * 1.6),
                text: text.into(),
                style: snip_draw::LetterStyle {
                    size: px,
                    color: ink,
                    ..Default::default()
                },
                plain: true,
                ..Default::default()
            });
            y += f32::from(px) * 1.6 + 16.0;
            o
        })
        .collect();
    (base, objects)
}

#[test]
#[ignore = "pictures: writes both looks at strengths 1, 3, 6 and 10 to SNIP_BLUR_PICTURES"]
fn blur_pictures() {
    let Some(dir) = std::env::var_os("SNIP_BLUR_PICTURES") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let r = Renderer::new(Backend::Software).unwrap();
    for dark in [false, true] {
        let (base, text) = text_picture(dark);
        for strength in [1u8, 3, 6, 10] {
            // The box covers the text but its right end, so the sharp text and the band show.
            for (look, name) in [(BlurLook::Blur, "blur"), (BlurLook::Pixelate, "pixelate")] {
                let mut objects = text.clone();
                objects.push(blur(rf(10.0, 8.0, 430.0, 212.0), look, strength));
                let f = flat(&r, &base, &doc(base.size, objects));
                let theme = if dark { "dark" } else { "light" };
                let file = format!("{name}-{theme}-{strength:02}.png");
                snip_render::write_picture(&dir.join(file), &f).unwrap();
            }
        }
    }
}

/// A blur that the picture's edge or the view cuts off hides as much in the last line seen as
/// inside it, however the picture is zoomed.
#[test]
fn a_blur_cut_off_hides_up_to_its_last_line_at_any_zoom() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 640, h: 401 };
    let mut picture = Bitmap::new(size);
    for (i, px) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % size.w, i as u32 / size.w);
        let v = if (x / 8 + y / 8) % 2 == 0 { 255 } else { 0 };
        *px = [v, v, v, 255];
    }
    let image = r.image(&picture).unwrap();
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    let target = Size { w: 600, h: 420 };
    let d = doc(
        size,
        vec![blur(rf(-50.0, -50.0, 700.0, 500.0), BlurLook::Blur, 10)],
    );
    let mut shows = Vec::new();
    for (scale, x, y) in [
        (1.0, 20.0, 10.0),
        (0.5, 20.0, 10.0),
        (0.73, 20.4, 10.7),
        (0.9, 11.0, 9.0),
        (1.3, -300.3, -180.6),
        (2.0, -400.0, -200.0),
    ] {
        let at = rf(x, y, x + size.w as f32 * scale, y + size.h as f32 * scale);
        let mut t = r.offscreen(target).unwrap();
        let mut pt = t.begin().unwrap();
        pt.clear([255; 4]);
        pt.clip(at, |pt| {
            pt.bitmap(&image, rect(0, 0, 640, 401), at);
            let view = ViewTransform {
                scale,
                offset: p(x, y),
            };
            paint_document(pt, Some(&backing), &d, None, None, view);
        });
        pt.finish().unwrap();
        let b = t.read_back().unwrap();
        // The pixels whose middles the picture covers.
        let ends = |a: f32, b: f32, most: u32| {
            let first = (a.max(0.0) - 0.5).ceil() as u32;
            (first, (b.min(most as f32) - 0.5).ceil() as u32 - 1)
        };
        let (left, right) = ends(at.left, at.right, target.w);
        let (top, bottom) = ends(at.top, at.bottom, target.h);
        let spread = |line: &mut dyn Iterator<Item = (u32, u32)>| {
            let v: Vec<u8> = line.map(|(x, y)| b.pixel(x, y).unwrap()[1]).collect();
            v.iter().max().unwrap() - v.iter().min().unwrap()
        };
        for (side, y) in [("top", top), ("bottom", bottom)] {
            let n = spread(&mut (left + 30..right - 30).map(|x| (x, y)));
            if n > 8 {
                shows.push(format!("{side} at {scale}: {n}"));
            }
        }
        for (side, x) in [("left", left), ("right", right)] {
            let n = spread(&mut (top + 30..bottom - 30).map(|y| (x, y)));
            if n > 8 {
                shows.push(format!("{side} at {scale}: {n}"));
            }
        }
    }
    assert!(shows.is_empty(), "the picture shows through: {shows:?}");
}
