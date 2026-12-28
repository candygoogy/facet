//! Painting drawing objects. Off-screen, on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use snip_draw::{
    Blur, BlurLook, Color, Document, Input, Mods, Object, Redaction, Shape, ShapeKind, Stroke,
    Tool, ToolState, default_style,
};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use snip_render::{
    Backend, Backing, Renderer, ViewTransform, assert_picture, flatten, flatten_image,
    paint_document, paint_selection_frame,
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
const YELLOW: Color = Color {
    r: 0xfc,
    g: 0xe1,
    b: 0x00,
    a: 102,
};

fn p(x: f32, y: f32) -> PointF {
    PointF { x, y }
}

/// Every pixel a hiding object paints on, wholly or partly, counts as hidden (what the text
/// and code checks ask), however flat an oval is and however wide its outline, turned or not,
/// at any part of a pixel; and little more does. A Blur's fading band is not counted.
#[test]
fn what_a_hiding_object_paints_is_what_it_hides() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 320, h: 220 };
    let shape = |kind, (rx, ry): (f32, f32), width, angle| {
        let c = p(160.3, 110.45);
        Object::Shape(Shape {
            kind,
            a: p(c.x - rx, c.y - ry),
            b: p(c.x + rx, c.y + ry),
            outline: RED,
            width,
            fill: Some(BLUE),
            angle,
        })
    };
    let mut objects = Vec::new();
    for radii in [(100.0, 0.5), (3.0, 70.0), (60.0, 50.0)] {
        for width in [1.0, 24.0] {
            for angle in [0.0, 0.4, -1.1] {
                objects.push(shape(ShapeKind::Oval, radii, width, angle));
                objects.push(shape(ShapeKind::Rectangle, radii, width, angle));
            }
        }
    }
    let rect = RectF {
        left: 20.6,
        top: 30.25,
        right: 100.25,
        bottom: 80.5,
    };
    objects.push(Object::Redaction(Redaction { rect }));
    objects.push(Object::Blur(Blur {
        rect,
        look: BlurLook::Pixelate,
        strength: 5,
    }));
    // Another colour in every pixel, so that a pixelation changes them all.
    let mut picture = Bitmap::new(size);
    for (i, px) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % size.w, i as u32 / size.w);
        *px = [
            (x * 97 % 251) as u8,
            (y * 89 % 241) as u8,
            (x * y * 31 % 256) as u8,
            255,
        ];
    }
    let image = r.image(&picture).unwrap();
    let pic_px = picture.bgra.as_chunks::<4>().0;
    let all = Region::Rect(Rect {
        left: 0,
        top: 0,
        right: size.w as i32,
        bottom: size.h as i32,
    });
    let w_usize = size.w as usize;
    for o in objects {
        let mut d = Document::new(size);
        d.add(o.clone());
        let got = flatten_image(&r, &picture, &image, &d, Point { x: 0, y: 0 }, &all).unwrap();
        let got_px = got.bgra.as_chunks::<4>().0;
        let hidden = o.hidden_under();
        let is_hidden = |x: i32, y: i32| hidden.iter().any(|h| h.contains(Point { x, y }));
        let mut beyond = 0;
        for (i, (&g, &orig)) in got_px.iter().zip(pic_px).enumerate() {
            let (x, y) = ((i % w_usize) as i32, (i / w_usize) as i32);
            let painted = g != orig;
            let hid = is_hidden(x, y);
            assert!(!painted || hid, "{o:?} paints {x},{y}");
            beyond += u32::from(hid && !painted);
        }
        let count = hidden.iter().map(|h| h.width() * h.height()).sum::<u32>();
        // A turned shape's strips go in steps along it, which shows most on a thin one.
        let turned = matches!(&o, Object::Shape(s) if s.angle != 0.0);
        let most = if turned { 50 } else { 15 };
        assert!(
            beyond * 100 < count * most,
            "{o:?}: {beyond} of {count} not painted"
        );
    }
}

