use super::*;
use snip_draw::{Blur, Redaction};
use snip_geometry::RectF;
use snip_geometry::frame::{
    Ratio, Shape,
    wallpaper::{Position, Wallpaper},
};
use std::cell::{Cell, RefCell};
use std::sync::Arc;

thread_local! {
    /// The shares of each piece of work this thread has split.
    static SPLITS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// The split, from 0, in which one share is to fail.
    static BROKEN: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Notes a split and names the share that must fail in it.
pub(super) fn next_split(count: usize) -> Option<usize> {
    let n = SPLITS.with_borrow_mut(|splits| {
        splits.push(count);
        splits.len() - 1
    });
    (BROKEN.get() == Some(n)).then_some(count / 2)
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn sample(w: u32, h: u32) -> Bitmap {
    let mut b = Bitmap::new(Size { w, h });
    for (i, p) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a = if i % 17 == 0 { 100 } else { 255 };
        *p = [(i % 71) as u8, (i % 95) as u8, (i % 32) as u8, a];
    }
    b
}

#[test]
fn fitted_lines_contribute_at_every_phase() {
    let frame = Frame {
        background: Background::None,
        shape: Shape {
            space: 0,
            shadow: 0,
            corners: 0,
            ratio: Ratio::Auto,
        },
    };
    let mut b = sample(128, 48);
    let doc = Document::new(b.size);
    for phase in 0..8 {
        for (i, p) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = if i % 8 == phase { 255 } else { 0 };
            *p = [v, v, v, 255];
        }
        let prep = Prepared::new(&frame, &doc, bounds(b.size), Picture::Finished(&b)).unwrap();
        let fit = prep.preview(Size { w: 16, h: 6 }).unwrap();
        assert_eq!(fit.pixel(5, 2), Some([32, 32, 32, 255]), "phase {phase}");
    }
}

#[test]
fn low_blur_preserves_detail_across_a_very_wide_wallpaper() {
    let monitor = rect(0, 0, 65536, 98);
    let stripes = Bitmap {
        size: Size { w: 2, h: 1 },
        bgra: vec![0, 0, 0, 255, 255, 255, 255, 255],
    };
    let image = Wallpaper::new(monitor, monitor, Position::Tile, [0; 3], Some(stripes)).unwrap();
    let wall = Wall::new(&image, Size { w: 65535, h: 96 }, 1).unwrap();
    let mut brush = Brush::default();
    let a = wall.at(&mut brush, 512.5, 50.5)[0];
    let b = wall.at(&mut brush, 513.5, 50.5)[0];
    assert!(
        a.abs_diff(b) > 100,
        "neighbouring stripes blurred to {a}, {b}"
    );
}

fn wallpaper(b: Bitmap, blur: u8) -> Background {
    let area = rect(0, 0, b.size.w as i32, b.size.h as i32);
    let image = Wallpaper::new(area, area, Position::Fill, [0, 0, 0], Some(b)).unwrap();
    Background::Wallpaper {
        image: Arc::new(image),
        blur,
    }
}

