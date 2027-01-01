use super::*;
use crate::renderer::{Backend, Renderer, Target};
use snip_draw::{Blur, BlurLook, Stroke};
use snip_geometry::{Bitmap, Size};

fn patterned_bitmap(w: u32, h: u32) -> Bitmap {
    let mut b = Bitmap::new(Size { w, h });
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            b.bgra[i] = ((x * 5 + y * 3) & 0xff) as u8;
            b.bgra[i + 1] = ((x * 2 + y * 7) & 0xff) as u8;
            b.bgra[i + 2] = (((x * 11) ^ (y * 13)) & 0xff) as u8;
            b.bgra[i + 3] = 255;
        }
    }
    b
}

fn blur_obj(left: f32, top: f32, right: f32, bottom: f32, look: BlurLook) -> Object {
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
fn only_a_full_selection_without_exclusions_can_skip_the_blur_underlay() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 1536, h: 896 };
    let image = r.image(&patterned_bitmap(size.w, size.h)).unwrap();
    let backing = Backing {
        image: &image,
        origin: Point { x: 27, y: 30 },
    };
    let full = placed(&backing);
    let mut doc = Document::new(size);
    doc.add(blur_obj(400., 420., 1040., 680., BlurLook::Blur));
    let paint = |doc: &Document, clip| {
        let mut target = r.offscreen(size).unwrap();
        let mut p = target.begin().unwrap();
        p.clear([0; 4]);
        paint_document_list(
            &mut p,
            Some(&backing),
            &paint_list(doc, None, None).within(clip),
            ViewTransform::IDENTITY,
            None,
            [0; 4],
            false,
            1.,
        );
        p.finish().unwrap();
        (target.res.scratch.created(), target.read_back().unwrap())
    };
    let (direct, first) = paint(&doc, full);
    let (masked, second) = paint(
        &doc,
        Rect {
            left: full.left + 1,
            ..full
        },
    );
    assert!(first.bgra == second.bgra);
    assert_eq!(direct + 1, masked);
    doc.add(Object::Redaction(snip_draw::Redaction {
        rect: RectF {
            left: 390.,
            top: 420.,
            right: 400.,
            bottom: 680.,
        },
    }));
    assert_eq!(paint(&doc, full).0, masked);
}

fn render_doc(
    r: &Renderer,
    target: &mut crate::renderer::Target,
    bg_img: &Image,
    doc: &Document,
    in_progress: Option<&Object>,
    hidden: Option<ObjectId>,
) -> Bitmap {
    let _ = r;
    let backing = Backing {
        image: bg_img,
        origin: Point { x: 0, y: 0 },
    };
    let sz = bg_img.size();
    {
        let mut p = target.begin().unwrap();
        p.clear([0, 0, 0, 255]);
        p.bitmap(
            bg_img,
            Rect {
                left: 0,
                top: 0,
                right: sz.w as i32,
                bottom: sz.h as i32,
            },
            RectF::from(sz),
        );
        paint_document(
            &mut p,
            Some(&backing),
            doc,
            in_progress,
            hidden,
            ViewTransform::IDENTITY,
        );
        p.finish().unwrap();
    }
    target.read_back().unwrap()
}

