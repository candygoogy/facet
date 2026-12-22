//! Timings of a scrolling capture's tall picture (3840 x 30,000) on the graphics card: run
//! by hand, provisional.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Instant;

use snip_draw::{Color, Document, Object, Shape, ShapeKind};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use snip_render::{Backend, Renderer, flatten_image};

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[test]
#[ignore = "measure: run by hand on the graphics card"]
fn measure_a_tall_picture() {
    let r = Renderer::new(Backend::Hardware).unwrap();
    let size = Size { w: 3840, h: 30_000 };
    let mut b = Bitmap::new(size);
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i * 7) as u8, (i >> 5) as u8, (i >> 11) as u8, 255]);
    }
    let picture = Arc::new(b);
    let mut target = r.offscreen(Size { w: 1920, h: 1080 }).unwrap();
    // The editor's first frame at its width fitted: the top 2160 rows at 50 %.
    let top = Rect {
        left: 0,
        top: 0,
        right: 3840,
        bottom: 2160,
    };
    let shown = RectF {
        left: 0.0,
        top: 0.0,
        right: 1920.0,
        bottom: 1080.0,
    };
    let mut frame = |image: &snip_render::Image, src: Rect| {
        let t = Instant::now();
        let mut p = target.begin().unwrap();
        p.bitmap(image, src, shown);
        p.finish().unwrap();
        let _ = target.read_back().unwrap();
        ms(t)
    };
    for round in 0..3 {
        let t = Instant::now();
        let lazy = r.image_of(&picture).unwrap();
        let make_lazy = ms(t);
        let first_lazy = frame(&lazy, top);
        let again = frame(&lazy, top);
        // Panning onto the second tile: made then.
        let lower = Rect {
            left: 0,
            top: 15_000,
            right: 3840,
            bottom: 17_160,
        };
        let onto_next = frame(&lazy, lower);
        let across = frame(&lazy, lower);
        drop(lazy);
        let t = Instant::now();
        let eager = r.image(&picture).unwrap();
        let make_eager = ms(t);
        let first_eager = frame(&eager, top);
        let mut doc = Document::new(size);
        doc.add(Object::Shape(Shape {
            kind: ShapeKind::Arrow,
            a: PointF {
                x: 100.0,
                y: 14_000.0,
            },
            b: PointF {
                x: 3000.0,
                y: 17_000.0,
            },
            outline: Color {
                r: 255,
                g: 0,
                b: 0,
                a: 255,
            },
            width: 8.0,
            fill: None,
            angle: 0.0,
        }));
        let all = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 30_000,
        });
        let t = Instant::now();
        let flat = flatten_image(&r, &picture, &eager, &doc, Point { x: 0, y: 0 }, &all).unwrap();
        let flatten_ms = ms(t);
        assert_eq!(flat.size, size);
        eprintln!(
            "MEASURE tall round={round} make_lazy_ms={make_lazy:.3} first_frame_lazy_ms={first_lazy:.2} \
             next_frame_ms={again:.2} pan_onto_tile2_ms={onto_next:.2} frame_across_cut_ms={across:.2} \
             make_all_tiles_ms={make_eager:.2} first_frame_all_made_ms={first_eager:.2} flatten_ms={flatten_ms:.1}"
        );
    }
}