#[test]
fn shared_pixels_for_preview_tiles_and_painted_strips() {
    let source = sample(181, 105);
    let crop = rect(7, 13, 165, 99);
    let mut doc = Document::new(source.size);
    let strip = rect(7, 44, 165, 57);
    doc.add(snip_draw::Object::Redaction(Redaction {
        rect: strip.into(),
    }));
    let mut flat = source.crop(crop).unwrap();
    let black = Bitmap {
        size: strip.size(),
        bgra: [0, 0, 0, 255].repeat(158 * 13),
    };
    let start = (strip.top - crop.top) as usize * 158 * 4;
    flat.bgra[start..start + black.bgra.len()].copy_from_slice(&black.bgra);
    let strips = [(strip, black)];
    let looks = [
        Background::None,
        Background::Colour([10, 20, 30]),
        Background::Gradient(2),
        Background::Match(0),
        wallpaper(sample(110, 65), 0),
        wallpaper(sample(110, 65), 35),
    ];
    for background in looks {
        let frame = Frame {
            background,
            shape: Shape {
                ratio: Ratio::Standard,
                ..Shape::default()
            },
        };
        let native = Prepared::new(&frame, &doc, crop, Picture::Finished(&flat)).unwrap();
        let other = Prepared::new(
            &frame,
            &doc,
            crop,
            Picture::Rows {
                base: &source,
                strips: &strips,
            },
        )
        .unwrap();
        let full = native.render().unwrap();
        assert_eq!(native.preview(full.size).unwrap(), full);
        let reduced = other.preview(Size { w: 64, h: 64 }).unwrap();
        assert_eq!(reduced.size, Size { w: 64, h: 48 });
        for (x0, x1) in [(0, 47), (47, 132), (132, full.size.w as i32)] {
            for (y0, y1) in [(0, 42), (42, 71), (71, 178), (178, full.size.h as i32)] {
                let area = rect(x0, y0, x1, y1);
                assert_eq!(other.tile(area).unwrap(), full.crop(area).unwrap());
            }
        }
        let p = native.layout.picture();
        assert_eq!(
            full.pixel((p.left + 3) as u32, (p.top + 33) as u32),
            Some([0, 0, 0, 255])
        );
        if matches!(frame.background, Background::None) {
            assert_eq!(full.pixel(0, 0), Some([0; 4]));
            assert!(
                full.pixel((p.left - 1) as u32, (p.top + 50) as u32)
                    .unwrap()[3]
                    > 0
            );
            let interior = rect(p.left + 12, p.top, p.right - 12, p.bottom);
            assert_eq!(
                full.crop(interior),
                flat.crop(interior.translate(-p.left, -p.top))
            );
        } else {
            assert!(full.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        }
    }
}

#[test]
fn off_returns_the_same_buffer_without_validating_or_preparing_a_frame() {
    let input = sample(18, 9);
    let ptr = input.bgra.as_ptr();
    let b = compose(
        input,
        &Document::new(Size::default()),
        Rect::default(),
        None,
    )
    .unwrap();
    assert_eq!(ptr, b.bgra.as_ptr());
    assert_eq!(b, sample(18, 9));
}

#[test]
fn incomplete_redactions_and_invalid_views_fail_closed() {
    let base = sample(180, 120);
    let crop = rect(3, 5, 173, 104);
    let mut doc = Document::new(base.size);
    doc.add(snip_draw::Object::Blur(Blur {
        rect: RectF::from(rect(6, 7, 10, 14)),
        strength: 3,
        ..Blur::default()
    }));
    let frame = Frame {
        shape: Shape::default(),
        background: Background::Match(1),
    };
    assert!(
        Prepared::new(
            &frame,
            &doc,
            crop,
            Picture::Rows {
                base: &base,
                strips: &[]
            }
        )
        .is_none()
    );
    assert!(Prepared::new(&frame, &doc, crop, Picture::Finished(&base)).is_none());
    let layout = Layout::new(crop, frame.shape).unwrap();
    let origin = PointF { x: 13., y: -124. };
    for zoom in [0.125, 1., 1.5, 2., 4.] {
        let view = view(layout, origin, zoom);
        let point = PointF { x: 62., y: 18. };
        let drawn = view.point(point);
        assert_eq!(view.to_picture(drawn), point);
        assert_eq!(drawn.x, origin.x + (62. - 3. + 52.) * zoom);
    }
}

#[test]
fn maximum_rounding_and_shadow_do_not_break_tiny_pictures() {
    for w in 1..=4 {
        let b = sample(w, 1);
        let frame = Frame {
            background: Background::None,
            shape: Shape {
                corners: 32,
                shadow: 100,
                space: 0,
                ratio: Ratio::Auto,
            },
        };
        let doc = Document::new(b.size);
        let out = compose(b, &doc, rect(0, 0, w as i32, 1), Some(&frame)).unwrap();
        assert!(
            out.bgra
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] > 0 && p[..3].iter().all(|&b| b <= p[3]))
        );
    }
}

#[test]
fn every_swatch_and_blur_setting_has_native_pixels() {
    let source = sample(51, 37);
    let doc = Document::new(source.size);
    let crop = bounds(source.size);
    let mut prefix = Vec::new();
    let mut looks = (0..6)
        .map(Background::Gradient)
        .chain((0..3).map(Background::Match))
        .collect::<Vec<_>>();
    looks.extend([0, 1, 35, 100].map(|blur| wallpaper(sample(124, 92), blur)));
    for background in looks {
        let frame = Frame {
            background,
            shape: Shape {
                space: 16,
                shadow: 0,
                ..Shape::default()
            },
        };
        let paint = Prepared::new(&frame, &doc, crop, Picture::Finished(&source)).unwrap();
        let top = paint.tile(rect(0, 0, 83, 4)).unwrap();
        assert!(!prefix.contains(&top));
        prefix.push(top);
        assert!(paint.tile(rect(-1, 0, 10, 10)).is_none());
        assert!(
            paint
                .run(&mut Brush::default(), 0, 82, &mut [0; 8])
                .is_none()
        );
        assert!(
            paint
                .run(&mut Brush::default(), 0, 82, &mut [0; 3])
                .is_none()
        );
    }
}

#[test]
fn opaque_fast_rows_match_the_pixel_path_across_a_4096_cut() {
    let mut b = sample(4140, 51);
    for p in b.bgra.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    let doc = Document::new(b.size);
    let frame = Frame {
        background: wallpaper(sample(124, 92), 35),
        shape: Shape {
            space: 28,
            corners: 25,
            shadow: 100,
            ratio: Ratio::Auto,
        },
    };
    let prep = Prepared::new(&frame, &doc, bounds(b.size), Picture::Finished(&b)).unwrap();
    let width = prep.layout.size().w;
    for y in [0, 27, 28, 31, 53, 78, 79, 106] {
        let src = prep.source_row(y);
        let expected = (0..width as i32)
            .flat_map(|x| prep.pixel(&mut Brush::default(), x, y, src))
            .collect::<Vec<_>>();
        let mut row = vec![0; width as usize * 4];
        let (a, b) = row.split_at_mut(4096 * 4);
        prep.run(&mut Brush::default(), y, 0, a).unwrap();
        prep.run(&mut Brush::default(), y, 4096, b).unwrap();
        assert_eq!(row, expected);
    }
}

