//! Timings of an ordinary (4K) picture on the graphics card: run by hand, provisional.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::time::Instant;

use snip_geometry::{Bitmap, Rect, RectF, Size};
use snip_render::{Backend, Renderer};

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

#[test]
#[ignore = "measure: run by hand on the graphics card"]
fn measure_an_ordinary_picture() {
    let r = Renderer::new(Backend::Hardware).unwrap();
    let size = Size { w: 3840, h: 2160 };
    let mut b = Bitmap::new(size);
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i * 7) as u8, (i >> 5) as u8, (i >> 11) as u8, 255]);
    }
    let mut make = Vec::new();
    for _ in 0..40 {
        let t = Instant::now();
        let image = r.image(&b).unwrap();
        make.push(t.elapsed().as_secs_f64() * 1000.0);
        drop(image);
    }
    let image = r.image(&b).unwrap();
    let mut target = r.offscreen(Size { w: 1920, h: 1080 }).unwrap();
    let all = Rect {
        left: 0,
        top: 0,
        right: 3840,
        bottom: 2160,
    };
    let half = RectF {
        left: 0.0,
        top: 0.0,
        right: 1920.0,
        bottom: 1080.0,
    };
    let mut draw = Vec::new();
    for k in 0..400 {
        let t = Instant::now();
        let mut p = target.begin().unwrap();
        if k % 2 == 0 {
            p.bitmap(&image, all, half);
        } else {
            p.bitmap_quick(&image, all, half);
        }
        p.finish().unwrap();
        draw.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let _ = target.read_back().unwrap();
    eprintln!(
        "MEASURE ordinary make_ms={:.4} draw_ms={:.4}",
        median(make),
        median(draw[50..].to_vec())
    );
}