#[test]
fn annotation_preview_matches_flatten_without_retaining_text_or_exporting_draft_marks() {
    let r = Renderer::new(Backend::Software).unwrap();
    let base = patterned_bitmap(180, 120);
    let image = r.image(&base).unwrap();
    let mut target = r.offscreen(base.size).unwrap();
    let mut doc = Document::new(base.size);
    let mut text = TextBox {
        rect: RectF {
            left: 10.0,
            top: 10.0,
            right: 140.0,
            bottom: 94.0,
        },
        text: "é  \n  \nX".into(),
        style: snip_draw::LetterStyle {
            size: 20,
            ..Default::default()
        },
        ..Default::default()
    };
    let preview = render_doc(
        &r,
        &mut target,
        &image,
        &doc,
        Some(&Object::Text(text.clone())),
        None,
    );
    let changed =
        |top| (top..top + 28).any(|y| (10..140).any(|x| preview.pixel(x, y) != base.pixel(x, y)));
    assert!(changed(10) && !changed(38) && changed(66));
    text.caret = Some("é  \n  ".len());
    let caret_x = {
        let measure = Renderer::new(Backend::Software).unwrap();
        let mut surface = measure.offscreen(base.size).unwrap();
        let mut p = surface.begin().unwrap();
        let width = p.text_advance(
            "  ",
            &TextStyle {
                family: "Segoe UI",
                size: text.em(),
                weight: 400,
                align: TextAlign::Start,
            },
        );
        p.finish().unwrap();
        (text.rect.left + width).floor() as u32
    };
    assert!(caret_x > 12);
    let draft = Object::Text(text);
    let editing = render_doc(&r, &mut target, &image, &doc, Some(&draft), None);
    assert_ne!(editing.pixel(caret_x, 52), preview.pixel(caret_x, 52));
    assert_eq!(editing.pixel(caret_x, 80), preview.pixel(caret_x, 80));
    assert_ne!(editing.pixel(80, 10), preview.pixel(80, 10));
    // Commit the draft directly. Neither its frame nor its caret may survive.
    doc.add(draft);
    let out = snip_geometry::Region::Rect(Rect {
        left: 0,
        top: 0,
        right: 180,
        bottom: 120,
    });
    let exported = crate::flatten(&r, &base, &doc, Point { x: 0, y: 0 }, &out).unwrap();
    assert_eq!(exported.bgra, preview.bgra);
    assert_eq!(r.cached_layout_counts(), (0, 0));
}

#[test]
fn caption_with_a_larger_run_keeps_the_size_of_the_rest() {
    let plain = |text: &str, size| {
        let mut t = TextBox {
            text: text.into(),
            ..Default::default()
        };
        t.style.size = size;
        t
    };
    let small = crate::caption_size(&plain("small words ", 20), 4000.).0;
    let large = crate::caption_size(&plain("W", 80), 4000.).0;
    let mut mixed = plain("small words W", 20);
    mixed.format(12..13, |s| s.size = 80);
    let (width, height) = crate::caption_size(&mixed, 4000.);
    assert!(
        width <= small + large,
        "{width} for {small} and {large}: the small words grew with the large letter"
    );
    // The same letters without a larger one, measured right after it.
    let (again, line) = crate::caption_size(&plain("small words ", 20), 4000.);
    assert_eq!(again, small);
    assert_eq!((line, height), (28., 112.));
}

#[test]
fn annotation_mixed_ink_highlight_and_rotation_survive_export() {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut base = Bitmap::new(Size { w: 320, h: 180 });
    for px in base.bgra.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let image = r.image(&base).unwrap();
    let mut target = r.offscreen(base.size).unwrap();
    let mut doc = Document::new(base.size);
    let mut t = TextBox {
        rect: RectF {
            left: 36.,
            top: 50.,
            right: 272.,
            bottom: 122.,
        },
        text: "HH HH".into(),
        angle: 0.23,
        alignment: snip_draw::Alignment::Center,
        ..Default::default()
    };
    t.style.size = 44;
    t.style.color = Color {
        r: 255,
        a: 255,
        ..Default::default()
    };
    t.format(3..5, |s| {
        s.color = Color {
            b: 255,
            a: 255,
            ..Default::default()
        };
        s.highlight = Some(Color {
            g: 255,
            a: 255,
            ..Default::default()
        });
        s.family = "Consolas";
        s.underline = true;
        s.bold = true;
        s.italic = true;
    });
    let preview = render_doc(
        &r,
        &mut target,
        &image,
        &doc,
        Some(&Object::Text(t.clone())),
        None,
    );
    for channel in 0..3 {
        assert!(
            preview
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[channel] > 230
                    && px[(channel + 1) % 3] < 25
                    && px[(channel + 2) % 3] < 25)
                .count()
                > 20,
            "missing channel {channel}"
        );
    }
    t.caret = Some(5);
    t.selection = Some(3);
    t.handle_scale = 1.;
    doc.add(Object::Text(t));
    let out = snip_geometry::Region::Rect(Rect {
        left: 0,
        top: 0,
        right: 320,
        bottom: 180,
    });
    let flat = crate::flatten(&r, &base, &doc, Point { x: 0, y: 0 }, &out).unwrap();
    assert_eq!(flat.bgra, preview.bgra);
}