/// A black box shows no part of what is under a pixel its edge runs through.
#[test]
fn a_black_boxs_edge_is_black_too() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 40, h: 30 };
    let mut picture = Bitmap::new(size);
    picture.bgra.fill(255);
    let mut d = Document::new(size);
    d.add(Object::Redaction(Redaction {
        rect: RectF {
            left: 10.7,
            top: 8.2,
            right: 25.25,
            bottom: 20.5,
        },
    }));
    let all = Region::Rect(Rect {
        left: 0,
        top: 0,
        right: 40,
        bottom: 30,
    });
    let got = flatten(&r, &picture, &d, Point { x: 0, y: 0 }, &all).unwrap();
    for y in 0..30 {
        for x in 0..40 {
            let inside = (10..26).contains(&x) && (8..21).contains(&y);
            let want = if inside { [0, 0, 0, 255] } else { WHITE };
            assert_eq!(got.pixel(x, y), Some(want), "{x},{y}");
        }
    }
}

fn stroke(points: Vec<PointF>, color: Color, width: f32, highlighter: bool) -> Object {
    Object::Stroke(Stroke {
        points: points.into(),
        color,
        width,
        highlighter,
    })
}

fn doc(size: Size, objects: Vec<Object>) -> Document {
    let mut d = Document::new(size);
    for o in objects {
        d.add(o);
    }
    d
}

/// The document painted whole on white.
fn paint(
    r: &Renderer,
    d: &Document,
    in_progress: Option<&Object>,
    view: ViewTransform,
    size: Size,
) -> Bitmap {
    let mut t = r.offscreen(size).unwrap();
    let mut pt = t.begin().unwrap();
    pt.clear(WHITE);
    paint_document(&mut pt, None, d, in_progress, None, view);
    pt.finish().unwrap();
    t.read_back().unwrap()
}

fn zigzag(x0: f32, y0: f32, n: usize, step: f32, amp: f32) -> Vec<PointF> {
    (0..n)
        .map(|i| {
            p(
                x0 + i as f32 * step,
                y0 + if i % 2 == 0 { 0.0 } else { amp },
            )
        })
        .collect()
}

#[test]
fn pen_widths() {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut objects = Vec::new();
    for (i, w) in [2.0, 4.0, 8.0].into_iter().enumerate() {
        let y = 20.0 + i as f32 * 40.0;
        objects.push(stroke(zigzag(10.0, y, 8, 12.0, 14.0), RED, w, false));
        objects.push(stroke(zigzag(120.0, y, 8, 12.0, 14.0), BLUE, w, false));
    }
    objects.push(stroke(
        vec![p(230.0, 30.0), p(230.0, 30.0)],
        RED,
        8.0,
        false,
    ));
    let size = Size { w: 240, h: 140 };
    let b = paint(&r, &doc(size, objects), None, ViewTransform::IDENTITY, size);
    assert_picture("draw-pen", &b);
}

#[test]
fn highlighter_does_not_darken_on_itself() {
    let r = Renderer::new(Backend::Software).unwrap();
    let x = stroke(
        vec![p(10.0, 10.0), p(90.0, 90.0), p(90.0, 10.0), p(10.0, 90.0)],
        YELLOW,
        16.0,
        true,
    );
    let size = Size { w: 100, h: 100 };
    let b = paint(&r, &doc(size, vec![x]), None, ViewTransform::IDENTITY, size);
    let crossing = b.pixel(50, 50).unwrap();
    let single = b.pixel(30, 30).unwrap();
    assert_eq!(crossing, single);
    assert_ne!(single, WHITE);
}

