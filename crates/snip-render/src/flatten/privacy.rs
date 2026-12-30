use super::*;
use snip_draw::{Blur, BlurLook, Redaction};

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn pair(size: Size, secret: Rect) -> [Bitmap; 2] {
    let mut a = Bitmap::new(size);
    for px in a.bgra.as_chunks_mut::<4>().0 {
        *px = [0, 0, 0, 255];
    }
    let mut b = a.clone();
    for y in secret.top..secret.bottom {
        for x in secret.left..secret.right {
            b.bgra[(y as usize * size.w as usize + x as usize) * 4 + 2] = 255;
        }
    }
    [a, b]
}

fn filter(area: Rect, look: BlurLook) -> Object {
    Object::Blur(Blur {
        rect: area.into(),
        look,
        strength: 5,
    })
}

fn identical([a, b]: [Bitmap; 2]) {
    assert_eq!(a.size, b.size);
    let count = a.bgra.iter().zip(&b.bgra).filter(|(x, y)| x != y).count();
    assert_eq!(count, 0, "hidden source changed the result");
}

#[test]
fn crop_limits_the_blur_source() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 256, h: 128 };
    let crop = rect(64, 0, 256, 128);
    let mut doc = Document::new(size);
    doc.set_crop(Some(crop));
    doc.add(filter(rect(64, 20, 130, 100), BlurLook::Blur));
    identical(
        pair(size, rect(0, 0, 64, 128))
            .map(|base| flatten(&r, &base, &doc, Point::default(), &Region::Rect(crop)).unwrap()),
    );
}

#[test]
fn a_monitor_selection_limits_filters_even_without_an_editor_crop() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 256, h: 128 };
    let crop = rect(64, 0, 256, 128);
    let mut doc = Document::new(size);
    doc.add(filter(rect(64, 20, 130, 100), BlurLook::Blur));
    identical(pair(size, rect(0, 0, 64, 128)).map(|base| {
        let image = r.image(&base).unwrap();
        flatten_parts(&r, &[(&image, Point::default())], &doc, &Region::Rect(crop)).unwrap()
    }));
}

#[test]
fn later_black_box_limits_the_blur_source() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 256, h: 128 };
    let crop = rect(31, 11, 214, 105);
    let secret = rect(64, 23, 100, 97);
    let mut doc = Document::new(size);
    doc.set_crop(Some(crop));
    doc.add(filter(rect(100, 23, 165, 97), BlurLook::Blur));
    doc.add(Object::Redaction(Redaction {
        rect: secret.into(),
    }));
    identical(
        pair(size, secret)
            .map(|base| flatten(&r, &base, &doc, Point::default(), &Region::Rect(crop)).unwrap()),
    );
}

#[test]
fn filters_cannot_relay_a_secret_across_bands_or_history() {
    use snip_draw::{
        frame::{Background, Frame},
        spotlight::{Light, Spotlight},
    };
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 640, h: 640 };
    let crop = rect(31, 11, 614, 605);
    let secret = rect(64, 223, 100, 297);
    for first in [false, true] {
        let mut doc = Document::new(size);
        doc.set_crop(Some(crop));
        let mask = Object::Redaction(Redaction {
            rect: secret.into(),
        });
        if first {
            doc.add(mask.clone());
        }
        doc.add(filter(rect(15, 210, 165, 310), BlurLook::Pixelate));
        doc.add(filter(rect(32, 223, 165, 297), BlurLook::Blur));
        if !first {
            doc.add(mask);
        }
        assert!(doc.undo() && doc.redo());
        let pictures = pair(size, secret);
        let mut inputs = pair(size, rect(0, 0, 31, 640));
        inputs[1]
            .bgra
            .iter_mut()
            .zip(&pictures[1].bgra)
            .for_each(|(a, b)| *a |= *b);
        let images = inputs.each_ref().map(|b| r.image(b).unwrap());
        for spot in [false, true] {
            if spot {
                doc.set_spotlight(
                    Spotlight {
                        dim: 60,
                        blur: 100,
                        lights: [
                            rect(53, 242, 99, 265),
                            rect(70, 223, 128, 269),
                            rect(120, 250, 154, 292),
                        ]
                        .map(|rect| Light { rect, part: None })
                        .into(),
                    },
                    false,
                );
                assert!(doc.undo() && doc.redo());
            }
            let render = |i: usize| {
                flatten_image(
                    &r,
                    &inputs[i],
                    &images[i],
                    &doc,
                    Point::default(),
                    &Region::Rect(crop),
                )
                .unwrap()
            };
            let full = [0, 1].map(render);
            identical([0, 1].map(|i| {
                paint_in_bands(
                    &r,
                    size,
                    Some(&images[i]),
                    &doc,
                    Point::default(),
                    crop,
                    (256, 256),
                )
                .unwrap()
            }));
            if !spot {
                identical([0, 1].map(|i| {
                    let (_, mut job) =
                        start_painted_strip(&r, &inputs[i], &images[i], &doc, crop).unwrap();
                    job.wait().unwrap().unwrap()
                }));
            }
            let frame = Frame {
                shape: Default::default(),
                background: Background::Match(0),
            };
            identical(
                full.each_ref()
                    .map(|b| crate::frame::compose(b.clone(), &doc, crop, Some(&frame)).unwrap()),
            );
            identical(full);
        }
    }
}