#[test]
fn annotation_damage_includes_the_changed_blur_on_edit_and_escape() {
    let r = Renderer::new(Backend::Software).unwrap();
    let base = patterned_bitmap(300, 260);
    let image = r.image(&base).unwrap();
    let mut target = r.offscreen(base.size).unwrap();
    let look = BlurLook::Blur;
    let mut doc = Document::new(base.size);
    let mut tools = snip_draw::ToolState::new(snip_draw::default_style());
    let mut label = TextBox {
        rect: RectF {
            left: 126.,
            top: 100.,
            right: 192.,
            bottom: 140.,
        },
        text: " X".into(),
        style: snip_draw::LetterStyle {
            size: 28,
            ..Default::default()
        },
        ..Default::default()
    };
    let id = doc.add(Object::Text(label.clone()));
    doc.add(Object::Blur(Blur {
        rect: RectF {
            left: 100.,
            top: 100.,
            right: 280.,
            bottom: 244.,
        },
        look,
        strength: 10,
    }));
    let mut previous = render_doc(&r, &mut target, &image, &doc, None, None);
    for cancel in [false, true] {
        if cancel {
            tools.end_text_preview();
        } else {
            label.text = "MX".into();
            tools.preview_text(&doc, Some(id), label.clone());
        }
        let area = tools.changed_area().unwrap().grow(12.);
        let full = render_doc(
            &r,
            &mut target,
            &image,
            &doc,
            tools.in_progress(),
            tools.hidden(),
        );
        assert_ne!(previous.bgra, full.bgra);
        // Replacing only the reported area must equal a fresh full frame.
        for (i, (a, b)) in previous
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(full.bgra.as_chunks::<4>().0)
            .enumerate()
        {
            if a != b {
                let (x, y) = ((i % 300) as f32, (i / 300) as f32);
                assert!(
                    x >= area.left && x < area.right && y >= area.top && y < area.bottom,
                    "{look:?} cancel={cancel} stale ({x},{y}) outside {area:?}"
                );
            }
        }
        previous = full;
    }
}

