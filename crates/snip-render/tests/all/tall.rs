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

type Draw = fn(&mut Painter<'_>, &snip_render::Image, Rect, RectF);

/// Draws rows (or columns) `CUT - 200 .. CUT + 200` of the long picture at `zoom`, placed at
/// a fraction of a pixel, from its tiles and from a picture of those rows (and more, from
/// [`NEAR`]) alone, with `draw`; the largest difference and where.
fn tile_edge_against_one_bitmap(across: bool, smooth: bool, zoom: f32, draw: Draw) -> (u8, usize) {
    let r = Renderer::new(Backend::Software).unwrap();
    let long = painted(20_000, across, smooth);
    let tiled = r.image(&long).unwrap();
    assert!(tiled.is_tiled());
    let (from, to) = (CUT as i32 - 200, CUT as i32 + 200);
    let along = |a: i32, b: i32| {
        if across {
            rect(a, 0, b, 64)
        } else {
            rect(0, a, 64, b)
        }
    };
    let small_rect = along(NEAR, to + 40);
    let small = r.image(&part(&long, small_rect)).unwrap();
    assert!(!small.is_tiled());
    let n = (to - from) as f32 * zoom;
    let (dest, size) = if across {
        (
            RectF {
                left: 3.25,
                top: 1.5,
                right: 3.25 + n,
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
                top: 3.25,
                right: 1.5 + 64.0 * zoom,
                bottom: 3.25 + n,
            },
            Size {
                w: (64.0 * zoom) as u32 + 4,
                h: n as u32 + 8,
            },
        )
    };
    let src = along(from, to);
    let a = paint_offscreen(&r, size, |p| {
        p.clear([0, 0, 0, 0]);
        draw(p, &tiled, src, dest);
    });
    let small_src = src.translate(
        if across { -small_rect.left } else { 0 },
        if across { 0 } else { -small_rect.top },
    );
    let b = paint_offscreen(&r, size, |p| {
        p.clear([0, 0, 0, 0]);
        draw(p, &small, small_src, dest);
    });
    // No row lost or blended into the clear background: the drawing covers what it did.
    worst(&a, &b)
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
/// grey, where a row lost, doubled or shifted still shows (2 levels a row) and its filter's
/// own differences do not.
fn tile_edge_checks(across: bool) {
    let cases: [(&str, Draw, bool, &[f32]); 3] = [
        (
            "quick",
            quick,
            false,
            &[1.0, 0.5, 1.0 / 3.0, 0.33, 0.1, 1.5],
        ),
        ("quality", quality, false, &[1.0, 0.5, 0.25, 1.5, 2.0]),
        ("quality", quality, true, &[1.0 / 3.0, 0.33, 0.1, 0.75]),
    ];
    for (name, draw, smooth, zooms) in cases {
        for &zoom in zooms {
            let (diff, at) = tile_edge_against_one_bitmap(across, smooth, zoom, draw);
            assert!(
                diff <= 1 + u8::from(smooth),
                "{name} at {zoom} (smooth {smooth}): {diff} at pixel {at}"
            );
        }
    }
}

#[test]
fn a_tall_picture_draws_across_its_tile_edge_as_one_bitmap_does() {
    tile_edge_checks(false);
}

#[test]
fn a_wide_picture_draws_across_its_tile_edge_as_one_bitmap_does() {
    tile_edge_checks(true);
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
