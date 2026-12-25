//! What a large blur and pixelate cost while drawn, resized and moved, and in what goes out,
//! at 4K on the graphics card: run by hand, provisional.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::time::Instant;

use snip_draw::{Blur, BlurLook, Color, Document, Object, Shape, ShapeKind};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use snip_render::{Backend, Backing, Renderer, ViewTransform, flatten, paint_document};

const PICTURE: Size = Size { w: 3840, h: 2160 };
const FRAMES: usize = 120;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn blur(look: BlurLook, left: f32, top: f32, right: f32, bottom: f32) -> Object {
    Object::Blur(Blur {
        rect: RectF {
            left,
            top,
            right,
            bottom,
        },
        look,
        strength: 5,
    })
}

#[test]
#[ignore = "measure: run by hand on the graphics card"]
fn measure_a_large_blur_and_pixelate() {
    let r = Renderer::new(Backend::Hardware).unwrap();
    let mut base = Bitmap::new(PICTURE);
    for (i, px) in base.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i * 7) as u8, (i >> 5) as u8, (i >> 11) as u8, 255]);
    }
    let image = r.image(&base).unwrap();
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    // The whole picture in an editor's window.
    let window = Size { w: 1920, h: 1080 };
    let view = ViewTransform {
        scale: 0.5,
        offset: PointF { x: 0.0, y: 0.0 },
    };
    let empty = Document::new(PICTURE);
    for look in [BlurLook::Blur, BlurLook::Pixelate] {
        type Step = fn(BlurLook, f32) -> Object;
        let drawn: Step =
            |look, k| blur(look, 100.0, 100.0, 1200.0 + 2500.0 * k, 700.0 + 1400.0 * k);
        let moved: Step = |look, k| {
            let (x, y) = (100.0 + 1200.0 * k, 100.0 + 500.0 * k);
            blur(look, x, y, x + 2400.0, y + 1400.0)
        };
        let small: Step = |look, k| {
            let (x, y) = (100.0 + 3000.0 * k, 100.0 + 1700.0 * k);
            blur(look, x, y, x + 400.0, y + 120.0)
        };
        for (label, step) in [("drawn", drawn), ("moved", moved), ("small", small)] {
            let mut cpu = Vec::new();
            let mut all = Vec::new();
            for _ in 0..5 {
                let mut t = r.offscreen(window).unwrap();
                let _ = t.read_back().unwrap();
                let start = Instant::now();
                for f in 0..FRAMES {
                    let o = step(look, f as f32 / FRAMES as f32);
                    let from = Instant::now();
                    let mut p = t.begin().unwrap();
                    paint_document(&mut p, Some(&backing), &empty, Some(&o), None, view);
                    p.finish().unwrap();
                    cpu.push(from.elapsed().as_secs_f64() * 1000.0);
                }
                // Waits for the card.
                let _ = t.read_back().unwrap();
                all.push(start.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64);
            }
            eprintln!(
                "MEASURE {look:?} {label}: thread {:.3} ms, with the card {:.3} ms a frame",
                median(cpu),
                median(all)
            );
        }
        let mut doc = Document::new(PICTURE);
        doc.add(blur(look, 0.0, 0.0, 3840.0, 2160.0));
        // A thin line alone goes the same way, through the graphics card.
        let mut line = Document::new(PICTURE);
        line.add(Object::Shape(Shape {
            kind: ShapeKind::Line,
            a: PointF { x: 10.0, y: 10.0 },
            b: PointF { x: 90.0, y: 10.0 },
            outline: Color {
                r: 255,
                g: 0,
                b: 0,
                a: 255,
            },
            width: 2.0,
            fill: None,
            angle: 0.0,
        }));
        let mut little = Document::new(PICTURE);
        little.add(blur(look, 500.0, 500.0, 900.0, 620.0));
        let out = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        });
        let times = |doc: &Document| {
            let mut v = Vec::new();
            for _ in 0..12 {
                let t = Instant::now();
                let _ = flatten(&r, &base, doc, Point { x: 0, y: 0 }, &out).unwrap();
                v.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            median(v)
        };
        eprintln!(
            "MEASURE {look:?} out: whole picture {:.2} ms, 400 x 120 {:.2} ms, only a line {:.2} ms",
            times(&doc),
            times(&little),
            times(&line)
        );
    }
}
