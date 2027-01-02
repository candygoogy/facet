use super::*;

/// A picture with a different colour in every pixel, so any shift shows.
fn varied(size: Size) -> Bitmap {
    let mut b = Bitmap::new(size);
    for y in 0..size.h {
        for x in 0..size.w {
            let at = ((y * size.w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&[
                (x * 7 + y * 3) as u8,
                (y * 5) as u8,
                (x * 11) as u8,
                255,
            ]);
        }
    }
    b
}

#[test]
fn saved_and_undone_edits_choose_the_same_pixels_for_copies_rows_and_pins() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 640, h: 512 };
    let base = varied(size);
    let image = r.image(&base).unwrap();
    let mut doc = Document::new(size);
    let full = Rect {
        left: 0,
        top: 0,
        right: 640,
        bottom: 512,
    };
    let crop = Rect {
        left: 19,
        top: 11,
        right: 615,
        bottom: 480,
    };
    let check = |doc: &Document, bounds: Rect, marked: bool| {
        let out = Region::Rect(bounds);
        let origin = Point::default();
        let copy = flatten_image(&r, &base, &image, doc, origin, &out).unwrap();
        let snapshot = doc.copy_for_painting();
        let mut work =
            start_flatten_image(&r, &base, &image, &snapshot, origin, &out, None).unwrap();
        assert_eq!(work.wait().unwrap().unwrap(), copy);
        let mut pin = r.offscreen(bounds.size()).unwrap();
        paint_capture(&r, &mut pin, &[(&image, origin)], Some(&snapshot), &out).unwrap();
        assert_eq!(pin.read_back().unwrap(), copy);
        let rows = painted_rows(&r, &base, &image, &snapshot, bounds).unwrap();
        if marked {
            assert_eq!(
                copy.pixel(40 - bounds.left as u32, 40 - bounds.top as u32),
                Some([0, 0, 0, 255])
            );
            assert_eq!(rows.len(), 1);
            let (strip, pixels) = &rows[0];
            assert_eq!(
                &copy
                    .crop(strip.translate(-bounds.left, -bounds.top))
                    .unwrap(),
                pixels
            );
        } else {
            assert_eq!(copy, base.crop(bounds).unwrap());
            assert!(rows.is_empty());
        }
    };
    check(&doc, full, false);
    assert!(doc.set_crop(Some(crop)));
    doc.mark_saved();
    check(&doc, crop, false);
    doc.add(Object::Redaction(snip_draw::Redaction {
        rect: RectF {
            left: 30.,
            top: 30.,
            right: 60.,
            bottom: 50.,
        },
    }));
    doc.mark_saved();
    check(&doc, crop, true);
    assert!(doc.undo());
    check(&doc, crop, false);
    assert!(doc.undo());
    check(&doc, full, false);
}

#[test]
fn fitting_a_single_pin_strip_matches_drawing_the_complete_crop() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 109, h: 21_511 };
    let base = Arc::new(varied(size));
    let crop = Rect {
        left: 7,
        top: 203,
        right: 94,
        bottom: 20_919,
    };
    let image = r.image_of(&base).unwrap();
    let mut doc = Document::new(size);
    let mark = |top| {
        Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 21.25,
                top,
                right: 61.5,
                bottom: top + 81.75,
            },
        })
    };
    doc.add(mark(650.25));
    let (strip, mut read) = start_painted_strip(&r, &base, &image, &doc, crop).unwrap();
    let rows = read.wait().unwrap().unwrap();
    assert_eq!(rows.size, strip.size());
    assert!(strip.height() < crop.height() / 4);
    assert!(read.poll().unwrap().is_none());
    let painted = bands_one_at_a_time(&r, size, Some(&image), &doc, crop, BANDS.0);
    let max = Size {
        w: 16_384,
        h: 16_384,
    };
    let actual = crate::thumbnail_with_strip(&base, crop, Some((strip, &rows)), max);
    assert!(actual == crate::thumbnail(&painted, max));
    doc.add(mark(18_530.5));
    assert!(start_painted_strip(&r, &base, &image, &doc, crop).is_none());
}