#[test]
fn highlighter_is_see_through() {
    let r = Renderer::new(Backend::Software).unwrap();
    let h = stroke(vec![p(0.0, 50.0), p(100.0, 50.0)], YELLOW, 16.0, true);
    let size = Size { w: 100, h: 100 };
    let b = paint(&r, &doc(size, vec![h]), None, ViewTransform::IDENTITY, size);
    // 40 % yellow over white: blue goes down to about 60 %, red and green stay near full.
    let [bl, g, rd, a] = b.pixel(50, 50).unwrap();
    assert_eq!(a, 255);
    assert!((150..=156).contains(&bl), "blue {bl}");
    assert!(g > 240 && rd > 250, "{g} {rd}");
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

#[test]
fn shapes() {
    let r = Renderer::new(Backend::Software).unwrap();
    let objects = vec![
        shape(ShapeKind::Rectangle, p(10.0, 10.0), p(70.0, 50.0), None),
        shape(
            ShapeKind::Rectangle,
            p(160.0, 50.0),
            p(90.0, 10.0),
            Some(BLUE),
        ),
        shape(ShapeKind::Oval, p(10.0, 70.0), p(70.0, 110.0), None),
        shape(ShapeKind::Oval, p(90.0, 70.0), p(160.0, 110.0), Some(BLUE)),
        shape(ShapeKind::Line, p(10.0, 130.0), p(70.0, 170.0), None),
        shape(ShapeKind::Arrow, p(90.0, 170.0), p(160.0, 130.0), None),
        shape(ShapeKind::Arrow, p(180.0, 20.0), p(180.0, 160.0), None),
    ];
    let size = Size { w: 200, h: 180 };
    let b = paint(&r, &doc(size, objects), None, ViewTransform::IDENTITY, size);
    assert_picture("draw-shapes", &b);
}

#[test]
fn redaction_is_opaque_black() {
    let r = Renderer::new(Backend::Software).unwrap();
    let box_ = Object::Redaction(Redaction {
        rect: RectF {
            left: 10.0,
            top: 10.0,
            right: 30.0,
            bottom: 20.0,
        },
    });
    let size = Size { w: 40, h: 30 };
    let b = paint(
        &r,
        &doc(size, vec![box_]),
        None,
        ViewTransform::IDENTITY,
        size,
    );
    for (x, y) in [(10, 10), (20, 15), (29, 19)] {
        assert_eq!(b.pixel(x, y), Some([0, 0, 0, 255]), "{x},{y}");
    }
    assert_eq!(b.pixel(9, 15), Some(WHITE));
    assert_eq!(b.pixel(30, 15), Some(WHITE));
}

#[test]
fn view_transform_scales() {
    let r = Renderer::new(Backend::Software).unwrap();
    let line = stroke(vec![p(10.0, 20.0), p(20.0, 20.0)], RED, 2.0, false);
    let size = Size { w: 60, h: 60 };
    let view = ViewTransform {
        scale: 2.0,
        offset: p(0.0, 0.0),
    };
    let b = paint(
        &r,
        &doc(Size { w: 30, h: 30 }, vec![line]),
        None,
        view,
        size,
    );
    let red = [0x24, 0x12, 0xe8, 255];
    for x in [20, 30, 39] {
        assert_eq!(b.pixel(x, 39), Some(red), "x {x}");
    }
    assert_eq!(b.pixel(46, 39), Some(WHITE));
    assert_eq!(b.pixel(14, 39), Some(WHITE));
}

#[test]
fn to_target_rounds_outwards_with_a_pixel_for_smoothing() {
    let v = ViewTransform {
        scale: 1.5,
        offset: p(1.0, 2.0),
    };
    let t = v.to_target(RectF {
        left: 0.2,
        top: 0.0,
        right: 1.0,
        bottom: 2.0,
    });
    // 1.3..2.5 across, 2.0..5.0 down, outwards, then one pixel more each side.
    assert_eq!(
        t,
        Rect {
            left: 0,
            top: 1,
            right: 4,
            bottom: 6
        }
    );
}

/// 60 000 points, 2 px apart, back and forth across 1000 x 600.
fn long_stroke() -> Object {
    let points = (0..60_000)
        .map(|i| {
            let row = i / 500;
            let col = i % 500;
            let x = if row % 2 == 0 { col } else { 499 - col };
            p(x as f32 * 2.0, row as f32 * 5.0)
        })
        .collect();
    stroke(points, RED, 4.0, false)
}

/// A long stroke repainted whole (undo, zoom) draws from the chunks it keeps, made once; a
/// repaint clipped to a small area (what drawing costs per frame) draws only the chunks
/// there. Counted, not timed: without the kept chunks a whole repaint took about 25 ms.
#[test]
fn a_long_stroke_repaints_from_kept_chunks_and_a_clip_draws_only_its_own() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 1000, h: 600 };
    let d = doc(size, vec![long_stroke()]);
    let mut t = r.offscreen(size).unwrap();
    let chunks = 59_999_usize.div_ceil(snip_draw::INK_CHUNK);
    for _ in 0..3 {
        let mut pt = t.begin().unwrap();
        pt.clear(WHITE);
        paint_document(&mut pt, None, &d, None, None, ViewTransform::IDENTITY);
        pt.finish().unwrap();
    }
    assert_eq!(
        t.ink_chunk_counts(),
        (chunks, 3 * chunks),
        "made once, drawn whole"
    );
    let near = RectF {
        left: 500.0,
        top: 300.0,
        right: 520.0,
        bottom: 320.0,
    };
    let mut pt = t.begin().unwrap();
    pt.clip(near, |pt| {
        pt.fill_rect(near, WHITE);
        paint_document(pt, None, &d, None, None, ViewTransform::IDENTITY);
    });
    pt.finish().unwrap();
    let (made, drawn) = t.ink_chunk_counts();
    let clipped = drawn - 3 * chunks;
    assert_eq!(made, chunks, "nothing made again");
    assert!(
        (1..=10).contains(&clipped),
        "{clipped} of {chunks} chunks drawn for a 20 x 20 clip"
    );
}

