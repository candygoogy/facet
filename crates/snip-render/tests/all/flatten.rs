//! Flattening drawings into the captured picture. Off-screen, on the software backend, over
//! made-up pictures (never a capture).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{p, paint_offscreen, rect};
use snip_draw::{Color, Document, Object, Shape, ShapeKind, Stroke};
use snip_geometry::{Bitmap, FreeformPath, Point, PointF, Rect, Region, Size};
use snip_render::{
    Backend, Renderer, ViewTransform, flatten, flatten_image, paint_document, start_flatten_image,
};

const RED: Color = Color {
    r: 255,
    g: 0,
    b: 0,
    a: 255,
};
const RED_BGRA: [u8; 4] = [0, 0, 255, 255];

/// A picture with a different colour in every pixel, so any shift shows.
fn base(size: Size) -> Bitmap {
    let mut b = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let at = ((y * size.w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&[(x * 7) as u8, (y * 5) as u8, 0x80, 255]);
        }
    }
    b
}

fn dot(at: PointF, width: f32) -> Object {
    Object::Stroke(Stroke {
        points: vec![at, at].into(),
        color: RED,
        width,
        highlighter: false,
    })
}

fn doc_with(objects: impl IntoIterator<Item = Object>) -> Document {
    let mut d = Document::new(Size { w: 400, h: 400 });
    for o in objects {
        d.add(o);
    }
    d
}

fn flattened(r: &Renderer, base: &Bitmap, doc: &Document, out: Rect) -> Bitmap {
    flatten(r, base, doc, Point { x: 0, y: 0 }, &Region::Rect(out)).unwrap()
}

fn screen_and_flattened(size: Size, doc: &Document) -> (Bitmap, Bitmap) {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(size);
    let image = r.image(&b).unwrap();
    let area = rect(0, 0, size.w as i32, size.h as i32);
    let screen = paint_offscreen(&r, size, |p| {
        p.bitmap(&image, area, area.into());
        paint_document(p, None, doc, None, None, ViewTransform::IDENTITY);
    });
    (screen, flattened(&r, &b, doc, area))
}

#[test]
fn flattening_onto_an_image_already_made_gives_the_same_pixels() {
    // The editor flattens with its picture already on the graphics card.
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 200, h: 120 });
    let image = r.image(&b).unwrap();
    let doc = doc_with([dot(p(50.5, 40.5), 9.0), dot(p(150.5, 90.5), 4.0)]);
    for out in [rect(0, 0, 200, 120), rect(30, 20, 170, 100)] {
        let region = Region::Rect(out);
        let a = flattened(&r, &b, &doc, out);
        let c = flatten_image(&r, &b, &image, &doc, Point { x: 0, y: 0 }, &region).unwrap();
        assert_eq!(a, c, "{out:?}");
    }
}

#[test]
fn an_edit_keeps_untouched_pixels_premultiplied_for_save_copy_and_pin() {
    let r = Renderer::new(Backend::Software).unwrap();
    let origin = Point { x: 0, y: 0 };
    let pixel = [20, 40, 60, 128];
    for h in [32, 16_401] {
        let size = Size { w: 32, h };
        let picture = std::sync::Arc::new(Bitmap {
            size,
            bgra: pixel.repeat((size.w * h) as usize),
        });
        let image = r.image_of(&picture).unwrap();
        let mut doc = Document::new(size);
        doc.add(dot(p(4.5, 4.5), 4.0));
        let out = Region::Rect(rect(0, 0, 32, h as i32));
        let saved = flatten_image(&r, &picture, &image, &doc, origin, &out).unwrap();
        let mut copy = start_flatten_image(&r, &picture, &image, &doc, origin, &out, None).unwrap();
        for flat in [saved, copy.wait().unwrap().unwrap()] {
            assert_eq!(flat.pixel(4, 4), Some(RED_BGRA));
            // In a tall picture these sample both a painted band and an unmarked one.
            assert_eq!(flat.pixel(28, 28), Some(pixel));
            assert_eq!(flat.pixel(28, h - 1), Some(pixel));
        }
    }
}

#[test]
fn empty_document_returns_base_region_unchanged() {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 200, h: 200 });
    let d = doc_with([]);
    let out = rect(10, 20, 60, 50);
    let f = flattened(&r, &b, &d, out);
    let cut = b.crop(out).unwrap();
    assert_eq!(f, cut);
    // `base` already cut to `out` (the overlay's case) comes back as it is.
    let f = flatten(&r, &cut, &d, Point { x: 10, y: 20 }, &Region::Rect(out)).unwrap();
    assert_eq!(f, cut);
}

#[test]
fn drawing_keeps_its_place_when_out_moves() {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 200, h: 200 });
    let d = doc_with([dot(p(100.5, 100.5), 4.0)]);
    let f = flattened(&r, &b, &d, rect(90, 90, 110, 110));
    assert_eq!(f.pixel(10, 10), Some(RED_BGRA));
    let f = flattened(&r, &b, &d, rect(80, 80, 120, 120));
    assert_eq!(f.pixel(20, 20), Some(RED_BGRA));
    // Away from the dot, the picture is unchanged.
    assert_eq!(f.pixel(2, 2), b.pixel(82, 82));
}