#[test]
fn annotation_erase_damage_covers_overhang_and_adjacent_pixelation() {
    let r = Renderer::new(Backend::Software).unwrap();
    let base = patterned_bitmap(300, 260);
    let image = r.image(&base).unwrap();
    let mut target = r.offscreen(base.size).unwrap();

    let mut doc = Document::new(base.size);
    let mut tools = snip_draw::ToolState::new(snip_draw::default_style());
    let label = TextBox {
        rect: RectF {
            left: 52.,
            top: 60.,
            right: 99.,
            bottom: 160.,
        },
        text: "f".into(),
        style: snip_draw::LetterStyle {
            family: "Georgia",
            size: 72,
            italic: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let id = doc.add(Object::Text(label));
    doc.add(Object::Blur(Blur {
        rect: RectF {
            left: 100.,
            top: 60.,
            right: 260.,
            bottom: 220.,
        },
        look: BlurLook::Pixelate,
        strength: 10,
    }));
    let before = render_doc(&r, &mut target, &image, &doc, None, None);
    assert_eq!(
        tools.set_tool(snip_draw::Tool::Eraser),
        snip_draw::Effect::None
    );
    assert_eq!(
        tools.on_input(
            &mut doc,
            snip_draw::Input::Down(PointF { x: 75., y: 110. }),
            snip_draw::Mods::default(),
        ),
        snip_draw::Effect::Changed
    );
    tools.on_input(
        &mut doc,
        snip_draw::Input::Up(PointF { x: 75., y: 110. }),
        snip_draw::Mods::default(),
    );
    assert!(doc.get(id).is_none());
    let erase_area = tools.changed_area().unwrap().grow(12.);
    let after_erase = render_doc(&r, &mut target, &image, &doc, None, None);
    assert_ne!(before.bgra, after_erase.bgra);
    for (i, (a, b)) in before
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(after_erase.bgra.as_chunks::<4>().0)
        .enumerate()
    {
        if a != b {
            let (x, y) = ((i % 300) as f32, (i / 300) as f32);
            assert!(
                x >= erase_area.left
                    && x < erase_area.right
                    && y >= erase_area.top
                    && y < erase_area.bottom,
                "erase stale ({x},{y}) outside {erase_area:?}"
            );
        }
    }
}

#[test]
fn annotation_drag_feedback_is_local_and_never_part_of_the_fading_frame() {
    let renderer = Renderer::new(Backend::Software).unwrap();
    let mut target = renderer.offscreen(Size { w: 300, h: 280 }).unwrap();
    let clip = Rect {
        left: 0,
        top: 0,
        right: 300,
        bottom: 280,
    };
    let accent = [245, 140, 38, 255];
    let mut t = TextBox {
        rect: RectF {
            left: 90.,
            top: 100.,
            right: 210.,
            bottom: 180.,
        },
        handle_scale: 1.,
        ..Default::default()
    };
    let view = ViewTransform::IDENTITY;
    let mut render = |text: &TextBox, dark, opacity, closing| {
        let mut p = target.begin().unwrap();
        p.clear([0; 4]);
        if closing {
            paint_caption_frame(&mut p, text, view, accent, dark, opacity);
        } else {
            draw_caption_frame(&mut p, text, view, accent, dark, opacity, text.feedback);
        }
        p.finish().unwrap();
        target.read_back().unwrap()
    };
    let light = render(&t, false, 1., false);
    for (feedback, sample) in [
        (
            TextFeedback::Moving {
                x: Some(150.),
                y: Some(140.),
            },
            (60, 140),
        ),
        (TextFeedback::Rotating { clip }, (150, 205)),
        // Sample the stroke, away from the unchanged grip fill.
        (TextFeedback::Resizing, (110, 92)),
    ] {
        t.feedback = feedback;
        let live = render(&t, false, 1., false);
        assert_ne!(
            live.pixel(sample.0, sample.1),
            light.pixel(sample.0, sample.1),
            "{feedback:?}"
        );
        let damage = view.to_target(t.edit_bounds());
        for (i, pixel) in live.bgra.as_chunks::<4>().0.iter().enumerate() {
            if pixel[3] != 0 {
                assert!(damage.contains(Point {
                    x: (i % 300) as i32,
                    y: (i / 300) as i32
                }));
            }
        }
        assert_eq!(render(&t, false, 1., true).bgra, light.bgra);
    }
    assert!(render(&t, true, 0., true).bgra.iter().all(|&b| b == 0));
}

#[test]
fn annotation_edit_grips_scale_with_display_density_but_not_picture_zoom() {
    let renderer = Renderer::new(Backend::Software).unwrap();
    let mut target = renderer.offscreen(Size { w: 300, h: 240 }).unwrap();
    for zoom in [0.5, 1., 2.] {
        for density in [1., 2.] {
            let text = TextBox {
                rect: RectF {
                    left: 60. / zoom,
                    top: 110. / zoom,
                    right: 220. / zoom,
                    bottom: 170. / zoom,
                },
                handle_scale: density / zoom,
                ..Default::default()
            };
            let view = ViewTransform {
                scale: zoom,
                offset: PointF::default(),
            };
            let mut p = target.begin().unwrap();
            p.clear([0; 4]);
            let caption = p.make_caption(&text).unwrap();
            paint_text_edit(
                &mut p,
                &text,
                0,
                view,
                [245, 140, 38, 255],
                false,
                1.,
                Some(&caption),
            );
            p.finish().unwrap();
            let image = target.read_back().unwrap();
            let pad = (8. * density) as u32;
            let (x, y) = (60 - pad, 110 - pad);
            // Six pixels out from the corner and four from the side grip
            // should hit only the larger set of handles.
            let ink = |x, y| image.pixel(x, y).unwrap()[3] > 100;
            assert_eq!(ink(x - 6, y), density == 2.);
            assert_eq!(ink(x - 4, 140), density == 2.);
            // Sample the ends of the top and bottom grips.
            for edge in [y, 170 + pad] {
                assert!(ink(144, edge + 2), "missing vertical grip at {edge}");
            }
        }
    }
}

#[test]
fn a_zoomed_pixelation_takes_few_drawings() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 3840, h: 2160 };
    let bg = Bitmap::new(size);
    let image = r.image(&bg).unwrap();
    let backing = Backing {
        image: &image,
        origin: Point { x: 0, y: 0 },
    };
    let mut target = r.offscreen(size).unwrap();
    let strength = 6;
    let mut doc = Document::new(size);
    doc.add(Object::Blur(Blur {
        rect: RectF {
            left: 21.0,
            top: 40.0,
            right: 3820.0,
            bottom: 2140.0,
        },
        look: BlurLook::Pixelate,
        strength,
    }));
    for (zoom, most) in [(1.0, 12), (0.637, 120), (8.0, 120)] {
        let part = if zoom == 1.0 { 0.0 } else { 0.13 };
        let view = ViewTransform {
            scale: zoom,
            offset: PointF { x: part, y: part },
        };
        let before = target.res.scratch.blown_up();
        let mut p = target.begin().unwrap();
        paint_document(&mut p, Some(&backing), &doc, None, None, view);
        p.finish().unwrap();
        let drawings = target.res.scratch.blown_up() - before;
        assert!(
            (1..=most).contains(&drawings),
            "strength {strength} at {zoom}: {drawings} drawings"
        );
    }
}