/// Zooming within one power of two (the wheel's steps, a zoom gliding) repaints a drawing
/// from the chunks it keeps; only a zoom past one makes them again, finer going in. Counted,
/// not timed: made again at each zoom step, 200 strokes cost about 30 ms a step.
#[test]
fn zooming_within_a_power_of_two_keeps_the_ink_chunks() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 1000, h: 600 };
    let d = doc(size, vec![long_stroke()]);
    let mut t = r.offscreen(size).unwrap();
    let chunks = 59_999_usize.div_ceil(snip_draw::INK_CHUNK);
    let at = |t: &mut snip_render::Target, scale: f32| {
        let mut pt = t.begin().unwrap();
        pt.clear(WHITE);
        let view = ViewTransform {
            scale,
            offset: PointF { x: 0.0, y: 0.0 },
        };
        paint_document(&mut pt, None, &d, None, None, view);
        pt.finish().unwrap();
        t.ink_chunk_counts().0
    };
    assert_eq!(at(&mut t, 0.55), chunks);
    for scale in [0.6, 0.75, 0.9, 1.0] {
        assert_eq!(at(&mut t, scale), chunks, "made again at {scale}");
    }
    assert_eq!(at(&mut t, 1.1), 2 * chunks, "finer past 100 %");
    assert_eq!(at(&mut t, 1.8), 2 * chunks, "made again at 1.8");
}

/// A tight turn is stroked from the original path at every zoom. Moving it to the new
/// scale needs neither a follow-up frame nor another path on the next exact paint.
#[test]
fn tight_turns_are_already_exact_while_zooming() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 240, h: 160 };
    let turn = vec![p(10.0, 20.0), p(12.0, 20.0), p(12.0, 22.0), p(60.0, 32.0)];
    let d = doc(
        size,
        vec![
            stroke(turn.clone(), RED, 4.0, false),
            stroke(turn, YELLOW, 8.0, true),
        ],
    );
    let paint = |t: &mut snip_render::Target, scale, budget| {
        t.limit_ink(budget);
        let mut pt = t.begin().unwrap();
        pt.clear(WHITE);
        let offset = p(0.0, 0.0);
        paint_document(
            &mut pt,
            None,
            &d,
            None,
            None,
            ViewTransform { scale, offset },
        );
        pt.finish().unwrap();
        assert!(!t.ink_stood_in(), "already exact at {scale}");
        assert_eq!(t.ink_chunk_counts().0, 2, "made again at {scale}");
    };
    let mut t = r.offscreen(size).unwrap();
    paint(&mut t, 0.95, None);
    for scale in [1.1, 2.2, 0.9, 0.45, 1.05] {
        paint(&mut t, scale, Some(0));
        let mut exact = r.offscreen(size).unwrap();
        paint(&mut exact, scale, None);
        assert!(t.read_back().unwrap() == exact.read_back().unwrap());
        paint(&mut t, scale, None);
    }
}