#[test]
fn objects_outside_out_are_clipped() {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 200, h: 200 });
    // A stroke from inside `out` to far outside it.
    let line = Object::Stroke(Stroke {
        points: vec![p(30.0, 40.0), p(190.0, 40.0)].into(),
        color: RED,
        width: 6.0,
        highlighter: false,
    });
    let d = doc_with([line]);
    let f = flattened(&r, &b, &d, rect(20, 20, 60, 60));
    assert_eq!(f.size, Size { w: 40, h: 40 });
    assert_eq!(f.pixel(39, 20), Some(RED_BGRA));
    assert_eq!(f.pixel(39, 5), b.pixel(59, 25));
}

#[test]
fn base_offset_from_out_is_placed_by_origin() {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 50, h: 50 });
    let d = doc_with([dot(p(500.0, 500.0), 2.0)]);
    // The picture sits at (100, 100); `out` starts 10 pixels left of it.
    let f = flatten(
        &r,
        &b,
        &d,
        Point { x: 100, y: 100 },
        &Region::Rect(rect(90, 100, 130, 120)),
    )
    .unwrap();
    assert_eq!(
        f.pixel(5, 5),
        Some([0, 0, 0, 0]),
        "not covered by the picture"
    );
    assert_eq!(f.pixel(10, 0), b.pixel(0, 0));
    assert_eq!(f.pixel(39, 19), b.pixel(29, 19));
}

#[test]
fn flatten_matches_screen_painting() {
    let size = Size { w: 120, h: 90 };
    let d = doc_with([
        Object::Stroke(Stroke {
            points: vec![p(10.0, 10.0), p(60.0, 70.0), p(110.0, 20.0)].into(),
            color: RED,
            width: 5.0,
            highlighter: false,
        }),
        Object::Stroke(Stroke {
            points: vec![p(5.0, 50.0), p(115.0, 50.0)].into(),
            color: Color {
                r: 252,
                g: 225,
                b: 0,
                a: 102,
            },
            width: 16.0,
            highlighter: true,
        }),
    ]);
    let (screen, f) = screen_and_flattened(size, &d);
    assert!(screen == f, "flattened differs from the screen");
}

#[test]
fn freeform_clips_drawings_to_the_shape() {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 200, h: 200 });
    let mut path = FreeformPath::new();
    for q in [
        Point { x: 20, y: 20 },
        Point { x: 120, y: 20 },
        Point { x: 20, y: 120 },
    ] {
        path.push(q);
    }
    let shape = path.close().unwrap();
    let inside = shape.clone();
    // A thick line across the triangle and out of it.
    let line = Object::Stroke(Stroke {
        points: vec![p(10.0, 60.0), p(140.0, 60.0)].into(),
        color: RED,
        width: 8.0,
        highlighter: false,
    });
    let d = doc_with([line]);
    let out = Region::Path(shape);
    let f = flatten(&r, &b, &d, Point { x: 0, y: 0 }, &out).unwrap();
    let bounds = inside.bounds();
    for y in 0..f.size.h {
        for x in 0..f.size.w {
            let at = Point {
                x: bounds.left + x as i32,
                y: bounds.top + y as i32,
            };
            if !inside.contains(at) {
                assert_eq!(f.pixel(x, y), Some([0, 0, 0, 0]), "outside at {at:?}");
            }
        }
    }
    // Inside, the line is there.
    assert_eq!(f.pixel(10, 40), Some(RED_BGRA));
}

#[test]
fn screen_equals_flatten_rotated() {
    // Turned shapes paint the same on the screen and in the copied picture, within 1 per
    // channel.
    let size = Size { w: 160, h: 120 };
    let shape = |kind, a, bb, fill, degrees: f32| {
        Object::Shape(
            Shape {
                kind,
                a,
                b: bb,
                outline: RED,
                width: 5.0,
                fill,
                angle: 0.0,
            }
            .turned(degrees.to_radians()),
        )
    };
    let blue = Some(Color {
        r: 0,
        g: 0x78,
        b: 0xd4,
        a: 255,
    });
    let d = doc_with([
        shape(
            ShapeKind::Rectangle,
            p(20.0, 20.0),
            p(90.0, 60.0),
            None,
            30.0,
        ),
        shape(ShapeKind::Oval, p(70.0, 50.0), p(150.0, 100.0), blue, -45.0),
        shape(ShapeKind::Arrow, p(10.0, 100.0), p(80.0, 100.0), None, 30.0),
    ]);
    let (screen, f) = screen_and_flattened(size, &d);
    assert_eq!(f.size, screen.size);
    let worst = screen
        .bgra
        .iter()
        .zip(&f.bgra)
        .map(|(a, c)| a.abs_diff(*c))
        .max()
        .unwrap_or(0);
    assert!(worst <= 1, "flattened differs from the screen by {worst}");
}
