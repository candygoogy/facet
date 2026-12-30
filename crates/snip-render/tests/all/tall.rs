//! Pictures longer than one bitmap of the graphics card (16,384 pixels a side), held in
//! tiles: drawn and flattened as the same picture in one bitmap gives. Off-screen, on the
//! software backend, over made-up pictures.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use crate::common::{paint_offscreen, rect};
use snip_draw::{Blur, BlurLook, Color, Document, Object, Shape, ShapeKind};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use snip_render::{Backend, Painter, Renderer, flatten, flatten_image, start_flatten_image};

/// Where the first two tiles of a long side meet: the second holds from 4096 (on the 1024
/// grid of the high-quality filter's pre-scaling) and owns from 64 further on.
const CUT: u32 = 4160;

/// Where the picture of a few rows round [`CUT`] starts: on the same grid, so the
/// high-quality filter's pre-scaling counts its blocks as the whole picture's do.
const NEAR: i32 = 3072;

/// A picture `long` pixels down (or across, `across`) and 64 the other way, each row (or
/// column) its own colour; with `smooth`, a grey rising and falling 2 levels a row instead.
fn painted(long: u32, across: bool, smooth: bool) -> Bitmap {
    let size = if across {
        Size { w: long, h: 64 }
    } else {
        Size { w: 64, h: long }
    };
    let mut b = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let k = if across { x } else { y };
            let at = ((y * size.w + x) * 4) as usize;
            if smooth {
                let v = k % 256;
                let v = if v < 128 { 2 * v } else { 2 * (255 - v) } as u8;
                b.bgra[at..at + 4].copy_from_slice(&[v, v, v, 255]);
                continue;
            }
            b.bgra[at..at + 4].copy_from_slice(&[
                (k * 7 % 256) as u8,
                (k * 13 % 256) as u8,
                (k / 256 * 29 % 256) as u8,
                255,
            ]);
        }
    }
    b
}

/// [`painted`], each row (or column) its own colour.
fn striped(long: u32, across: bool) -> Bitmap {
    painted(long, across, false)
}

/// The part `r` of `b`, as a picture of its own.
fn part(b: &Bitmap, r: Rect) -> Bitmap {
    b.crop(r).unwrap()
}

/// The largest difference of any channel between `a` and `b`, and where.
fn worst(a: &Bitmap, b: &Bitmap) -> (u8, usize) {
    assert_eq!(a.size, b.size);
    a.bgra
        .iter()
        .zip(&b.bgra)
        .enumerate()
        .map(|(i, (x, y))| (x.abs_diff(*y), i / 4))
        .max()
        .unwrap()
}

/// Where the drawing starts along the long side: a part of a pixel at which no zoom tested
/// puts a sample on a row's edge or a grey halfway between two levels, where noise decides.
const START: f32 = 3.22;