/// A frame that follows a zoom past a power of two makes only the few chunks it is told to
/// and draws the others as it kept them; once none stands in, the pixels are those of a
/// target that never saw another scale. Counted, not timed: all made in one frame, 100
/// chunks held the window's thread for 30 ms.
#[test]
fn a_zoom_past_a_power_of_two_makes_a_few_ink_chunks_a_frame() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 400, h: 300 };
    let wave = |k: usize| {
        let at = |i: usize| {
            let a = i as f32 * 0.12;
            p(10.0 + i as f32 * 0.7, 8.0 + k as f32 * 6.0 + 5.0 * a.sin())
        };
        stroke((0..150).map(at).collect(), RED, 3.0, k % 3 == 1)
    };
    let mut d = doc(size, (0..20).map(wave).collect());
    let paint_at = |t: &mut snip_render::Target, d: &Document, scale: f32| {
        let mut pt = t.begin().unwrap();
        pt.clear(WHITE);
        let offset = p(0.0, 0.0);
        paint_document(
            &mut pt,
            None,
            d,
            None,
            None,
            ViewTransform { scale, offset },
        );
        pt.finish().unwrap();
        t.ink_chunk_counts().0
    };
    let mut t = r.offscreen(size).unwrap();
    let mut made = paint_at(&mut t, &d, 2.0);
    let chunks = made;
    assert!(chunks >= 20, "{chunks} chunks");
    // A blur whose result is kept: what it reads must not be a stand-in.
    d.add(Object::Blur(Blur {
        rect: RectF {
            left: 20.0,
            top: 20.0,
            right: 60.0,
            bottom: 50.0,
        },
        look: BlurLook::Blur,
        strength: 3,
    }));
    paint_at(&mut t, &d, 2.0);
    made = t.ink_chunk_counts().0;
    let mut frames = 0;
    loop {
        t.limit_ink(Some(3));
        let now = paint_at(&mut t, &d, 2.2);
        assert!(now - made <= 3, "frame {frames} made {}", now - made);
        made = now;
        frames += 1;
        if !t.ink_stood_in() {
            break;
        }
        assert!(frames <= chunks, "never done");
    }
    assert_eq!(frames, chunks.div_ceil(3), "as few frames as that takes");
    let mut fresh = r.offscreen(size).unwrap();
    paint_at(&mut fresh, &d, 2.2);
    assert!(
        t.read_back().unwrap() == fresh.read_back().unwrap(),
        "not the pixels of ink made for this scale"
    );
}

#[test]
fn a_drawn_stroke_s_points_are_read_once_however_often_it_is_painted() {
    // A frame's cost does not grow with the points drawn.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 1000, h: 600 };
    let d = doc(size, vec![long_stroke(), long_stroke()]);
    let mut t = r.offscreen(size).unwrap();
    for _ in 0..3 {
        let mut pt = t.begin().unwrap();
        pt.clear(WHITE);
        paint_document(&mut pt, None, &d, None, None, ViewTransform::IDENTITY);
        pt.finish().unwrap();
    }
    assert_eq!(t.ink_summaries_made(), 2);
}

#[test]
fn a_stroke_being_drawn_keeps_only_its_finished_chunks() {
    // Nothing piles up while the last chunk grows. Its points
    // change on each move, so it is stroked plainly, not tessellated and kept: making a
    // tessellation took 2-3 ms now and then (a graphics allocation), and
    // 2-10 ms each move on a scribble.
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 300, h: 120 };
    let mut d = Document::new(size);
    let mut tools = ToolState::new(default_style());
    tools.set_tool(Tool::Pen);
    let mut t = r.offscreen(size).unwrap();
    tools.on_input(&mut d, Input::Down(p(10.0, 60.0)), Mods::default());
    for i in 1..=1000 {
        let a = i as f32 * 0.07;
        let at = p(10.0 + i as f32 * 0.25, 60.0 + 40.0 * a.sin());
        tools.on_input(&mut d, Input::Move(at), Mods::default());
        let mut pt = t.begin().unwrap();
        pt.clear(WHITE);
        paint_document(
            &mut pt,
            None,
            &d,
            tools.in_progress(),
            None,
            ViewTransform::IDENTITY,
        );
        pt.finish().unwrap();
        let points = match tools.in_progress() {
            Some(Object::Stroke(s)) => s.points.len(),
            _ => 0,
        };
        // A chunk is finished once it has all its segments.
        let finished = (points - 1) / snip_draw::INK_CHUNK;
        let kept = t.kept().1;
        assert!(
            kept <= finished,
            "move {i}: {kept} kept for {finished} finished chunks"
        );
    }
}

