//! Painting turned shapes. Off-screen, on the software backend. Apart
//! from `draw.rs`, whose timing test must not share the processor with these.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::p;
use snip_draw::{
    Color, Document, Input, Mods, Object, Shape, ShapeKind, Tool, ToolState, default_style,
};
use snip_geometry::{Bitmap, PointF, RectF, Size};
use snip_render::{
    Backend, Renderer, ViewTransform, assert_picture, paint_document, paint_selection_frame,
};

const WHITE: [u8; 4] = [255, 255, 255, 255];
const RED: Color = Color {
    r: 0xe8,
    g: 0x12,
    b: 0x24,
    a: 255,
};
const BLUE: Color = Color {
    r: 0x00,
    g: 0x78,
    b: 0xd4,
    a: 255,
};

fn doc(size: Size, objects: Vec<Object>) -> Document {
    let mut d = Document::new(size);
    for o in objects {
        d.add(o);
    }
    d
}

/// The document painted whole on white.
fn paint(r: &Renderer, d: &Document, view: ViewTransform, size: Size) -> Bitmap {
    let mut t = r.offscreen(size).unwrap();
    let mut pt = t.begin().unwrap();
    pt.clear(WHITE);
    paint_document(&mut pt, None, d, None, None, view);
    pt.finish().unwrap();
    t.read_back().unwrap()
}

fn shape(kind: ShapeKind, a: PointF, b: PointF, fill: Option<Color>) -> Object {
    Object::Shape(Shape {
        kind,
        a,
        b,
        outline: RED,
        width: 4.0,
        fill,
        angle: 0.0,
    })
}

fn turned(o: Object, degrees: f32) -> Object {
    match o {
        Object::Shape(s) => Object::Shape(s.turned(degrees.to_radians())),
        other => other,
    }
}

#[test]
fn rotated_shape_picture() {
    let r = Renderer::new(Backend::Software).unwrap();
    let rect = turned(
        shape(ShapeKind::Rectangle, p(30.0, 50.0), p(110.0, 90.0), None),
        30.0,
    );
    let oval = turned(
        shape(ShapeKind::Oval, p(140.0, 50.0), p(220.0, 90.0), Some(BLUE)),
        30.0,
    );
    let filled = turned(
        shape(
            ShapeKind::Rectangle,
            p(30.0, 130.0),
            p(110.0, 160.0),
            Some(BLUE),
        ),
        -30.0,
    );
    let line = turned(
        shape(ShapeKind::Arrow, p(140.0, 145.0), p(220.0, 145.0), None),
        30.0,
    );
    let size = Size { w: 250, h: 200 };
    let d = doc(size, vec![rect.clone(), oval, filled, line.clone()]);
    let mut t = r.offscreen(size).unwrap();
    let mut pt = t.begin().unwrap();
    pt.clear(WHITE);
    paint_document(&mut pt, None, &d, None, None, ViewTransform::IDENTITY);
    let accent = [0xd4, 0x78, 0x00, 255];
    paint_selection_frame(&mut pt, &rect, ViewTransform::IDENTITY, accent, 1.0);
    paint_selection_frame(&mut pt, &line, ViewTransform::IDENTITY, accent, 1.0);
    pt.finish().unwrap();
    assert_picture("shape-rotated-30", &t.read_back().unwrap());
}

#[test]
fn rotated_partial_paint_equals_whole() {
    // A turned rectangle moved, resized by a corner and turned again: each frame repaints
    // only what the tools marked, and the result equals one whole painting.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 220, h: 180 };
    let view = ViewTransform::IDENTITY;
    let mut d = Document::new(size);
    d.add(turned(
        shape(
            ShapeKind::Rectangle,
            p(60.0, 60.0),
            p(140.0, 110.0),
            Some(BLUE),
        ),
        30.0,
    ));
    let mut tools = ToolState::new(default_style());
    tools.set_tool(Tool::Select);
    let mut t = r.offscreen(size).unwrap();
    let mut pt = t.begin().unwrap();
    pt.clear(WHITE);
    paint_document(&mut pt, None, &d, None, None, view);
    pt.finish().unwrap();
    let _ = tools.changed_area();
    let corner = match d.objects().next() {
        Some((_, Object::Shape(s))) => s.corners()[2],
        _ => unreachable!(),
    };
    let mut inputs = vec![Input::Down(p(100.0, 85.0))];
    inputs.extend((1..=20).map(|i| Input::Move(p(100.0 + i as f32 * 1.7, 85.0 + i as f32))));
    inputs.push(Input::Up(p(134.0, 105.0)));
    let corner = p(corner.x + 34.0, corner.y + 20.0);
    inputs.push(Input::Down(corner));
    inputs.extend((1..=10).map(|i| Input::Move(p(corner.x + i as f32 * 2.0, corner.y - i as f32))));
    inputs.push(Input::Up(p(corner.x + 20.0, corner.y - 10.0)));
    for input in inputs {
        tools.on_input(&mut d, input, Mods::default());
        let Some(area) = tools.changed_area() else {
            continue;
        };
        let part = view.to_target(area);
        let clip = RectF {
            left: part.left as f32,
            top: part.top as f32,
            right: part.right as f32,
            bottom: part.bottom as f32,
        };
        let mut pt = t.begin().unwrap();
        pt.clip(clip, |pt| {
            pt.fill_rect(clip, WHITE);
            paint_document(pt, None, &d, tools.in_progress(), tools.hidden(), view);
        });
        pt.finish().unwrap();
    }
    match d.objects().next() {
        Some((_, Object::Shape(s))) => {
            assert!((s.angle - 30f32.to_radians()).abs() < 1e-5);
            assert!(s.a != p(60.0, 60.0), "it moved");
        }
        _ => unreachable!(),
    }
    let parts = t.read_back().unwrap();
    let whole = paint(&r, &d, view, size);
    let diffs: Vec<_> = (0..size.h)
        .flat_map(|y| (0..size.w).map(move |x| (x, y)))
        .filter(|&(x, y)| parts.pixel(x, y) != whole.pixel(x, y))
        .map(|(x, y)| (x, y, parts.pixel(x, y), whole.pixel(x, y)))
        .collect();
    assert!(
        diffs.is_empty(),
        "{} pixels differ from the whole painting, first {:?}",
        diffs.len(),
        &diffs[..diffs.len().min(6)]
    );
}