#[test]
fn preview_drops_old_filter_results_on_crop_and_redo() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 256, h: 128 };
    let crop = rect(64, 0, 256, 128);
    for boxed in [false, true] {
        let mut doc = Document::new(size);
        doc.add(filter(rect(64, 20, 130, 100), BlurLook::Blur));
        let mut target = r.offscreen(crop.size()).unwrap();
        let image = r.image(&pair(size, rect(0, 0, 64, 128))[1]).unwrap();
        let mut show = |doc: &Document| {
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 255]);
            paint_document(
                &mut p,
                Some(&Backing {
                    image: &image,
                    origin: Point::default(),
                }),
                doc,
                None,
                None,
                ViewTransform {
                    scale: 1.,
                    offset: PointF { x: -64., y: 0. },
                },
            );
            p.finish().unwrap();
            target.read_back().unwrap().pixel(0, 64).unwrap()[2]
        };
        let plain = show(&doc);
        assert!(plain > 0);
        if boxed {
            doc.add(Object::Redaction(Redaction {
                rect: rect(0, 0, 64, 128).into(),
            }));
        } else {
            doc.set_crop(Some(crop));
        }
        assert_eq!(show(&doc), 0);
        assert!(doc.undo());
        assert_eq!(show(&doc), plain);
        assert!(doc.redo());
        assert_eq!(show(&doc), 0);
    }
}

#[test]
fn rounded_frame_paints_new_and_changed_filters_on_a_cold_target() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 256, h: 128 };
    let area = rect(0, 0, 256, 128);
    let source = pair(size, rect(0, 0, 115, 128))[1].clone();
    for look in [BlurLook::Blur, BlurLook::Pixelate] {
        let mut doc = Document::new(size);
        for fresh in [true, false] {
            let image = r.image(&source).unwrap();
            let mut target = r.offscreen(size).unwrap();
            for left in [90, 95] {
                doc.add(filter(rect(left, 20, 140, 80), look));
                let backing = Backing {
                    image: &image,
                    origin: Point::default(),
                };
                let mut p = target.begin().unwrap();
                p.clear([0; 4]);
                let list = crate::paint_list(&doc, None, None);
                let filters = list.prepare_filters(&mut p, Some(&backing), ViewTransform::IDENTITY);
                p.clip_round_rect(area.into(), 12., |p| {
                    p.bitmap(&image, area, area.into());
                    filters.paint(
                        p,
                        Some(&backing),
                        &list,
                        ViewTransform::IDENTITY,
                        None,
                        [0; 4],
                        false,
                        1.,
                    );
                });
                p.finish().unwrap();
                let got = target.read_back().unwrap();
                let expected =
                    flatten(&r, &source, &doc, Point::default(), &Region::Rect(area)).unwrap();
                assert_eq!(got.pixel(0, 0), Some([0; 4]));
                assert_eq!(got.pixel(114, 55), expected.pixel(114, 55));
                assert!(doc.undo());
            }
            if fresh {
                r.simulate_device_lost();
                r.recover_if_lost().unwrap();
            }
        }
    }
}