/// `doc` painted with its pixelations by way of the strip, and with a drawing for each two
/// spans.
fn both_ways(target: &mut Target, image: &Image, doc: &Document, v: ViewTransform) -> [Bitmap; 2] {
    let backing = Backing {
        image,
        origin: Point { x: 0, y: 0 },
    };
    [true, false].map(|strip| {
        target.res.scratch.by_strip = Some(strip);
        let mut p = target.begin().unwrap();
        p.clear([0, 0, 0, 255]);
        let size = image.size();
        let to = RectF {
            left: v.offset.x,
            top: v.offset.y,
            right: v.offset.x + size.w as f32 * v.scale,
            bottom: v.offset.y + size.h as f32 * v.scale,
        };
        let all = Rect {
            left: 0,
            top: 0,
            right: size.w as i32,
            bottom: size.h as i32,
        };
        p.bitmap_quick(image, all, to);
        paint_document(&mut p, Some(&backing), doc, None, None, v);
        p.finish().unwrap();
        target.read_back().unwrap()
    })
}

/// The first pixel two paintings of one size differ in.
fn first_difference([a, b]: &[Bitmap; 2]) -> Option<usize> {
    let (a, b) = (a.bgra.as_chunks::<4>().0, b.bgra.as_chunks::<4>().0);
    a.iter().zip(b).position(|(a, b)| a != b)
}

