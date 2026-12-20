//! Flattening drawings into the captured picture. Off-screen, on the software backend, over
//! made-up pictures (never a capture).

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{p, rect};
use snip_draw::{Color, Document, Object, Shape, ShapeKind, Stroke};
use snip_geometry::{Bitmap, FreeformPath, Point, PointF, RectF, Region, Size};
use snip_render::{Backend, Renderer, ViewTransform, flatten, flatten_image, paint_document};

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

fn doc_with(objects: Vec<Object>) -> Document {
    let mut d = Document::new(Size { w: 400, h: 400 });
    for o in objects {
        d.add(o);
    }
    d
}

#[test]
fn flattening_onto_an_image_already_made_gives_the_same_pixels() {
    // The editor flattens with its picture already on the graphics card.
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 200, h: 120 });
    let image = r.image(&b).unwrap();
    let doc = doc_with(vec![dot(p(50.5, 40.5), 9.0), dot(p(150.5, 90.5), 4.0)]);
    for out in [rect(0, 0, 200, 120), rect(30, 20, 170, 100)] {
        let region = Region::Rect(out);
        let a = flatten(&r, &b, &doc, Point { x: 0, y: 0 }, &region).unwrap();
        let c = flatten_image(&r, &b, &image, &doc, Point { x: 0, y: 0 }, &region).unwrap();
        assert_eq!(a, c, "{out:?}");
        assert_eq!(c.pixel(20, 20), a.pixel(20, 20));
    }
}

#[test]
fn empty_document_returns_base_region_unchanged() {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 200, h: 200 });
    let d = doc_with(vec![]);
    let out = rect(10, 20, 60, 50);
    let f = flatten(&r, &b, &d, Point { x: 0, y: 0 }, &Region::Rect(out)).unwrap();
    assert_eq!(f, b.crop(out).unwrap());
    // `base` already cut to `out` (the overlay's case) comes back as it is.
    let cut = b.crop(out).unwrap();
    let f = flatten(&r, &cut, &d, Point { x: 10, y: 20 }, &Region::Rect(out)).unwrap();
    assert_eq!(f, cut);
}

#[test]
fn drawing_keeps_its_place_when_out_moves() {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 200, h: 200 });
    let d = doc_with(vec![dot(p(100.5, 100.5), 4.0)]);
    let f = flatten(
        &r,
        &b,
        &d,
        Point { x: 0, y: 0 },
        &Region::Rect(rect(90, 90, 110, 110)),
    )
    .unwrap();
    assert_eq!(f.pixel(10, 10), Some(RED_BGRA));
    let f = flatten(
        &r,
        &b,
        &d,
        Point { x: 0, y: 0 },
        &Region::Rect(rect(80, 80, 120, 120)),
    )
    .unwrap();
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
    let d = doc_with(vec![line]);
    let f = flatten(
        &r,
        &b,
        &d,
        Point { x: 0, y: 0 },
        &Region::Rect(rect(20, 20, 60, 60)),
    )
    .unwrap();
    assert_eq!(f.size, Size { w: 40, h: 40 });
    assert_eq!(f.pixel(39, 20), Some(RED_BGRA));
    assert_eq!(f.pixel(39, 5), b.pixel(59, 25));
}

#[test]
fn base_offset_from_out_is_placed_by_origin() {
    let r = Renderer::new(Backend::Software).unwrap();
    let b = base(Size { w: 50, h: 50 });
    let d = doc_with(vec![dot(p(500.0, 500.0), 2.0)]);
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
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 120, h: 90 };
    let b = base(size);
    let d = doc_with(vec![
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
    let mut t = r.offscreen(size).unwrap();
    let image = r.image(&b).unwrap();
    let mut pt = t.begin().unwrap();
    pt.bitmap(
        &image,
        rect(0, 0, 120, 90),
        RectF {
            left: 0.0,
            top: 0.0,
            right: 120.0,
            bottom: 90.0,
        },
    );
    paint_document(&mut pt, None, &d, None, None, ViewTransform::IDENTITY);
    pt.finish().unwrap();
    let screen = t.read_back().unwrap();
    let f = flatten(
        &r,
        &b,
        &d,
        Point { x: 0, y: 0 },
        &Region::Rect(rect(0, 0, 120, 90)),
    )
    .unwrap();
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
    let d = doc_with(vec![line]);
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
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 160, h: 120 };
    let b = base(size);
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
    let d = doc_with(vec![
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
    let mut t = r.offscreen(size).unwrap();
    let image = r.image(&b).unwrap();
    let mut pt = t.begin().unwrap();
    pt.bitmap(
        &image,
        rect(0, 0, 160, 120),
        RectF {
            left: 0.0,
            top: 0.0,
            right: 160.0,
            bottom: 120.0,
        },
    );
    paint_document(&mut pt, None, &d, None, None, ViewTransform::IDENTITY);
    pt.finish().unwrap();
    let screen = t.read_back().unwrap();
    let f = flatten(
        &r,
        &b,
        &d,
        Point { x: 0, y: 0 },
        &Region::Rect(rect(0, 0, 160, 120)),
    )
    .unwrap();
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