#[test]
fn a_frame_shared_between_threads_matches_its_single_rows() {
    let mut source = sample(700, 520);
    let clear = source.bgra.len() / 2;
    for p in source.bgra[..clear].as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    let doc = Document::new(source.size);
    let looks = [
        Background::None,
        Background::Colour([10, 20, 30]),
        Background::Gradient(4),
        Background::Match(1),
        wallpaper(sample(310, 165), 0),
        wallpaper(sample(310, 165), 4),
        wallpaper(sample(310, 165), 35),
    ];
    for background in looks {
        let frame = Frame {
            background,
            shape: Shape::default(),
        };
        let crop = bounds(source.size);
        let prep = Prepared::new(&frame, &doc, crop, Picture::Finished(&source)).unwrap();
        let full = prep.render().unwrap();
        assert!(full.bgra.len() > SPLIT_BYTES);
        assert_eq!(full.bgra.len(), byte_len(full.size).unwrap());
        let mut row = vec![0; full.size.w as usize * 4];
        for (y, shared) in full.bgra.chunks_exact(row.len()).enumerate() {
            row.fill(0);
            prep.run(&mut Brush::default(), y as i32, 0, &mut row)
                .unwrap();
            assert!(row == shared, "{:?} row {y}", frame.background);
        }
    }
}

#[test]
fn threads_share_a_wallpaper_too_large_to_blur_at_once() {
    let frame = Frame {
        background: wallpaper(sample(310, 165), 1),
        shape: Shape::default(),
    };
    for size in [Size { w: 400, h: 40_000 }, Size { w: 40_000, h: 400 }] {
        let source = Bitmap::new(size);
        let doc = Document::new(size);
        let crop = bounds(size);
        let prep = Prepared::new(&frame, &doc, crop, Picture::Finished(&source)).unwrap();
        assert!(matches!(prep.paint, Paint::Wallpaper(Wall::Tiled(_))));
        // The far corner, across a border between two rows of tiles.
        let size = prep.layout.size();
        let (right, bottom) = (size.w as i32, size.h as i32);
        let area = rect(
            (right - 3000).max(0),
            bottom - 280_000 / right.min(3000),
            right,
            bottom,
        );
        SPLITS.take();
        let tile = prep.tile(area).unwrap();
        assert!(SPLITS.take()[0] > 1);
        let mut row = vec![0; area.width() as usize * 4];
        for (y, drawn) in (area.top..).zip(tile.bgra.chunks_exact(row.len())) {
            prep.run(&mut Brush::default(), y, area.left, &mut row)
                .unwrap();
            assert!(row == drawn, "row {y}");
        }
    }
}

#[test]
fn split_work_runs_on_more_than_one_thread() {
    if std::thread::available_parallelism().map_or(1, usize::from) == 1 {
        return;
    }
    let seen = Mutex::new(std::collections::HashSet::new());
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    // Nobody moves on before a second thread has come.
    split_all(SHARES, |_| {
        seen.lock().unwrap().insert(std::thread::current().id());
        while seen.lock().unwrap().len() < 2 && std::time::Instant::now() < end {
            std::thread::yield_now();
        }
        Some(())
    })
    .unwrap();
    assert!(seen.into_inner().unwrap().len() > 1);
}

#[test]
fn a_failure_in_any_phase_still_gives_the_same_picture() {
    let source = sample(1100, 1000);
    let doc = Document::new(source.size);
    let crop = bounds(source.size);
    let native = |frame: &Frame| {
        Prepared::new(frame, &doc, crop, Picture::Finished(&source)).and_then(|p| p.render())
    };
    let paper = |frame: &Frame| preview::paper(&frame.background, crop.size(), None, crop.size());
    type Draw<'a> = &'a dyn Fn(&Frame) -> Option<Bitmap>;
    // Sampling, blur across, blur down and the final paint. Behind the
    // picture a nearly sharp wallpaper is made during the paint.
    let cases: [(u8, Draw<'_>, usize); 4] = [
        (14, &native, 4),
        (5, &native, 1),
        (14, &paper, 4),
        (5, &paper, 4),
    ];
    for (blur, draw, phases) in cases {
        let frame = Frame {
            background: wallpaper(sample(310, 165), blur),
            shape: Shape::default(),
        };
        SPLITS.take();
        let expected = draw(&frame).unwrap();
        let splits = SPLITS.take();
        assert_eq!(splits.len(), phases, "blur {blur}: {splits:?}");
        assert!(splits.iter().all(|&n| n > 1), "blur {blur}: {splits:?}");
        for phase in 0..phases {
            BROKEN.set(Some(phase));
            let result = draw(&frame);
            BROKEN.set(None);
            SPLITS.take();
            assert!(
                result.as_ref() == Some(&expected),
                "blur {blur}, failure in phase {phase}: some {}",
                result.is_some()
            );
        }
    }
}