/// A pixelation's outer column is covered where the box's edge falls on the middle of a
/// pixel, at a place where rounding once left the picture there.
#[test]
fn a_pixelations_outer_column_is_covered_at_a_zoom() {
    let size = Size { w: 2200, h: 1400 };
    let mut picture = Bitmap::new(size);
    for (i, px) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % size.w, i as u32 / size.w);
        let inside = (21..621).contains(&x) && (20..1320).contains(&y);
        let edge = inside && (x == 21 || x == 620 || y == 20 || y == 1319);
        *px = match (inside, edge) {
            (_, true) => [0, 0, 255, 255],
            (true, _) => [20, 20, 20, 255],
            _ => [255, 0, 0, 255],
        };
    }
    let mut doc = Document::new(size);
    doc.add(pixelate((21.0, 20.0, 621.0, 1320.0), 1));
    for backend in [Backend::Hardware, Backend::Software] {
        let r = Renderer::new(backend).unwrap();
        let image = r.image(&picture).unwrap();
        let mut target = r.offscreen(Size { w: 2000, h: 1200 }).unwrap();
        for (left, column) in [(472.57, 500usize), (972.57, 1000)] {
            let view = ViewTransform {
                scale: 1.33,
                offset: PointF { x: left, y: 0.13 },
            };
            let ways = both_ways(&mut target, &image, &doc, view);
            // The blocks' means are nearly the box's dark inside; the picture there is a
            // red line half covered by blue.
            for y in 27..1200usize {
                let px = &ways[0].bgra[(y * 2000 + column) * 4..][..3];
                let dark = px.iter().all(|c| *c < 60);
                assert!(dark, "{backend:?} at {left}: {px:?} at {column},{y}");
            }
            assert_eq!(first_difference(&ways), None, "{backend:?} at {left}");
        }
    }
}

#[test]
fn a_pixelation_by_way_of_the_strip_is_as_drawn_directly() {
    let size = Size { w: 640, h: 130 };
    let mut picture = Bitmap::new(size);
    for (i, px) in picture.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i as u32 % size.w, i as u32 / size.w);
        let white = ((x + y) % 2) as u8 * 200;
        *px = [white + (y / 3) as u8, white + (x / 12) as u8, white, 255];
    }
    let (across, down) = ([21.0f32, 621.0], [20.0f32, 116.0]);
    let view = Size { w: 1100, h: 260 };
    let mut views = Vec::new();
    for scale in [0.37f32, 1.0, 1.33, 7.9] {
        for (at, pixel) in [3.0f32, 500.0, 1000.0].into_iter().enumerate() {
            for edge in 0..2 {
                let put = |pixel: f32, edge: f32| pixel + 0.5 - edge * scale;
                let row = [2.0, 130.0, 250.0][at];
                let offset = PointF {
                    x: put(pixel, across[edge]),
                    y: put(row, down[edge]),
                };
                views.push(ViewTransform { scale, offset });
            }
        }
    }
    let hw = Renderer::new(Backend::Hardware)
        .map(|r| r.backend())
        .unwrap_or(Backend::Software);
    let backends: &[Backend] = if hw == Backend::Software {
        &[Backend::Hardware]
    } else {
        &[Backend::Hardware, Backend::Software]
    };
    for &backend in backends {
        let r = Renderer::new(backend).unwrap();
        let image = r.image(&picture).unwrap();
        let mut target = r.offscreen(view).unwrap();
        let docs = [1, 10].map(|strength| {
            let mut doc = Document::new(size);
            doc.add(pixelate((across[0], down[0], across[1], down[1]), strength));
            doc
        });
        for (v, doc) in views.iter().zip(docs.iter().cycle()) {
            let differs = first_difference(&both_ways(&mut target, &image, doc, *v));
            let at = differs.map(|i| (i % view.w as usize, i / view.w as usize));
            assert_eq!(at, None, "{backend:?} at {v:?}");
        }
    }
}

fn pixelate((left, top, right, bottom): (f32, f32, f32, f32), strength: u8) -> Object {
    Object::Blur(Blur {
        rect: RectF {
            left,
            top,
            right,
            bottom,
        },
        look: BlurLook::Pixelate,
        strength,
    })
}

