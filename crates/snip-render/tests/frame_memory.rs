//! What a framed picture costs in memory, and what happens when a part of it is refused.
//!
//! A test binary of its own: it counts every allocation of the process.

// Test helpers outside `#[test]` functions unwrap too.
#![expect(
    clippy::unwrap_used,
    reason = "the memory test needs a valid wallpaper before it can count allocations"
)]

use snip_draw::Document;
use snip_draw::frame::{Background, Frame};
use snip_geometry::frame::{
    Ratio, Shape,
    wallpaper::{Position, Wallpaper},
};
use snip_geometry::{Bitmap, Rect, Size};
use snip_render::frame::{Picture, Prepared, preview};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, PoisonError};

struct Meter;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
/// The next allocation of this size is refused.
static REFUSED: AtomicUsize = AtomicUsize::new(0);
/// Every size of a working buffer seen, in the order of first use.
static SIZES: [AtomicUsize; 64] = [const { AtomicUsize::new(0) }; 64];

// SAFETY: every call goes to the system allocator unchanged, or returns null.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let n = l.size();
        if (4096..1 << 20).contains(&n) {
            if REFUSED.compare_exchange(n, 0, SeqCst, SeqCst).is_ok() {
                return std::ptr::null_mut();
            }
            for size in &SIZES {
                match size.compare_exchange(0, n, SeqCst, SeqCst) {
                    Err(seen) if seen != n => {}
                    _ => break,
                }
            }
        }
        // SAFETY: the caller keeps the contract of `alloc`.
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            PEAK.fetch_max(LIVE.fetch_add(n, SeqCst) + n, SeqCst);
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), SeqCst);
        // SAFETY: the caller keeps the contract of `dealloc`.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static METER: Meter = Meter;

/// The counters are the process's: one test at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const TIGHT: Shape = Shape {
    space: 0,
    corners: 0,
    shadow: 0,
    ratio: Ratio::Auto,
};

fn bounds(s: Size) -> Rect {
    Rect {
        left: 0,
        top: 0,
        right: s.w as i32,
        bottom: s.h as i32,
    }
}

fn sample(w: u32, h: u32, alpha: u8) -> Bitmap {
    let mut b = Bitmap::new(Size { w, h });
    for (i, p) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *p = [(i % 71) as u8, (i % 95) as u8, (i % 32) as u8, alpha];
    }
    b
}

fn framed(blur: u8, shape: Shape) -> Frame {
    let image = sample(299, 173, 255);
    let area = bounds(image.size);
    let image = Wallpaper::new(area, area, Position::Fill, [0; 3], Some(image)).unwrap();
    Frame {
        background: Background::Wallpaper {
            image: Arc::new(image),
            blur,
        },
        shape,
    }
}

fn native(frame: &Frame, source: &Bitmap) -> Option<Bitmap> {
    let doc = Document::new(source.size);
    let crop = bounds(source.size);
    Prepared::new(frame, &doc, crop, Picture::Finished(source))?.render()
}

fn peak<T>(draw: impl FnOnce() -> T) -> usize {
    let start = LIVE.load(SeqCst);
    PEAK.store(start, SeqCst);
    drop(draw());
    PEAK.load(SeqCst) - start
}

#[test]
fn a_wallpaper_takes_no_more_memory_than_one_thread_did() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    // Start the helpers, so their stacks and queues are not counted.
    snip_win::split_background(16, &|_| {});
    // Size, alpha, blur, shape, and the peak bytes on one thread before the
    // work was shared: in full, and fitted into half the size as for a pin.
    let cases = [
        (16_360, 17, 255, 13, TIGHT, 3_799_456, 3_245_152),
        (16_360, 17, 100, 13, TIGHT, 3_799_456, 3_245_152),
        (
            16_256,
            97,
            255,
            13,
            Shape::default(),
            27_948_682,
            15_735_850,
        ),
        (
            16_256,
            97,
            100,
            13,
            Shape::default(),
            27_948_682,
            15_735_850,
        ),
        (
            2560,
            1440,
            255,
            13,
            Shape::default(),
            33_369_098,
            20_543_594,
        ),
        (10, 65_536, 255, 14, TIGHT, 4_981_672, 3_015_792),
        (400, 16_384, 255, 16, TIGHT, 33_272_420, 13_619_620),
        (
            128,
            65_432,
            255,
            14,
            Shape::default(),
            77_789_269,
            21_603_061,
        ),
    ];
    let mut over = Vec::new();
    for (w, h, alpha, blur, shape, full, fitted) in cases {
        let (source, frame) = (sample(w, h, alpha), framed(blur, shape));
        let doc = Document::new(source.size);
        let half = Size { w: w / 2, h: h / 2 };
        let pin = || {
            Prepared::new(
                &frame,
                &doc,
                bounds(source.size),
                Picture::Finished(&source),
            )
            .and_then(|p| p.preview(half))
            .unwrap()
        };
        let peaks = [
            ("full", peak(|| native(&frame, &source).unwrap()), full),
            ("fitted", peak(pin), fitted),
        ];
        for (what, now, before) in peaks {
            if now > before + (4 << 20) {
                over.push((w, h, alpha, what, now, before));
            }
        }
    }
    assert!(over.is_empty(), "over by more than 4 MiB: {over:?}");
}

#[test]
fn a_refused_working_buffer_only_costs_time() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    // Large enough to split even the blur at half the size, and only the rest.
    let (large, source) = (sample(1101, 1003, 100), sample(601, 500, 100));
    let (soft, sharp) = (framed(14, TIGHT), framed(5, TIGHT));
    let paper = |f: &Frame, size| preview::paper(&f.background, size, None, size);
    let fitted = |f: &Frame| {
        let doc = Document::new(source.size);
        Prepared::new(f, &doc, bounds(source.size), Picture::Finished(&source))?
            .preview(Size { w: 30, h: 30 })
    };
    type Draw<'a> = &'a dyn Fn() -> Option<Bitmap>;
    let cases: [(&str, Draw<'_>); 5] = [
        ("native, blur 14", &|| native(&soft, &large)),
        ("native, blur 5", &|| native(&sharp, &source)),
        ("preview, blur 14", &|| paper(&soft, large.size)),
        ("preview, blur 5", &|| paper(&sharp, source.size)),
        ("fitted, blur 5", &|| fitted(&sharp)),
    ];
    for (name, draw) in cases {
        for size in &SIZES {
            size.store(0, SeqCst);
        }
        let expected = draw().unwrap();
        let sizes: Vec<_> = SIZES.iter().map(|s| s.load(SeqCst)).collect();
        let sizes: Vec<_> = sizes.into_iter().filter(|&n| n > 0).collect();
        assert!(!sizes.is_empty(), "{name}");
        let mut lost = Vec::new();
        for n in sizes {
            REFUSED.store(n, SeqCst);
            let result = draw();
            assert_eq!(REFUSED.swap(0, SeqCst), 0, "{name}: {n} not asked for");
            if result.as_ref() != Some(&expected) {
                lost.push((n, result.is_some()));
            }
        }
        assert!(
            lost.is_empty(),
            "{name}, bytes refused, got a picture: {lost:?}"
        );
    }
}