#[test]
fn solid_redactions_use_whole_source_pixels_without_a_read_back() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    for size in [Size { w: 817, h: 613 }, Size { w: 141, h: 17_129 }] {
        let mut base = varied(size);
        for p in base.bgra.as_chunks_mut::<4>().0.iter_mut().step_by(5) {
            for c in p {
                *c /= 2;
            }
        }
        let base = Arc::new(base);
        let image = r.image_of(&base).unwrap();
        let crop = Rect {
            left: 7,
            top: 9,
            right: size.w as i32 - 11,
            bottom: size.h as i32 - 8,
        };
        let mut doc = Document::new(size);
        assert!(doc.set_crop(Some(crop)));
        let cut = (crop.top
            + if needs_tiles(size) {
                BANDS.0 as i32
            } else {
                41
            }) as f32;
        for (left, top, right, bottom) in [
            (-2.5, cut - 4.5, 41.25, cut + 10.25),
            (30., cut - 13.25, 59.5, cut + 7.),
            (87.75, cut, size.w as f32, cut + 19.5),
        ] {
            doc.add(Object::Redaction(snip_draw::Redaction {
                rect: RectF {
                    left,
                    top,
                    right,
                    bottom,
                },
            }));
        }
        let before = r.copies().1;
        let strips = painted_rows(&r, &base, &image, &doc, crop).unwrap();
        assert_eq!(ready_rows(&r, &base, &image, &doc, crop).unwrap(), strips);
        let reads = r.copies().1 - before;
        let mut actual = base.crop(crop).unwrap();
        for (area, rows) in strips {
            let start = (area.top - crop.top) as usize * crop.width() as usize * 4;
            actual.bgra[start..start + rows.bgra.len()].copy_from_slice(&rows.bgra);
        }
        let expected = bands_one_at_a_time(&r, size, Some(&image), &doc, crop, BANDS.0);
        assert_eq!(actual, expected);
        assert_eq!(reads, 0, "black boxes needed a graphics read-back");
    }
}

#[test]
fn saving_only_the_painted_rows_matches_a_full_cropped_drawing() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 109, h: 21_511 };
    let base = Arc::new(varied(size));
    let crop = Rect {
        left: 7,
        top: 203,
        right: 94,
        bottom: 20919,
    };
    let image = r.image_of(&base).unwrap();
    let mut doc = Document::new(size);
    assert!(
        painted_rows(&r, &base, &image, &doc, crop)
            .unwrap()
            .is_empty()
    );
    let invalid = Rect {
        top: i32::MIN,
        bottom: i32::MAX,
        ..crop
    };
    assert!(painted_rows(&r, &base, &image, &doc, invalid).is_none());
    let cut = (crop.top + BANDS.0 as i32) as f32;
    let rect = RectF {
        left: 33.5,
        top: cut - 7.,
        right: 63.,
        bottom: cut + 18.,
    };
    doc.add(Object::Redaction(snip_draw::Redaction { rect }));
    doc.add(Object::Blur(snip_draw::Blur {
        rect: RectF {
            top: 20_831.,
            bottom: 20_933.,
            ..rect
        },
        look: snip_draw::BlurLook::Blur,
        strength: 4,
    }));
    let rows = painted_rows(&r, &base, &image, &doc, crop).unwrap();
    assert_eq!(rows.len(), 3);
    let mut actual = base.crop(crop).unwrap();
    let mut next = crop.top;
    for (area, pixels) in rows {
        assert!(next <= area.top);
        assert_eq!(area.left, crop.left);
        assert_eq!(area.right, crop.right);
        assert_eq!(area.size(), pixels.size);
        let start = (area.top - crop.top) as usize * crop.width() as usize * 4;
        actual.bgra[start..start + pixels.bgra.len()].copy_from_slice(&pixels.bgra);
        next = area.bottom;
    }
    let expected = bands_one_at_a_time(&r, size, Some(&image), &doc, crop, BANDS.0);
    assert_eq!(actual, expected);
    doc.add(Object::Text(snip_draw::TextBox {
        rect,
        text: "test".into(),
        ..Default::default()
    }));
    assert!(painted_rows(&r, &base, &image, &doc, crop).is_none());
}