#[test]
fn panning_across_a_blur_feather_matches_a_fresh_view() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 156, h: 88 };
    let image = r.image(&patterned_bitmap(size.w, size.h)).unwrap();
    let backing = Backing {
        image: &image,
        origin: Point::default(),
    };
    for masked in [false, true] {
        let mut doc = Document::new(size);
        doc.add(blur_obj(107., 10., 142., 68., BlurLook::Blur));
        if masked {
            doc.add(Object::Redaction(snip_draw::Redaction {
                rect: RectF {
                    left: 78.,
                    top: 12.,
                    right: 102.,
                    bottom: 76.,
                },
            }));
        }
        let paint = |target: &mut Target, view| {
            let mut p = target.begin().unwrap();
            p.clear([0; 4]);
            paint_document(&mut p, Some(&backing), &doc, None, None, view);
            p.finish().unwrap();
            target.read_back().unwrap()
        };
        let mut kept = r.offscreen(size).unwrap();
        paint(&mut kept, ViewTransform::IDENTITY);
        for (scale, x, y) in [(1.5, -39., -8.), (2., -118., -52.), (4., -320., -188.)] {
            let view = ViewTransform {
                scale,
                offset: PointF { x, y },
            };
            let warm = paint(&mut kept, view);
            let cold = paint(&mut r.offscreen(size).unwrap(), view);
            let peak = warm
                .bgra
                .iter()
                .zip(&cold.bgra)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(peak <= 1, "{view:?}, masked={masked}, peak={peak}");
            assert_eq!(kept.res.scratch.made(), 1);
        }
    }
}

#[test]
fn crop_and_draft_box_changes_reach_through_a_chain_of_filters() {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 256, h: 64 };
    let mut src = Bitmap::new(size);
    for (i, p) in src.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *p = [
            0,
            0,
            if (120..135).contains(&(i % 256)) {
                255
            } else {
                0
            },
            255,
        ];
    }
    let image = r.image(&src).unwrap();
    let backing = Backing {
        image: &image,
        origin: Point::default(),
    };
    let mut doc = Document::new(size);
    // Each block reads half of the previous block. Only the first
    // touches the secret, and the third never touches the first.
    for x in [120., 135., 150.] {
        doc.add(blur_obj(x, 10., x + 30., 40., BlurLook::Pixelate));
    }
    for boxed in [false, true] {
        let mut target = r.offscreen(size).unwrap();
        for left in [10, 11, 135, 12, 135] {
            let clip = Rect {
                left: if boxed { 0 } else { left },
                top: 0,
                right: 256,
                bottom: 64,
            };
            let mask = Object::Redaction(snip_draw::Redaction {
                rect: Rect {
                    left: 0,
                    right: left,
                    ..clip
                }
                .into(),
            });
            let list = paint_list(&doc, boxed.then_some(&mask), None).within(clip);
            let paint = |target: &mut Target| {
                let mut p = target.begin().unwrap();
                p.clear([0; 4]);
                paint_document_list(
                    &mut p,
                    Some(&backing),
                    &list,
                    ViewTransform::IDENTITY,
                    None,
                    [0; 4],
                    false,
                    1.,
                );
                p.finish().unwrap();
                target.read_back().unwrap()
            };
            let result = paint(&mut target);
            assert_eq!(
                result,
                paint(&mut r.offscreen(size).unwrap()),
                "left {left}, box {boxed}"
            );
            assert_eq!(result.pixel(165, 25).unwrap()[2] == 0, left == 135);
            assert_eq!(target.res.scratch.made(), if left < 12 { 3 } else { 6 });
        }
    }
}