type Draw = fn(&mut Painter<'_>, &snip_render::Image, Rect, RectF);

/// Draws rows (or columns) `CUT - 200 .. CUT + 200` of a tiled image at `zoom`, placed at
/// a fraction of a pixel, and compares that single tiled render against one-bitmap renders
/// shifted by `0`, `-1`, and `+1` rows so the tiled side is rendered once per zoom.
fn compare_tile_edge(
    a: &Bitmap,
    b: &Bitmap,
    across: bool,
    smooth: bool,
    zoom: f32,
    from: i32,
) -> (u8, usize, f32) {
    // No row lost or blended into the clear background: the drawing covers what it did.
    let (diff, at) = worst(a, b);
    // The mean difference over some rows, whatever the filter does to single pixels.
    let mean = |from_row: i32, to_row: i32| {
        let on = |row: i32| START + (row - from) as f32 * zoom;
        let (first, last) = (on(from_row).ceil() as u32, on(to_row).floor() as u32);
        let mut sum = 0i64;
        let mut n = 0i64;
        // The pixels the 64 rows (or columns) fill, the other way.
        let sides = 1.5f32.ceil() as u32..(1.5 + 64.0 * zoom).floor() as u32;
        for k in first..last {
            for side in sides.clone() {
                let (x, y) = if across { (k, side) } else { (side, k) };
                if let (Some(pa), Some(pb)) = (a.pixel(x, y), b.pixel(x, y))
                    && pa[3] == 255
                {
                    sum += i64::from(pa[0]) - i64::from(pb[0]);
                    n += 1;
                }
            }
        }
        assert!(
            n > 0,
            "nothing measured at {zoom}, rows {from_row} to {to_row}"
        );
        sum as f32 / n as f32
    };
    // The smooth grey rises 2 levels a row from 64 rows before the cut to 64 after it, and
    // falls as fast for 128 before and after those: a shift makes the one lighter and the
    // other darker, a filter's rounding both alike.
    let cut = CUT as i32;
    let rows = if smooth {
        let before = mean(cut - 60, cut) - mean(cut - 180, cut - 76);
        let after = mean(cut, cut + 60) - mean(cut + 76, cut + 180);
        before.abs().max(after.abs()) / 4.0
    } else {
        0.0
    };
    (diff, at, rows)
}

fn quality(p: &mut Painter<'_>, i: &snip_render::Image, s: Rect, d: RectF) {
    p.bitmap(i, s, d);
}

fn quick(p: &mut Painter<'_>, i: &snip_render::Image, s: Rect, d: RectF) {
    p.bitmap_quick(i, s, d);
}

/// Each way of drawing at each zoom, compared with one bitmap of the same rows. Stripes
/// (every row its own colour) show any row lost, doubled, shifted or blended with the clear
/// background; but Direct2D's high-quality filter at a zoom other than 100 % divided by a
/// power of two gives other pixels for the same rows from two plain bitmaps laid out
/// otherwise (up to 32 levels apart on such stripes), so there it is checked on a smooth
/// grey (2 levels a row), where its filter's own differences stay within those 2 levels, and
/// the rows' place is checked on its own: a shift of one row must not pass, on either side of
/// the cut.
fn tile_edge_checks(across: bool) {
    let r = Renderer::new(Backend::Software).unwrap();
    let (from, to) = (CUT as i32 - 200, CUT as i32 + 200);
    let along = |a: i32, b: i32| {
        if across {
            rect(a, 0, b, 64)
        } else {
            rect(0, a, 64, b)
        }
    };
    let src = along(from, to);
    let small_rect = along(NEAR, to + 40);
    let pair = |smooth: bool| {
        let long = painted(20_000, across, smooth);
        let tiled = r.image(&long).unwrap();
        assert!(tiled.is_tiled());
        let small = r.image(&part(&long, small_rect)).unwrap();
        assert!(!small.is_tiled());
        (tiled, small)
    };
    let striped_pair = pair(false);
    let smooth_pair = pair(true);
    let cases: [(&str, Draw, bool, &[f32]); 3] = [
        (
            "quick",
            quick,
            false,
            &[1.0, 0.5, 1.0 / 3.0, 0.33, 0.1, 1.25, 1.5, 2.5],
        ),
        ("quality", quality, false, &[1.0, 0.5, 0.25, 1.5, 2.0]),
        ("quality", quality, true, &[1.0 / 3.0, 0.33, 0.1, 0.75]),
    ];
    for (name, draw, smooth, zooms) in cases {
        let (tiled, small) = if smooth { &smooth_pair } else { &striped_pair };
        for &zoom in zooms {
            let n = (to - from) as f32 * zoom;
            let (dest, size) = if across {
                (
                    RectF {
                        left: START,
                        top: 1.5,
                        right: START + n,
                        bottom: 1.5 + 64.0 * zoom,
                    },
                    Size {
                        w: n as u32 + 8,
                        h: (64.0 * zoom) as u32 + 4,
                    },
                )
            } else {
                (
                    RectF {
                        left: 1.5,
                        top: START,
                        right: 1.5 + 64.0 * zoom,
                        bottom: START + n,
                    },
                    Size {
                        w: (64.0 * zoom) as u32 + 4,
                        h: n as u32 + 8,
                    },
                )
            };
            let mut target = r.offscreen(size).unwrap();
            let mut draw_one = |img: &snip_render::Image, s: Rect| {
                let mut p = target.begin().unwrap();
                p.clear([0, 0, 0, 0]);
                draw(&mut p, img, s, dest);
                p.finish().unwrap();
                target.read_back().unwrap()
            };
            let a = draw_one(tiled, src);
            let same =
                |(diff, _, rows): (u8, usize, f32)| diff <= 1 + u8::from(smooth) && rows < 0.5;
            for shift in [0, -1, 1] {
                let small_src = src.translate(
                    if across { shift - small_rect.left } else { 0 },
                    if across { 0 } else { shift - small_rect.top },
                );
                let b = draw_one(small, small_src);
                let got = compare_tile_edge(&a, &b, across, smooth, zoom, from);
                let dir = if across { "wide" } else { "tall" };
                if shift == 0 {
                    assert!(
                        same(got),
                        "{dir} {name} at {zoom} (smooth {smooth}): difference, pixel, rows off {got:?}"
                    );
                } else {
                    assert!(
                        !same(got),
                        "{dir} {name} at {zoom} (smooth {smooth}): shifted by {shift} passes, {got:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn tiled_picture_draws_across_its_tile_edge_as_one_bitmap_does() {
    for across in [false, true] {
        tile_edge_checks(across);
    }
}

#[test]
fn a_tall_picture_shared_makes_only_the_tiles_drawn() {
    let r = Renderer::new(Backend::Software).unwrap();
    let long = Arc::new(striped(40_000, false));
    let image = r.image_of(&long).unwrap();
    assert_eq!(image.tiles_made(), 0);
    let top = rect(0, 0, 64, 300);
    let shown = paint_offscreen(&r, Size { w: 64, h: 300 }, |p| {
        p.bitmap(&image, top, top.into());
    });
    assert_eq!(image.tiles_made(), 1, "only the first tile shows");
    assert_eq!(shown, part(&long, top));
    // The last rows: from the last tile, made now.
    let last = rect(0, 39_700, 64, 40_000);
    let shown = paint_offscreen(&r, Size { w: 64, h: 300 }, |p| {
        p.bitmap(&image, last, rect(0, 0, 64, 300).into());
    });
    assert_eq!(image.tiles_made(), 2);
    assert_eq!(shown, part(&long, last));
}

/// A tile made on another thread has exactly the same origin, overlap, colours and
/// alpha as one made by the painting. Check the first frame across the cut, including
/// the three ways of covering the picture, with the wheel moving and at rest.
#[test]
fn preparing_a_tile_keeps_every_pixel_of_the_first_frame() {
    use snip_draw::Redaction;
    use snip_render::{Backing, Image, ViewTransform, paint_document};

    let long = Arc::new(striped(20_000, false));
    let cut = CUT as f32;
    let mut doc = Document::new(long.size);
    doc.add(blur(BlurLook::Blur, 3, 0., cut - 35., 20., cut + 35.));
    doc.add(blur(BlurLook::Pixelate, 4, 20., cut - 40., 42., cut + 40.));
    doc.add(Object::Redaction(Redaction {
        rect: rect(42, CUT as i32 - 40, 64, CUT as i32 + 40).into(),
    }));
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        let plain = r.image(&long).unwrap();
        for draw in [quick as Draw, quality] {
            for scale in [0.1, 0.75, 1.5] {
                let view = ViewTransform {
                    scale,
                    offset: PointF {
                        x: 1.5,
                        y: 100.25 - cut * scale,
                    },
                };
                let paint = |image: &Image| {
                    paint_offscreen(&r, Size { w: 100, h: 200 }, |p| {
                        p.clear([0; 4]);
                        let src = rect(0, 0, 64, 20_000);
                        let dest = RectF {
                            left: view.offset.x,
                            top: view.offset.y,
                            right: view.offset.x + 64. * scale,
                            bottom: view.offset.y + 20_000. * scale,
                        };
                        draw(p, image, src, dest);
                        let backing = Backing {
                            image,
                            origin: Point { x: 0, y: 0 },
                        };
                        paint_document(p, Some(&backing), &doc, None, None, view);
                    })
                };
                let shared = r.image_of(&long).unwrap();
                shared.prepare_row(CUT);
                let actual = paint(&shared);
                assert_eq!(shared.tiles_made(), 2);
                assert_eq!(
                    worst(&actual, &paint(&plain)).0,
                    0,
                    "{backend:?} at {scale}"
                );
            }
        }
    }
}

const RED: Color = Color {
    r: 255,
    g: 0,
    b: 0,
    a: 255,
};

fn blur(look: BlurLook, strength: u8, left: f32, top: f32, right: f32, bottom: f32) -> Object {
    Object::Blur(Blur {
        rect: RectF {
            left,
            top,
            right,
            bottom,
        },
        look,
        strength,
    })
}

/// Edges between the bands a flattening of the long picture is painted in.
const BAND_EDGES: [f32; 2] = [12_288.0, 16_384.0];

/// An edge between tiles between those: the tile holding from 12,288 owns from 64 on.
const TILE_EDGE: f32 = 12_352.0;

/// A blur across one edge between bands, a pixelation across the next, an arrow across a
/// tile edge and the second band edge, on a 64-pixel-wide picture; and, with `on_cut`, a
/// blur across the tile edge.
fn drawing_across_the_edges(size: Size, on_cut: bool) -> Document {
    let mut d = Document::new(size);
    let [first, second] = BAND_EDGES;
    d.add(blur(
        BlurLook::Blur,
        6,
        4.0,
        first - 37.5,
        30.0,
        first + 61.0,
    ));
    d.add(blur(
        BlurLook::Pixelate,
        3,
        30.0,
        second - 50.0,
        60.0,
        second + 45.0,
    ));
    if on_cut {
        d.add(blur(
            BlurLook::Blur,
            4,
            20.0,
            TILE_EDGE - 30.0,
            50.0,
            TILE_EDGE + 33.5,
        ));
    }
    d.add(Object::Shape(Shape {
        kind: ShapeKind::Arrow,
        a: PointF {
            x: 6.0,
            y: TILE_EDGE - 90.0,
        },
        b: PointF {
            x: 58.0,
            y: second + 70.0,
        },
        outline: RED,
        width: 5.0,
        fill: None,
        angle: 0.0,
    }));
    d
}

/// The long picture with `doc` flattened whole (in bands, from tiles), and the same
/// drawing over only the rows round the band edges, placed where they are (one pass, small
/// enough for one target), both cut to the rows the small one has all the blurs' input for
/// (they read at most ~100 rows round them); the largest difference.
fn banded_against_one_pass(doc: &Document) -> (u8, usize) {
    let (banded, one) = banded_and_one_pass(doc);
    worst(&banded, &one)
}

/// The first row of the pictures of [`banded_and_one_pass`].
const FIRST_ROW: i32 = 12_288 - 250;

/// The two pictures [`banded_against_one_pass`] compares: in bands, and in one pass.
fn banded_and_one_pass(doc: &Document) -> (Bitmap, Bitmap) {
    let r = Renderer::new(Backend::Software).unwrap();
    let long = striped(20_000, false);
    let image = r.image(&long).unwrap();
    let whole = rect(0, 0, 64, 20_000);
    let flat = flatten_image(
        &r,
        &long,
        &image,
        doc,
        Point { x: 0, y: 0 },
        &Region::Rect(whole),
    )
    .unwrap();
    assert_eq!(flat.size, long.size);
    // Away from the drawing the picture is as it was.
    let plain = rect(0, 100, 64, 400);
    assert_eq!(part(&flat, plain), part(&long, plain));
    let near = rect(0, 12_288 - 400, 64, 16_384 + 400);
    let few = part(&long, near);
    let out = rect(0, FIRST_ROW, 64, near.bottom - 150);
    let at = Point { x: 0, y: near.top };
    let one = flatten(&r, &few, doc, at, &Region::Rect(out)).unwrap();
    (part(&flat, out), one)
}

#[test]
fn a_tall_picture_flattens_with_its_drawing_as_one_pass_over_the_same_rows_does() {
    let doc = drawing_across_the_edges(Size { w: 64, h: 20_000 }, false);
    let (banded, one) = banded_and_one_pass(&doc);
    // Inside the blur's and the pixelation's boxes, hidden the same to a level.
    let [first, second] = BAND_EDGES.map(|e| e as i32 - FIRST_ROW);
    for box_ in [
        rect(4, first - 37, 30, first + 61),
        rect(30, second - 50, 60, second + 45),
    ] {
        let (diff, at) = worst(&part(&banded, box_), &part(&one, box_));
        assert!(diff <= 1, "{diff} at pixel {at} inside a box");
    }
    // A few levels at the blurred box's feathered edge, whose opacity gradient Direct2D works
    // out a level or so otherwise at another place on the target (see
    // `flatten::tests::a_flattening_in_bands_gives_the_pixels_of_one_pass`): the further
    // the blur is from the picture there, the more it shows.
    let (diff, at) = worst(&banded, &one);
    assert!(diff <= 4, "{diff} at pixel {at}");
}

#[test]
fn a_blur_across_the_tile_edge_flattens_within_a_few_levels_of_one_pass() {
    // It reads a picture drawn for it from both tiles (Direct2D's blur gives a level or
    // so more or less from such a picture than from the picture's own bitmap: 2 at most
    // for one bitmap alone, measured), as the screen does.
    let doc = drawing_across_the_edges(Size { w: 64, h: 20_000 }, true);
    let (diff, at) = banded_against_one_pass(&doc);
    assert!(diff <= 4, "{diff} at pixel {at}");
}

/// The automatic copy of a picture larger than one target: painted and read back over
/// several turns, so no one call holds the window's thread for the whole picture, with the
/// pixels the flattening that waits gives.
#[test]
fn a_tall_picture_flattening_comes_over_several_turns_with_the_same_pixels() {
    let r = Renderer::new(Backend::Software).unwrap();
    let long = striped(20_000, false);
    let image = r.image(&long).unwrap();
    let doc = drawing_across_the_edges(long.size, false);
    let whole = Region::Rect(rect(0, 0, 64, 20_000));
    let at = Point { x: 0, y: 0 };
    let waited = flatten_image(&r, &long, &image, &doc, at, &whole).unwrap();
    let mut work = start_flatten_image(&r, &long, &image, &doc, at, &whole, None).unwrap();
    assert!(
        !work.is_ready(),
        "not made all at once on the calling thread"
    );
    let mut polls = 0;
    let got = loop {
        if let Some(b) = work.poll().unwrap() {
            break b;
        }
        polls += 1;
        assert!(polls < 100_000, "never came");
        std::thread::sleep(std::time::Duration::from_micros(200));
    };
    // 5 bands of 4096 rows: at least one turn for each band after the first.
    assert!(polls >= 4, "came in {polls} turns");
    assert!(
        got == waited,
        "the same pixels as the flattening that waits"
    );
    assert!(work.poll().unwrap().is_none(), "given once");
    // Dropped half way (a newer edit replaces it), a band perhaps on the copy thread: safe.
    for turns in [0, 1, 3] {
        let mut work = start_flatten_image(&r, &long, &image, &doc, at, &whole, None).unwrap();
        for _ in 0..turns {
            let _ = work.poll().unwrap();
        }
        drop(work);
    }
}

/// Where the pieces of a blur too long for one bitmap meet.
const PIECE_EDGES: [i32; 4] = [4096, 8192, 12_288, 16_384];

#[test]
fn no_target_larger_than_a_graphics_card_holds_on_any_renderer() {
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        assert!(r.offscreen(Size { w: 64, h: 16_384 }).is_ok());
        assert!(r.offscreen(Size { w: 64, h: 16_385 }).is_err());
        assert!(r.offscreen(Size { w: 16_385, h: 64 }).is_err());
    }
}

// A cropped output excludes the context around its edges. For a seam
// reference, paint all of the supplied context first, then inspect the
// same rows as in the full painting. Also check the cropped export
// against the same crop from the complete source.
fn reference_rows(
    r: &Renderer,
    full: &Bitmap,
    piece: &Bitmap,
    doc: &Document,
    origin: Point,
    out: Rect,
    tolerance: u8,
) -> Bitmap {
    let cropped = flatten(r, piece, doc, origin, &Region::Rect(out)).unwrap();
    let direct = flatten(r, full, doc, Point::default(), &Region::Rect(out)).unwrap();
    let (diff, at) = worst(&cropped, &direct);
    assert!(diff <= tolerance, "cropped rows differ by {diff} at {at}");

    let near = rect(
        origin.x,
        origin.y,
        origin.x + piece.size.w as i32,
        origin.y + piece.size.h as i32,
    );
    let context = flatten(r, piece, doc, origin, &Region::Rect(near)).unwrap();
    part(&context, out.translate(-origin.x, -origin.y))
}

#[test]
fn a_blur_longer_than_one_bitmap_flattens_as_a_short_part_of_it_does() {
    // 19,000 rows, over what one bitmap holds, on both renderers. Round every edge between
    // its pieces (and between the flattening's bands) the rows are those of the same drawing
    // over only the rows round there, made in one bitmap: hidden alike, no seam.
    let long = striped(20_000, false);
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        let image = r.image(&long).unwrap();
        for (look, strength) in [
            (BlurLook::Blur, 6),
            (BlurLook::Blur, 10),
            (BlurLook::Pixelate, 6),
        ] {
            let mut d = Document::new(long.size);
            d.add(blur(look, strength, 12.0, 100.0, 50.0, 19_100.0));
            let at = Point { x: 0, y: 0 };
            let whole = Region::Rect(rect(0, 0, 64, 20_000));
            let flat = flatten_image(&r, &long, &image, &d, at, &whole).unwrap();
            for edge in PIECE_EDGES {
                let near = rect(0, edge - 600, 64, edge + 600);
                let out = rect(0, edge - 200, 64, edge + 200);
                let few = part(&long, near);
                let from = Point { x: 0, y: near.top };
                let one = reference_rows(&r, &long, &few, &d, from, out, 3);
                let (diff, i) = worst(&part(&flat, out), &one);
                assert!(
                    diff <= 3,
                    "{backend:?} {look:?} {strength} at {edge}: {diff} at pixel {i}"
                );
            }
        }
    }
}

#[test]
fn a_blur_along_the_whole_width_of_one_bitmap_is_as_a_short_part_of_it() {
    // The strongest blur over a picture as long as one bitmap holds, and one a little
    // shorter: with the whole blocks round it, its means may not ask for a larger one. Its
    // ends and its middle are those of the same drawing over only the pixels round there.
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        for across in [true, false] {
            for (long, from, to) in [(16_380, 300, 16_100), (16_384, 0, 16_384)] {
                let picture = striped(long, across);
                let b = lying(across, 6, 54, from, to);
                let [left, top, right, bottom] =
                    [b.left, b.top, b.right, b.bottom].map(|v| v as f32);
                let mut d = Document::new(picture.size);
                d.add(blur(BlurLook::Blur, 10, left, top, right, bottom));
                let whole = Region::Rect(lying(across, 0, 64, 0, long as i32));
                let flat = flatten(&r, &picture, &d, Point { x: 0, y: 0 }, &whole).unwrap();
                for at in [200, 8000, 15_400] {
                    let near = lying(across, 0, 64, at - 200, (at + 800).min(long as i32));
                    let out = lying(across, 0, 64, at, at + 400);
                    let origin = Point {
                        x: near.left,
                        y: near.top,
                    };
                    let few = part(&picture, near);
                    let one = reference_rows(&r, &picture, &few, &d, origin, out, 3);
                    let (diff, i) = worst(&part(&flat, out), &one);
                    assert!(
                        diff <= 3,
                        "{backend:?}, across {across}, {long}, {from} to {to}, at {at}: {diff} at pixel {i}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_pixel_of_a_long_pixelation_is_its_blocks_mean() {
    // The box reaches into its second column of blocks only, and over 19,000 rows: no block
    // may end a row late far down, nor one come out black for what lies past the box.
    let long = striped(20_000, false);
    let long_px = long.bgra.as_chunks::<4>().0;
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        let image = r.image(&long).unwrap();
        for strength in [1u8, 6, 10] {
            let n = snip_draw::pixel_block(strength) as usize;
            let mut d = Document::new(long.size);
            d.add(blur(
                BlurLook::Pixelate,
                strength,
                12.0,
                100.0,
                50.0,
                19_100.0,
            ));
            let whole = Region::Rect(rect(0, 0, 64, 20_000));
            let flat = flatten_image(&r, &long, &image, &d, Point { x: 0, y: 0 }, &whole).unwrap();
            let flat_px = flat.bgra.as_chunks::<4>().0;
            for top in (100..19_100).step_by(n) {
                let rows = top..(top + n).min(19_100);
                // Every row of the picture is one colour.
                let mut mean = [0f32; 3];
                let inv = 1.0 / rows.len() as f32;
                for y in rows.clone() {
                    let p = long_px[y * 64];
                    mean[0] += f32::from(p[0]) * inv;
                    mean[1] += f32::from(p[1]) * inv;
                    mean[2] += f32::from(p[2]) * inv;
                }
                for y in rows {
                    let row = &flat_px[y * 64..y * 64 + 64];
                    for (x, &p) in row.iter().enumerate().take(50).skip(12) {
                        assert!(
                            (mean[0] - f32::from(p[0])).abs() <= 2.0
                                && (mean[1] - f32::from(p[1])).abs() <= 2.0
                                && (mean[2] - f32::from(p[2])).abs() <= 2.0,
                            "{backend:?} {strength}: {p:?} at {x},{y}, the block's mean {mean:?}"
                        );
                    }
                }
            }
        }
    }
}

/// The part of a tall picture (or a wide one, `across`) `from..to` over its short side and
/// `along_from..along_to` down its long one.
fn lying(across: bool, from: i32, to: i32, along_from: i32, along_to: i32) -> Rect {
    if across {
        rect(along_from, from, along_to, to)
    } else {
        rect(from, along_from, to, along_to)
    }
}

/// Twelve target pixels of `d` (and `draft`, a blur being drawn) over `image` at `zoom`, from
/// picture row `row` on, as a narrow repaint of the editor shows them.
fn narrow_view(
    r: &Renderer,
    (image, origin): (&snip_render::Image, Point),
    (d, draft): (&Document, Option<&Object>),
    (across, zoom, row): (bool, f32, f32),
) -> Bitmap {
    let side = (64.0 * zoom) as u32;
    let size = if across {
        Size { w: 12, h: side }
    } else {
        Size { w: side, h: 12 }
    };
    let back = -row * zoom;
    let offset = if across {
        PointF { x: back, y: 0.0 }
    } else {
        PointF { x: 0.0, y: back }
    };
    let backing = snip_render::Backing { image, origin };
    let view = snip_render::ViewTransform {
        scale: zoom,
        offset,
    };
    paint_offscreen(r, size, |p| {
        snip_render::paint_document(p, Some(&backing), d, draft, None, view);
    })
}

#[test]
fn a_narrow_part_of_a_blur_reads_past_a_tile_edge_as_one_bitmap_does() {
    // The blur reads far more rows than are painted, over an edge between tiles, where no one
    // tile holds them all: what is read must not be cut to what is painted. Ten rows
    // flattened, and a strip of the screen at each zoom, against the same rows of one bitmap;
    // on the screen the blur and its fade at the box's edge each round once.
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        for across in [false, true] {
            let long = striped(20_000, across);
            let tiled = r.image(&long).unwrap();
            assert!(tiled.is_tiled());
            let near = lying(across, 0, 64, 3200, 5600);
            let few = part(&long, near);
            let one = r.image(&few).unwrap();
            let at = Point {
                x: near.left,
                y: near.top,
            };
            let start = Point { x: 0, y: 0 };
            for look in [BlurLook::Blur, BlurLook::Pixelate] {
                let b = lying(across, 3, 61, 3950, 4400);
                let [left, top, right, bottom] =
                    [b.left, b.top, b.right, b.bottom].map(|v| v as f32);
                let over = blur(look, 10, left, top, right, bottom);
                let mut d = Document::new(long.size);
                d.add(over.clone());
                let nothing = Document::new(long.size);
                for row in [4090, 4160] {
                    let what = format!("{backend:?} {look:?}, across {across}, row {row}");
                    let out = Region::Rect(lying(across, 0, 64, row, row + 10));
                    let flat = flatten_image(&r, &long, &tiled, &d, start, &out).unwrap();
                    let same = flatten(&r, &few, &d, at, &out).unwrap();
                    let (diff, i) = worst(&flat, &same);
                    assert!(diff <= 1, "{what}, flattened: {diff} at pixel {i}");
                    for zoom in [1.0, 1.25, 2.5] {
                        for (d, draft) in [(&d, None), (&nothing, Some(&over))] {
                            let how = (across, zoom, row as f32 + 0.3);
                            let a = narrow_view(&r, (&tiled, start), (d, draft), how);
                            let b = narrow_view(&r, (&one, at), (d, draft), how);
                            let (diff, i) = worst(&a, &b);
                            let drawn = draft.is_some();
                            assert!(
                                diff <= 2,
                                "{what} at {zoom}, drawn {drawn}: {diff} at pixel {i}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_blur_along_a_whole_tall_picture_never_asks_for_more_than_a_card_holds() {
    // 17,500 rows (or columns) at the strongest, over what one bitmap holds: flattened whole,
    // and on the screen from 100 to 250 %, each edge between its pieces is as the same drawing
    // over only the rows round there.
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        for across in [false, true] {
            let long = striped(20_000, across);
            let tiled = r.image(&long).unwrap();
            for look in [BlurLook::Blur, BlurLook::Pixelate] {
                let b = lying(across, 3, 61, 500, 18_000);
                let [left, top, right, bottom] =
                    [b.left, b.top, b.right, b.bottom].map(|v| v as f32);
                let mut d = Document::new(long.size);
                d.add(blur(look, 10, left, top, right, bottom));
                let start = Point { x: 0, y: 0 };
                let whole = Region::Rect(lying(across, 0, 64, 0, 20_000));
                let flat = flatten_image(&r, &long, &tiled, &d, start, &whole).unwrap();
                for edge in [4096, 16_384] {
                    let what = format!("{backend:?} {look:?}, across {across}, edge {edge}");
                    let near = lying(across, 0, 64, edge - 600, edge + 600);
                    let few = part(&long, near);
                    let one = r.image(&few).unwrap();
                    let at = Point {
                        x: near.left,
                        y: near.top,
                    };
                    let out = lying(across, 0, 64, edge - 200, edge + 200);
                    let same = reference_rows(&r, &long, &few, &d, at, out, 3);
                    let (diff, i) = worst(&part(&flat, out), &same);
                    assert!(diff <= 3, "{what}, flattened: {diff} at pixel {i}");
                    for zoom in [1.0, 1.5, 2.5] {
                        let how = (across, zoom, edge as f32 - 2.7);
                        let a = narrow_view(&r, (&tiled, start), (&d, None), how);
                        let b = narrow_view(&r, (&one, at), (&d, None), how);
                        let (diff, i) = worst(&a, &b);
                        assert!(diff <= 3, "{what} at {zoom}: {diff} at pixel {i}");
                    }
                }
            }
        }
    }
}

/// One frame of `image` and a drawing over it at `zoom`, as the editor paints them.
fn frame(r: &Renderer, image: &snip_render::Image, d: &Document, zoom: f32, offset: f32) -> Bitmap {
    let size = image.size();
    let h = (size.h as f32 * zoom) as u32 + 2;
    let mut t = r.offscreen(Size { w: 64, h }).unwrap();
    let mut p = t.begin().unwrap();
    let backing = snip_render::Backing {
        image,
        origin: Point { x: 0, y: 0 },
    };
    let view = snip_render::ViewTransform {
        scale: zoom,
        offset: PointF { x: 0.0, y: offset },
    };
    let Size { w, h } = size;
    let shown = RectF {
        left: 0.0,
        top: offset,
        right: w as f32 * zoom,
        bottom: h as f32 * zoom + offset,
    };
    p.bitmap(image, rect(0, 0, w as i32, h as i32), shown);
    snip_render::paint_document(&mut p, Some(&backing), d, None, None, view);
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn a_pixelation_shows_each_block_to_its_edge_at_any_zoom() {
    // Single pixels of black and white, tinted by row and by column: every block has a mean
    // of its own near the middle, and a pixel of the picture showing through would be far off.
    let size = Size { w: 700, h: 9000 };
    let mut picture = Bitmap::new(size);
    for (i, px) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % size.w, i as u32 / size.w);
        let white = ((x + y) % 2) as u8 * 200;
        *px = [
            white + (y / 9 % 56) as u8,
            white + (x / 9 % 56) as u8,
            white,
            255,
        ];
    }
    let view = Size { w: 640, h: 700 };
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        let image = r.image(&picture).unwrap();
        let backing = snip_render::Backing {
            image: &image,
            origin: Point { x: 0, y: 0 },
        };
        for strength in [1u8, 5, 8, 10] {
            let mut d = Document::new(size);
            d.add(blur(
                BlurLook::Pixelate,
                strength,
                21.0,
                40.0,
                645.0,
                8990.0,
            ));
            // As exported: each block its mean.
            let whole = Region::Rect(rect(0, 0, 700, 9000));
            let flat =
                flatten_image(&r, &picture, &image, &d, Point { x: 0, y: 0 }, &whole).unwrap();
            // The box's corners, and rows on both sides of an edge between two pieces.
            for (zoom, part, row) in [
                (0.125f32, 0.13f32, 3600.0f32),
                (0.25, 0.63, 0.0),
                (1.0, 0.5, 20.0),
                (1.33, 0.21, 0.0),
                (0.3, 0.37, 3000.0),
                (1.0, 0.37, 3800.0),
                (1.0, 0.0, 3800.0),
                (1.5, 0.0, 3900.0),
                (1.75, 0.63, 3900.0),
                (2.5, 0.13, 4000.0),
                (8.0, 0.13, 4050.0),
            ] {
                let offset = PointF {
                    x: part - (10.0 * zoom).floor(),
                    y: part - (row * zoom).floor(),
                };
                let at = snip_render::ViewTransform {
                    scale: zoom,
                    offset,
                };
                let got = paint_offscreen(&r, view, |p| {
                    snip_render::paint_document(p, Some(&backing), &d, None, None, at);
                });
                // The box's pixel at each target pixel's centre; none past the box, or for a
                // centre between two pixels, where either is right.
                let under = |t: u32, offset: f32, from: f64, to: f64| {
                    let at = (f64::from(t) + 0.5 - f64::from(offset)) / f64::from(zoom);
                    let clear = (at - at.round()).abs() * f64::from(zoom) > 0.005;
                    (clear && at > from && at < to).then_some(at as u32)
                };
                let cols: Vec<(usize, usize)> = (0..view.w)
                    .filter_map(|x| Some((x as usize, under(x, offset.x, 21.0, 645.0)? as usize)))
                    .collect();
                let (is, want) = (got.bgra.as_chunks::<4>().0, flat.bgra.as_chunks::<4>().0);
                for y in 0..view.h {
                    let Some(row) = under(y, offset.y, 40.0, 8990.0) else {
                        continue;
                    };
                    let is = &is[(y * view.w) as usize..][..view.w as usize];
                    let want = &want[(row * size.w) as usize..][..size.w as usize];
                    for &(x, col) in &cols {
                        let (is, want) = (is[x], want[col]);
                        assert!(
                            is == want || is.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
                            "{backend:?} {strength}, {zoom} + {part}: {is:?} at {x},{y}, not {want:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn nothing_shows_through_between_the_pieces_of_a_long_blur_at_any_zoom() {
    // White, with a black mark 12 rows high on each edge between pieces: hidden it is a grey
    // smear, and any row showing through between two pieces would be far darker.
    let size = Size { w: 640, h: 20_000 };
    let mut picture = Bitmap::new(size);
    picture.bgra.fill(255);
    for edge in PIECE_EDGES {
        let row = size.w as usize * 4;
        for y in edge as usize - 6..edge as usize + 6 {
            for px in picture.bgra[y * row..(y + 1) * row].as_chunks_mut::<4>().0 {
                *px = [0, 0, 0, 255];
            }
        }
    }
    let plain = Document::new(size);
    let views = [(0.1, 0.0), (0.1, 0.37), (0.1313, 0.0), (0.37, 0.21)];
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        let image = r.image(&picture).unwrap();
        let bares: Vec<Bitmap> = views
            .iter()
            .map(|&(zoom, offset)| frame(&r, &image, &plain, zoom, offset))
            .collect();
        for (look, strength) in [(BlurLook::Blur, 10), (BlurLook::Pixelate, 10)] {
            let mut d = Document::new(size);
            d.add(blur(look, strength, -50.0, 100.0, 700.0, 19_100.0));
            for (&(zoom, offset), bare) in views.iter().zip(&bares) {
                let f = frame(&r, &image, &d, zoom, offset);
                let darkest = |b: &Bitmap, edge: i32| {
                    let y = (edge as f32 * zoom + offset) as u32;
                    (y - 3..=y + 3)
                        .map(|y| b.pixel(32, y).unwrap()[0])
                        .min()
                        .unwrap()
                };
                for edge in PIECE_EDGES {
                    assert!(darkest(bare, edge) < 100, "the mark shows without a blur");
                    let got = darkest(&f, edge);
                    assert!(
                        got > 150,
                        "{backend:?} {look:?} at {zoom} + {offset}, row {edge}: {got}"
                    );
                }
            }
        }
    }
}

#[test]
fn two_blurs_over_marks_far_apart_paint_in_one_frame() {
    let picture = striped(20_000, false);
    let line = |y: f32| {
        Object::Shape(Shape {
            kind: ShapeKind::Arrow,
            a: PointF { x: 6.0, y },
            b: PointF {
                x: 58.0,
                y: y + 60.0,
            },
            outline: RED,
            width: 5.0,
            fill: None,
            angle: 0.0,
        })
    };
    let mut d = Document::new(picture.size);
    let mut marks = Document::new(picture.size);
    for y in [500.0, 19_000.0] {
        d.add(line(y));
        marks.add(line(y));
    }
    for y in [480.0, 18_980.0] {
        d.add(blur(BlurLook::Blur, 5, 8.0, y, 56.0, y + 120.0));
    }
    for backend in crate::common::backends() {
        let r = Renderer::new(backend).unwrap();
        let image = r.image(&picture).unwrap();
        let (f, bare) = (
            frame(&r, &image, &d, 0.1, 0.0),
            frame(&r, &image, &marks, 0.1, 0.0),
        );
        for y in [53, 1903] {
            assert_ne!(f.pixel(3, y), bare.pixel(3, y), "{backend:?}, row {y}");
        }
    }
}