#[test]
fn small_edits_on_a_translucent_crop_keep_the_whole_paintings_pixels() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 1000, h: 800 };
    let mut base = varied(size);
    for p in base.bgra.as_chunks_mut::<4>().0.iter_mut().step_by(7) {
        for c in p {
            *c /= 2;
        }
    }
    let image = r.image(&base).unwrap();
    let mut doc = Document::new(size);
    doc.add(Object::Shape(snip_draw::Shape {
        kind: snip_draw::ShapeKind::Arrow,
        a: PointF { x: 57.5, y: 91.25 },
        b: PointF {
            x: 115.7,
            y: 178.25,
        },
        outline: snip_draw::Color {
            r: 17,
            g: 94,
            b: 13,
            a: 175,
        },
        width: 9.5,
        fill: None,
        angle: 0.,
    }));
    let rect = RectF {
        left: 87.25,
        top: 142.5,
        right: 201.5,
        bottom: 189.75,
    };
    doc.add(Object::Blur(snip_draw::Blur {
        rect,
        look: snip_draw::BlurLook::Blur,
        strength: 7,
    }));
    let crop = Rect {
        left: 61,
        top: 73,
        right: 850,
        bottom: 699,
    };
    let origin = Point::default();
    let target = paint_into(&r, size, Some(&image), &doc, origin, &Region::Rect(crop)).unwrap();
    let expected = target.read_back().unwrap();
    let areas = painted_areas(&base, &doc, origin, crop, &[crop]).unwrap();
    assert_ne!(areas[0], crop);
    assert_eq!(
        read_marked(&target, &base, crop, areas[0]).unwrap(),
        expected
    );
    assert_eq!(
        flatten_image(&r, &base, &image, &doc, origin, &Region::Rect(crop)).unwrap(),
        expected
    );
    assert!(painted_areas(&base, &doc, Point { x: 1, y: 0 }, crop, &[crop]).is_none());
    doc.add(Object::Text(snip_draw::TextBox {
        rect,
        text: "Overhang".into(),
        ..Default::default()
    }));
    assert!(painted_areas(&base, &doc, origin, crop, &[crop]).is_none());
}

#[test]
fn a_tall_crop_copies_unmarked_bands_and_paints_both_sides_of_a_cut() {
    use snip_draw::{Blur, BlurLook, Redaction};
    let size = Size { w: 69, h: 22_000 };
    let mut picture = varied(size);
    for (i, p) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a = i as u8;
        *p = [p[0].min(a), p[1].min(a), p[2].min(a), a];
    }
    let picture = Arc::new(picture);
    let crop = Rect {
        left: 2,
        top: 37,
        right: 65,
        bottom: 21_900,
    };
    let mut doc = Document::new(size);
    doc.set_crop(Some(crop));
    let cut = (crop.top + 2 * BANDS.0 as i32) as f32;
    doc.add(Object::Redaction(Redaction {
        rect: RectF {
            left: 2.5,
            top: cut - 0.1,
            right: 24.5,
            bottom: cut + 0.1,
        },
    }));
    doc.add(Object::Blur(Blur {
        rect: RectF {
            left: 34.0,
            top: cut - 14.5,
            right: 62.0,
            bottom: cut - 0.5,
        },
        look: BlurLook::Blur,
        strength: 5,
    }));
    for backend in [crate::Backend::Hardware, crate::Backend::Software] {
        let r = Renderer::new(backend).unwrap();
        let eager = r.image(&picture).unwrap();
        let expected = bands_one_at_a_time(&r, size, Some(&eager), &doc, crop, BANDS.0);
        let lazy = r.image_of(&picture).unwrap();
        let mut f = start_flatten_image(
            &r,
            &picture,
            &lazy,
            &doc,
            Point { x: 0, y: 0 },
            &Region::Rect(crop),
            None,
        )
        .unwrap();
        assert_eq!(lazy.tiles_made(), 0, "the first band is untouched");
        let _ = f.poll().unwrap();
        let got = f.wait().unwrap().unwrap();
        assert!(lazy.tiles_made() > 0 && lazy.tiles_made() < eager.tiles_made());
        assert_eq!(got.size, expected.size);
        assert!(got.bgra == expected.bgra, "{backend:?}");
        if r.backend() == crate::Backend::Software {
            break;
        }
    }
}