#[test]
fn partial_paint_matches_full_paint() {
    let r = Renderer::new(Backend::Software).unwrap();
    // Just long enough for two ink chunks completed during the stroke and a third ending
    // it (each is repainted whole once, when complete, and the
    // last at the end). Every move paints, so each adds a point: a step of 1.2 px along
    // loops of radius 20 drifting right, which keeps the repainted chunks small.
    let moves = 2 * snip_draw::INK_CHUNK + 16;
    let size = Size { w: 200, h: 120 };
    let view = ViewTransform::IDENTITY;
    for tool in [Tool::Pen, Tool::Highlighter] {
        let mut d = Document::new(size);
        let mut tools = ToolState::new(default_style());
        tools.set_tool(tool);
        let mut t = r.offscreen(size).unwrap();
        let mut pt = t.begin().unwrap();
        pt.clear(WHITE);
        pt.finish().unwrap();
        let mut inputs = vec![Input::Down(p(10.0, 60.0))];
        for i in 1..=moves {
            let a = i as f32 * 0.06;
            inputs.push(Input::Move(p(
                30.0 - 20.0 * a.cos() + i as f32 * 0.1,
                60.0 + 20.0 * a.sin(),
            )));
        }
        inputs.push(Input::Up(p(190.0, 60.0)));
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
        let points = match d.objects().next() {
            Some((_, Object::Stroke(s))) => s.points.len(),
            _ => 0,
        };
        assert!(points > 2 * snip_draw::INK_CHUNK, "{points} points");
        let parts = t.read_back().unwrap();
        let whole = paint(&r, &d, None, view, size);
        let diffs: Vec<_> = (0..size.h)
            .flat_map(|y| (0..size.w).map(move |x| (x, y)))
            .filter(|&(x, y)| parts.pixel(x, y) != whole.pixel(x, y))
            .map(|(x, y)| (x, y, parts.pixel(x, y), whole.pixel(x, y)))
            .collect();
        assert!(
            diffs.is_empty(),
            "{tool:?}: {} pixels differ from the whole painting, first {:?}",
            diffs.len(),
            &diffs[..diffs.len().min(6)]
        );
    }
}

/// An undo or redo repaints what its step drew and the blurs that show it, not the whole
/// picture: painted over the frame before, those parts give the whole painting's pixels, and
/// strokes elsewhere are not drawn. Counted, not timed: redrawing 200 strokes for one small
/// blur undone took about 30 ms when the graphics driver had to make room for them.
#[test]
fn undo_and_redo_repaint_only_what_their_step_changed() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 640, h: 400 };
    let mut picture = Bitmap::new(size);
    for (i, px) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % size.w, i as u32 / size.w);
        *px = [(x * 7) as u8, (y * 5) as u8, (x * y) as u8, 255];
    }
    let image = r.image(&picture).unwrap();
    let show = |pt: &mut snip_render::Painter<'_>, d: &Document, area: RectF| {
        pt.clip(area, |pt| {
            let all = Rect {
                left: 0,
                top: 0,
                right: size.w as i32,
                bottom: size.h as i32,
            };
            pt.bitmap(&image, all, RectF::from(all));
            let backing = Backing {
                image: &image,
                origin: Point { x: 0, y: 0 },
            };
            paint_document(pt, Some(&backing), d, None, None, ViewTransform::IDENTITY);
        });
    };
    let everything = RectF {
        left: 0.0,
        top: 0.0,
        right: size.w as f32,
        bottom: size.h as f32,
    };
    let line = |x: f32, y: f32| stroke(zigzag(x, y, 40, 3.0, 12.0), RED, 4.0, false);
    let blur = |look, x: f32, y: f32| {
        Object::Blur(Blur {
            rect: RectF {
                left: x,
                top: y,
                right: x + 90.0,
                bottom: y + 50.0,
            },
            look,
            strength: 5,
        })
    };
    // Far from every step below: never to be drawn again.
    let far: Vec<Object> = (0..12)
        .map(|i| line(500.0, 20.0 + i as f32 * 30.0))
        .collect();
    let mut d = doc(size, far);
    let under = d.add(line(30.0, 40.0));
    let front = d.add(blur(BlurLook::Blur, 60.0, 30.0));
    d.add(blur(BlurLook::Pixelate, 130.0, 50.0));
    d.replace(under, line(40.0, 60.0));
    d.reorder(front, true);
    let two = d.add_many([line(20.0, 200.0), line(200.0, 300.0)]);
    d.remove(under);
    d.remove_many(&two);
    let steps = 8;

    let mut tools = ToolState::new(default_style());
    let mut t = r.offscreen(size).unwrap();
    let mut pt = t.begin().unwrap();
    show(&mut pt, &d, everything);
    pt.finish().unwrap();
    for (k, back) in std::iter::repeat_n(true, steps)
        .chain(std::iter::repeat_n(false, steps))
        .enumerate()
    {
        let effect = if back {
            tools.undo(&mut d)
        } else {
            tools.redo(&mut d)
        };
        assert_eq!(effect, snip_draw::Effect::Changed, "step {k}");
        let parts: Vec<RectF> = tools
            .changed_areas()
            .map(|a| RectF::from(ViewTransform::IDENTITY.to_target(a)))
            .collect();
        let before = t.ink_chunk_counts().1;
        for part in parts {
            assert!(part.right < 480.0, "step {k} repaints {part:?}");
            let mut pt = t.begin().unwrap();
            show(&mut pt, &d, part);
            pt.finish().unwrap();
        }
        let drawn = t.ink_chunk_counts().1 - before;
        assert!(drawn <= 8, "step {k} drew {drawn} chunks");
        let mut whole = r.offscreen(size).unwrap();
        let mut pt = whole.begin().unwrap();
        show(&mut pt, &d, everything);
        pt.finish().unwrap();
        assert!(
            t.read_back().unwrap() == whole.read_back().unwrap(),
            "step {k}: its parts do not give the whole painting"
        );
    }
}

