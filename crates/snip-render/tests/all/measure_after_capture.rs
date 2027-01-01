//! Timings of the flattening after a capture (the automatic copy, Ctrl+C, the overlay's
//! copy of several monitors) on the graphics card, with how long each call holds the
//! calling (UI) thread and the process's peak commit: run by hand, one test per process,
//! provisional.

// Test helpers outside `#[test]` functions unwrap too.

use std::sync::Arc;
use std::time::{Duration, Instant};

use snip_draw::{Blur, BlurLook, Color, Document, Object, Shape, ShapeKind};
use snip_geometry::{Bitmap, Point, PointF, Rect, RectF, Region, Size};
use snip_render::{
    Backend, Flattening, Image, Renderer, flatten_image, start_flatten_image, start_flatten_parts,
};

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[repr(C)]
#[derive(Default)]
struct Counters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged: usize,
    quota_paged: usize,
    quota_peak_non_paged: usize,
    quota_non_paged: usize,
    pagefile: usize,
    peak_pagefile: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
}

/// (commit, peak commit) of this process in MB.
fn commit_mb() -> (f64, f64) {
    let mut c = Counters {
        cb: size_of::<Counters>() as u32,
        ..Counters::default()
    };
    // SAFETY: the pseudo handle of this process and a live, sized struct.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut c, c.cb) };
    (c.pagefile as f64 / 1e6, c.peak_pagefile as f64 / 1e6)
}

fn picture(size: Size) -> Arc<Bitmap> {
    let mut b = Bitmap::new(size);
    for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[(i * 7) as u8, (i >> 5) as u8, (i >> 11) as u8, 255]);
    }
    Arc::new(b)
}

fn arrow(size: Size, y: f32) -> Document {
    let mut doc = Document::new(size);
    doc.add(Object::Shape(Shape {
        kind: ShapeKind::Arrow,
        a: PointF { x: 100.0, y },
        b: PointF {
            x: 3000.0,
            y: y + 1500.0,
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
    doc
}

fn whole(size: Size) -> Region {
    Region::Rect(Rect {
        left: 0,
        top: 0,
        right: size.w as i32,
        bottom: size.h as i32,
    })
}

/// Polls `work` as the editor does (a look every millisecond), until the picture is in:
/// (longest call, all calls, polls, total from `t`).
fn drain(mut work: Flattening, t: Instant) -> (f64, f64, u32, f64, Bitmap) {
    let mut longest = 0f64;
    let mut held = 0f64;
    let mut polls = 0;
    loop {
        let c = Instant::now();
        let got = work.poll().unwrap();
        let call = ms(c);
        longest = longest.max(call);
        held += call;
        polls += 1;
        if let Some(b) = got {
            return (longest, held, polls, ms(t), b);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn auto_copy(label: &str, size: Size, doc: &Document, lazy: bool) {
    let r = Renderer::new(Backend::Hardware).unwrap();
    let pic = picture(size);
    let (base_mb, _) = commit_mb();
    let mut want: Option<Bitmap> = None;
    for round in 0..4 {
        let image: Image = if lazy {
            r.image_of(&pic).unwrap()
        } else {
            r.image(&pic).unwrap()
        };
        for pass in ["cold", "warm"] {
            let t = Instant::now();
            let work = start_flatten_image(
                &r,
                &pic,
                &image,
                doc,
                Point { x: 0, y: 0 },
                &whole(size),
                None,
            )
            .unwrap();
            let start = ms(t);
            let (longest, held, polls, total, flat) = drain(work, t);
            let blocked = start.max(longest);
            let (_, peak) = commit_mb();
            match &want {
                None => want = Some(flat),
                Some(w) => assert!(*w == flat, "the same pixels every time"),
            }
            eprintln!(
                "MEASURE {label} round={round} pass={pass} start_ms={start:.2} longest_poll_ms={longest:.2} \
                 ui_blocked_ms={blocked:.2} ui_total_ms={:.2} polls={polls} total_ms={total:.1} \
                 peak_commit_over_base_mb={:.0}",
                start + held,
                peak - base_mb
            );
        }
        let t = Instant::now();
        let flat =
            flatten_image(&r, &pic, &image, doc, Point { x: 0, y: 0 }, &whole(size)).unwrap();
        eprintln!("MEASURE {label} round={round} sync_flatten_ms={:.1}", ms(t));
        assert!(want.as_ref() == Some(&flat), "sync gives the same pixels");
    }
}

#[test]
#[ignore = "measure: times flattening on the GPU. Run `cargo test -p snip-render --features manual-benches --test all measure_after_capture::measure_auto_copy_tall -- --ignored --exact --nocapture`"]
fn measure_auto_copy_tall() {
    let size = Size { w: 3840, h: 30_000 };
    auto_copy("tall", size, &arrow(size, 14_000.0), true);
}

#[test]
#[ignore = "measure: times flattening on the GPU. Run `cargo test -p snip-render --features manual-benches --test all measure_after_capture::measure_auto_copy_4k -- --ignored --exact --nocapture`"]
fn measure_auto_copy_4k() {
    let size = Size { w: 3840, h: 2160 };
    auto_copy("4k", size, &arrow(size, 200.0), false);
}

#[test]
#[ignore = "measure: times flattening on the GPU. Run `cargo test -p snip-render --features manual-benches --test all measure_after_capture::measure_copy_two_monitors -- --ignored --exact --nocapture`"]
fn measure_copy_two_monitors() {
    let r = Renderer::new(Backend::Hardware).unwrap();
    let mon = Size { w: 3840, h: 2160 };
    let pics = [picture(mon), picture(mon)];
    let images: Vec<Image> = pics.iter().map(|p| r.image(p).unwrap()).collect();
    let all = Size { w: 7680, h: 2160 };
    let mut blurred = arrow(all, 200.0);
    blurred.add(Object::Blur(Blur {
        rect: RectF {
            left: 3000.0,
            top: 500.0,
            right: 4600.0,
            bottom: 1500.0,
        },
        look: BlurLook::Blur,
        strength: 10,
    }));
    let (base_mb, _) = commit_mb();
    for round in 0..4 {
        for (label, doc) in [
            ("two-arrow", arrow(all, 200.0)),
            ("two-blur", blurred.clone()),
        ] {
            let parts: Vec<(&Image, Point)> = vec![
                (&images[0], Point { x: 0, y: 0 }),
                (&images[1], Point { x: 3840, y: 0 }),
            ];
            let t = Instant::now();
            let work = start_flatten_parts(&r, &parts, &doc, &whole(all), None).unwrap();
            let start = ms(t);
            let (longest, held, polls, total, _) = drain(work, t);
            let (_, peak) = commit_mb();
            eprintln!(
                "MEASURE {label} round={round} start_ms={start:.2} longest_poll_ms={longest:.2} \
                 ui_blocked_ms={:.2} ui_total_ms={:.2} polls={polls} total_ms={total:.1} \
                 peak_commit_over_base_mb={:.0}",
                start.max(longest),
                start + held,
                peak - base_mb
            );
        }
    }
}
