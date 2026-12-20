//! Painting turned shapes. Off-screen, on the software backend. Apart
//! from `draw.rs`, whose timing test must not share the processor with these.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{p, paint_offscreen};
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

/// The document painted whole on white, with a frame around each selected shape.
fn paint(r: &Renderer, d: &Document, selected: &[&Object]) -> Bitmap {
    let view = ViewTransform::IDENTITY;
    paint_offscreen(r, d.canvas(), |pt| {
        pt.clear(WHITE);
        paint_document(pt, None, d, None, None, view);
        for object in selected {
            paint_selection_frame(pt, object, view, [0xd4, 0x78, 0x00, 255], 1.0);
        }
    })
}

fn turned(kind: ShapeKind, a: PointF, b: PointF, fill: Option<Color>, degrees: f32) -> Object {
    let shape = Shape {
        kind,
        a,
        b,
        outline: RED,
        width: 4.0,
        fill,
        angle: 0.0,
    };
    Object::Shape(shape.turned(degrees.to_radians()))
}

#[test]
fn rotated_shape_picture() {
    let r = Renderer::new(Backend::Software).unwrap();
    let rect = turned(
        ShapeKind::Rectangle,
        p(30.0, 50.0),
        p(110.0, 90.0),
        None,
        30.0,
    );
    let oval = turned(
        ShapeKind::Oval,
        p(140.0, 50.0),
        p(220.0, 90.0),
        Some(BLUE),
        30.0,
    );
    let filled = turned(
        ShapeKind::Rectangle,
        p(30.0, 130.0),
        p(110.0, 160.0),
        Some(BLUE),
        -30.0,
    );
    let line = turned(
        ShapeKind::Arrow,
        p(140.0, 145.0),
        p(220.0, 145.0),
        None,
        30.0,
    );
    let mut d = Document::new(Size { w: 250, h: 200 });
    for object in [rect.clone(), oval, filled, line.clone()] {
        d.add(object);
    }
    assert_picture("shape-rotated-30", &paint(&r, &d, &[&rect, &line]));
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
        ShapeKind::Rectangle,
        p(60.0, 60.0),
        p(140.0, 110.0),
        Some(BLUE),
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
        let clip = RectF::from(view.to_target(area));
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
    let whole = paint(&r, &d, &[]);
    let mut diffs = (0..size.h)
        .flat_map(|y| (0..size.w).map(move |x| (x, y)))
        .filter_map(|(x, y)| {
            let a = parts.pixel(x, y);
            let b = whole.pixel(x, y);
            (a != b).then_some((x, y, a, b))
        });
    let first: Vec<_> = diffs.by_ref().take(6).collect();
    assert!(
        first.is_empty(),
        "{} pixels differ from the whole painting, first {first:?}",
        first.len() + diffs.count()
    );
}