/// The corner handles grow with the display's scale, whatever the zoom.
#[test]
fn selection_handles_follow_the_display_scale() {
    let r = Renderer::new(Backend::Software).unwrap();
    let accent = [0xd4, 0x78, 0x00, 255];
    for (zoom, scale, radius) in [(1.0, 1.0, 5), (1.0, 2.0, 10), (2.0, 1.0, 5), (0.5, 2.0, 10)] {
        let at = |v: f32| v / zoom;
        let o = shape(
            ShapeKind::Rectangle,
            p(at(40.0), at(80.0)),
            p(at(120.0), at(130.0)),
            None,
        );
        let mut t = r.offscreen(Size { w: 160, h: 160 }).unwrap();
        let mut pt = t.begin().unwrap();
        pt.clear(WHITE);
        let view = ViewTransform {
            scale: zoom,
            ..ViewTransform::IDENTITY
        };
        paint_selection_frame(&mut pt, &o, view, accent, scale / zoom);
        pt.finish().unwrap();
        let shown = t.read_back().unwrap();
        // Along the row of the top left corner: the ring's middle, and white well past it.
        assert_eq!(shown.pixel(40 - radius, 80), Some(accent), "{zoom} {scale}");
        assert_eq!(
            shown.pixel(40 - radius - 4, 80),
            Some(WHITE),
            "{zoom} {scale}"
        );
    }
}

#[test]
fn selection_frame() {
    let r = Renderer::new(Backend::Software).unwrap();
    let rect = shape(ShapeKind::Rectangle, p(20.0, 20.0), p(80.0, 60.0), None);
    let arrow = shape(ShapeKind::Arrow, p(110.0, 70.0), p(170.0, 20.0), None);
    let size = Size { w: 190, h: 90 };
    let d = doc(size, vec![rect.clone(), arrow.clone()]);
    let mut t = r.offscreen(size).unwrap();
    let mut pt = t.begin().unwrap();
    pt.clear(WHITE);
    paint_document(&mut pt, None, &d, None, None, ViewTransform::IDENTITY);
    let accent = [0xd4, 0x78, 0x00, 255];
    paint_selection_frame(&mut pt, &rect, ViewTransform::IDENTITY, accent, 1.0);
    paint_selection_frame(&mut pt, &arrow, ViewTransform::IDENTITY, accent, 1.0);
    pt.finish().unwrap();
    assert_picture("draw-selection", &t.read_back().unwrap());
}