#[test]
fn distant_marks_survive_flattening_across_columns() {
    use snip_draw::Redaction;

    for backend in [crate::Backend::Hardware, crate::Backend::Software] {
        let r = Renderer::new(backend).unwrap();
        let size = Size { w: 22_000, h: 69 };
        let mut picture = varied(size);
        for (i, p) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let a = i as u8;
            *p = [p[0].min(a), p[1].min(a), p[2].min(a), a];
        }
        let picture = Arc::new(picture);
        let mut doc = Document::new(size);
        let bounds = Rect {
            left: 3,
            top: 5,
            right: size.w as i32 - 4,
            bottom: size.h as i32 - 8,
        };
        for (x, y) in [
            (7., 8.),
            (bounds.right as f32 - 21., bounds.bottom as f32 - 21.),
        ] {
            doc.add(Object::Redaction(Redaction {
                rect: RectF {
                    left: x,
                    top: y,
                    right: x + 17.,
                    bottom: y + 17.,
                },
            }));
        }
        let origin = Point { x: 0, y: 0 };
        let out = Region::Rect(bounds);
        let all = r.image(&picture).unwrap();
        let expected = flatten_image(&r, &picture, &all, &doc, origin, &out).unwrap();
        let lazy = r.image_of(&picture).unwrap();
        let got = flatten_image(&r, &picture, &lazy, &doc, origin, &out).unwrap();
        assert!(got == expected, "{backend:?} {size:?}");
        if r.backend() == crate::Backend::Software {
            break;
        }
    }
}

#[test]
fn flattening_unmarked_bands_fails_on_device_loss() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 12, h: 20_000 };
    let picture = Arc::new(varied(size));
    let image = r.image_of(&picture).unwrap();
    let mut doc = Document::new(size);
    doc.add(Object::Redaction(snip_draw::Redaction {
        rect: RectF {
            left: 0.,
            top: 19_500.,
            right: 12.,
            bottom: 20_000.,
        },
    }));
    let mut lost = start_flatten_image(
        &r,
        &picture,
        &image,
        &doc,
        Point { x: 0, y: 0 },
        &Region::Rect(Rect {
            left: 0,
            top: 0,
            right: 12,
            bottom: 20_000,
        }),
        None,
    )
    .unwrap();
    r.simulate_device_lost();
    assert!(lost.wait().is_err());
}

fn painted_in_bands(look: snip_draw::BlurLook, strength: u8) -> (u8, usize) {
    use snip_draw::{Blur, Color, Object, Shape, ShapeKind};
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 300, h: 700 };
    let base = varied(size);
    let image = r.image(&base).unwrap();
    let mut doc = Document::new(size);
    // Across the band edges at 256 and 512, both ways.
    doc.add(Object::Blur(Blur {
        rect: RectF {
            left: 20.5,
            top: 200.0,
            right: 280.0,
            bottom: 300.5,
        },
        look,
        strength,
    }));
    doc.add(Object::Shape(Shape {
        kind: ShapeKind::Arrow,
        a: PointF { x: 30.0, y: 230.0 },
        b: PointF { x: 270.0, y: 540.0 },
        outline: Color {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        },
        width: 6.0,
        fill: None,
        angle: 0.0,
    }));
    let bounds = Rect {
        left: 0,
        top: 0,
        right: 300,
        bottom: 700,
    };
    let out = Region::Rect(bounds);
    let one = paint(&r, size, Some(&image), &doc, Point::default(), &out).unwrap();
    let banded = paint_in_bands(
        &r,
        size,
        Some(&image),
        &doc,
        Point { x: 0, y: 0 },
        &out,
        (256, 256),
    )
    .unwrap();
    assert_eq!(banded.size, one.size);
    banded
        .bgra
        .iter()
        .zip(&one.bgra)
        .enumerate()
        .map(|(i, (a, b))| (a.abs_diff(*b), i / 4))
        .max()
        .unwrap()
}