#[test]
fn overlapping_and_stroke_backed_blurs_keep_earlier_blur_cached_with_exact_pixels() {
    let r = Renderer::new(Backend::Software).unwrap();
    let bg = patterned_bitmap(480, 360);
    let bg_img = r.image(&bg).unwrap();
    let mut target = r.offscreen(bg.size).unwrap();

    let mut doc = Document::new(bg.size);
    let _id1 = doc.add(blur_obj(40.0, 40.0, 180.0, 160.0, BlurLook::Pixelate));
    let _stroke_id = doc.add(Object::Stroke(Stroke {
        points: vec![PointF { x: 100.0, y: 100.0 }, PointF { x: 300.0, y: 220.0 }].into(),
        color: Color {
            r: 230,
            g: 40,
            b: 30,
            a: 255,
        },
        width: 12.0,
        highlighter: false,
    }));
    let id2 = doc.add(blur_obj(120.0, 100.0, 260.0, 220.0, BlurLook::Blur));

    // Frame 1: Blur #1 direct-from-backing + Blur #2 over Blur #1 and the stroke.
    let f1 = render_doc(&r, &mut target, &bg_img, &doc, None, None);
    assert_eq!(target.res.scratch.made(), 2);

    // Frame 2: Drag Blur #2 while still overlapping both Blur #1 and the stroke.
    // Blur #1 must stay cached (`made` rises by 1, not 2).
    let moved2 = blur_obj(135.0, 110.0, 275.0, 230.0, BlurLook::Blur);
    let f2 = render_doc(&r, &mut target, &bg_img, &doc, Some(&moved2), Some(id2));
    assert_eq!(
        target.res.scratch.made(),
        3,
        "blur #1 must stay cached when overlapping blur #2 moves"
    );

    let mut fresh1 = r.offscreen(bg.size).unwrap();
    let f1_ref = render_doc(&r, &mut fresh1, &bg_img, &doc, None, None);
    assert_eq!(f1.bgra, f1_ref.bgra);

    let mut fresh2 = r.offscreen(bg.size).unwrap();
    let f2_ref = render_doc(&r, &mut fresh2, &bg_img, &doc, Some(&moved2), Some(id2));
    assert_eq!(f2.bgra, f2_ref.bgra);
}

#[test]
fn a_blur_dragged_shows_what_one_made_afresh_there_shows() {
    let r = Renderer::new(Backend::Software).unwrap();
    let bg = patterned_bitmap(640, 480);
    let bg_img = r.image(&bg).unwrap();
    let mut target = r.offscreen(bg.size).unwrap();
    let line = |y: f32| {
        Object::Stroke(Stroke {
            points: vec![
                PointF { x: 0.0, y },
                PointF {
                    x: 639.0,
                    y: y + 60.0,
                },
            ]
            .into(),
            color: Color {
                r: 230,
                g: 40,
                b: 30,
                a: 255,
            },
            width: 12.0,
            highlighter: false,
        })
    };
    // Over the plain picture, over a finished mark, over that and another blur; past the
    // picture's edge and back over where it was. A mark's smoothed edge may come out a
    // level different by where in a bitmap it is drawn; the picture itself may not.
    let plain = Document::new(bg.size);
    let mut marked = Document::new(bg.size);
    let _ = marked.add(line(150.0));
    let mut hidden = marked.clone();
    let _ = hidden.add(blur_obj(300.0, 180.0, 420.0, 260.0, BlurLook::Blur));
    for (name, doc, at_most) in [
        ("plain", plain, 0),
        ("marked", marked, 1),
        ("hidden", hidden, 1),
    ] {
        for x in [-30.0, 60.0, 71.0, 260.0, 330.0, 565.0, 90.0] {
            let b = blur_obj(
                x,
                120.0 + x / 4.0,
                x + 110.0,
                230.0 + x / 4.0,
                BlurLook::Blur,
            );
            let kept = render_doc(&r, &mut target, &bg_img, &doc, Some(&b), None);
            let mut fresh = r.offscreen(bg.size).unwrap();
            let afresh = render_doc(&r, &mut fresh, &bg_img, &doc, Some(&b), None);
            let worst = |a: &Bitmap, b: &Bitmap| {
                let off = a.bgra.iter().zip(&b.bgra).map(|(a, b)| a.abs_diff(*b));
                off.max().unwrap_or(0)
            };
            let off = worst(&kept, &afresh);
            assert!(off <= at_most, "{name}: a blur at {x} is off by {off}");
            // And let go there, it is the same picture.
            let mut done = doc.clone();
            let _ = done.add(b);
            let finished = render_doc(&r, &mut fresh, &bg_img, &done, None, None);
            let off = worst(&kept, &finished);
            assert!(off <= at_most, "{name}: let go at {x}, off by {off}");
        }
    }
}