/// Reference for [`Bands`], painting, reading back and copying one band at a time.
fn bands_one_at_a_time(
    r: &Renderer,
    base: Size,
    image: Option<&Image>,
    doc: &Document,
    bounds: Rect,
    band: u32,
) -> Bitmap {
    let size = bounds.size();
    let mut flat = Bitmap::new(size);
    let mut target = r.offscreen(Size { w: size.w, h: band }).unwrap();
    let stride = size.w as usize * 4;
    for y0 in (0..size.h).step_by(band as usize) {
        let y1 = (y0 + band).min(size.h);
        let part = Rect {
            left: bounds.left,
            top: bounds.top + y0 as i32,
            right: bounds.right,
            bottom: bounds.top + y1 as i32,
        };
        target.resize(part.size()).unwrap();
        let origin = Point { x: 0, y: 0 };
        paint_region(
            &mut target,
            base,
            image,
            doc,
            origin,
            part,
            Extent::Band(&Region::Rect(bounds)),
        )
        .unwrap();
        let got = target.read_back().unwrap();
        let at = y0 as usize * stride;
        flat.bgra[at..at + got.bgra.len()].copy_from_slice(&got.bgra);
    }
    flat
}

#[test]
fn bands_moved_on_turn_by_turn_give_exactly_the_pixels_of_bands_read_back_at_once() {
    use snip_draw::{Blur, Color, Object, Shape, ShapeKind};
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 300, h: 700 };
    let base = varied(size);
    let image = r.image(&base).unwrap();
    let mut doc = Document::new(size);
    doc.add(Object::Blur(Blur {
        rect: RectF {
            left: 20.5,
            top: 200.0,
            right: 280.0,
            bottom: 300.5,
        },
        look: snip_draw::BlurLook::Blur,
        strength: 6,
    }));
    doc.add(Object::Shape(Shape {
        kind: ShapeKind::Arrow,
        a: PointF { x: 30.0, y: 230.0 },
        b: PointF { x: 270.0, y: 540.0 },
        outline: Color {
            r: 255,
            g: 0,
            b: 0,
            a: 128,
        },
        width: 6.0,
        fill: None,
        angle: 0.0,
    }));
    // Partly transparent pixels at the bottom: the picture stops at row 650.
    let bounds = Rect {
        left: 0,
        top: 0,
        right: 300,
        bottom: 700,
    };
    let short = Size { w: 300, h: 650 };
    let at_once = bands_one_at_a_time(&r, short, Some(&image), &doc, bounds, 128);
    let origin = Point { x: 0, y: 0 };
    let out = Region::Rect(bounds);
    let mut work = Bands::start(&r, short, Some(&image), &doc, origin, &out, (128, 300)).unwrap();
    let mut turns = 0;
    let turned = loop {
        if let Some(b) = work.step(false).unwrap() {
            break b;
        }
        turns += 1;
        assert!(turns < 100_000, "never came");
        std::thread::sleep(std::time::Duration::from_micros(200));
    };
    // 6 bands, one painted a turn at most.
    assert!(turns >= 5, "came in {turns} turns");
    assert!(turned == at_once, "turn by turn");
    let waited = paint_in_bands(&r, short, Some(&image), &doc, origin, &out, (128, 300)).unwrap();
    assert!(waited == at_once, "waiting");
    // Cut both ways, with no blur (whose input a band changes): the pixels of one pass,
    // each band's rows placed a whole row of the picture apart.
    let mut plain = Document::new(size);
    if let Some((_, arrow)) = doc.objects().nth(1) {
        plain.add(arrow.clone());
    }
    let one = paint(&r, short, Some(&image), &plain, origin, &out).unwrap();
    let mut work = Bands::start(&r, short, Some(&image), &plain, origin, &out, (128, 128)).unwrap();
    let both = loop {
        if let Some(b) = work.step(false).unwrap() {
            break b;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    };
    assert!(both == one, "cut both ways");
}

#[test]
fn a_flattening_in_bands_gives_the_pixels_of_one_pass() {
    for (look, strength) in [
        (snip_draw::BlurLook::Blur, 6),
        (snip_draw::BlurLook::Blur, 10),
        (snip_draw::BlurLook::Pixelate, 3),
    ] {
        // Exact but at a blurred box's feathered edge, whose opacity gradient Direct2D
        // works out a level or so otherwise at another place on the target.
        let (diff, at) = painted_in_bands(look, strength);
        assert!(diff <= 3, "{look:?} {strength}: {diff} at pixel {at}");
    }
}
