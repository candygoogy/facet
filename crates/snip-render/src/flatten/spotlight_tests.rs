use super::*;
use snip_draw::{
    Blur, BlurLook, Redaction,
    spotlight::{Light, Spotlight},
};
fn rect(x: i32, w: i32) -> Rect {
    Rect {
        left: x,
        top: 14,
        right: x + w,
        bottom: 76,
    }
}
pub(super) fn lit(size: Size, blur: u8) -> Document {
    let mut doc = Document::new(size);
    doc.set_spotlight(
        Spotlight {
            dim: 60,
            blur,
            lights: [rect(30, 40), rect(60, 40)]
                .map(|rect| Light { rect, part: None })
                .into(),
        },
        false,
    );
    doc
}
#[test]
fn a_pixelated_area_keeps_its_mosaic_under_a_blurred_spotlight() {
    let size = Size { w: 300, h: 200 };
    let mut base = Bitmap::new(size);
    for (i, p) in base.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let v = 120 + (i * 37 % 60) as u8;
        *p = [v, v, v, 255];
    }
    let whole = Region::Rect(Rect {
        left: 0,
        top: 0,
        right: 300,
        bottom: 200,
    });
    for backend in [crate::Backend::Hardware, crate::Backend::Software] {
        // A PC without a graphics card still checks the software renderer.
        let Ok(r) = Renderer::new(backend) else {
            continue;
        };
        let mosaic = |blur| {
            let mut doc = lit(size, blur);
            doc.add(Object::Blur(Blur {
                rect: Rect {
                    left: 150,
                    top: 100,
                    right: 240,
                    bottom: 140,
                }
                .into(),
                look: BlurLook::Pixelate,
                strength: 6,
            }));
            let out = flatten(&r, &base, &doc, Point::default(), &whole).unwrap();
            out.pixel(195, 120).unwrap()[0]
        };
        let plain = mosaic(0);
        for blur in [1, 20, 100].repeat(4) {
            assert!(mosaic(blur).abs_diff(plain) <= 3, "{backend:?} blur {blur}");
        }
    }
}

#[test]
fn exact_edges_union_and_premultiplied_alpha_survive_a_crop() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 200, h: 100 };
    let mut base = Bitmap::new(size);
    for px in base.bgra.as_chunks_mut::<4>().0 {
        *px = [100, 50, 25, 128];
    }
    let mut doc = lit(size, 0);
    let crop = Rect {
        left: 10,
        top: 4,
        right: 180,
        bottom: 92,
    };
    doc.set_crop(Some(crop));
    let b = flatten(&r, &base, &doc, Point::default(), &Region::Rect(crop)).unwrap();
    for x in 0..170 {
        let expected = if (20..90).contains(&x) {
            [100, 50, 25, 128]
        } else {
            [40, 20, 10, 128]
        };
        assert_eq!(b.pixel(x, 14), Some(expected), "at {x}");
        // At the very top only the outer four pixels curve. The
        // overlapping join stays lit all the way across.
        let edge = b.pixel(x, 10).unwrap();
        assert_eq!(edge[3], 128);
        if !(20..24).contains(&x) && !(86..90).contains(&x) {
            assert_eq!(edge, expected, "at {x}");
        } else {
            assert!(edge[0] < 100);
            let inner = if x < 24 { x + 1 } else { x - 1 };
            assert!(edge[0] < b.pixel(inner, 10).unwrap()[0], "at {x}: {edge:?}");
        }
        assert_eq!(b.pixel(x, 9), Some([40, 20, 10, 128]));
    }
}

#[test]
fn no_plain_rows_or_unprotected_samples_in_the_background() {
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 1024, h: 384 };
    let crop = Rect {
        left: 0,
        top: 0,
        right: 1024,
        bottom: 384,
    };
    let mut doc = lit(size, 90);
    let box_area = rect(270, 60);
    doc.add(Object::Redaction(Redaction {
        rect: RectF::from(box_area),
    }));
    let mut base = Bitmap::new(size);
    for (i, p) in base.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *p = [if i % 2 == 0 { 0 } else { 250 }, 120, 70, 255];
    }
    let image = r.image(&base).unwrap();
    assert!(painted_rows(&r, &base, &image, &doc, crop).is_none());
    let paint = |b: &Bitmap| flatten(&r, b, &doc, Point::default(), &Region::Rect(crop)).unwrap();
    let a = paint(&base);
    assert_eq!(a.pixel(300, 50), Some([0, 0, 0, 255]));
    assert!(a.pixel(140, 46).unwrap()[0] > 20);
    for y in 14..76 {
        for x in 270..330 {
            let i = (y * 1024 + x) * 4;
            base.bgra[i..i + 4].copy_from_slice(&[0, 255, 255, 255]);
        }
    }
    assert!(a == paint(&base));
    for look in [BlurLook::Pixelate, BlurLook::Blur] {
        let mut doc = lit(size, 90);
        doc.add(Object::Blur(Blur {
            rect: RectF::from(box_area),
            look,
            strength: 5,
        }));
        let render =
            |src: &Bitmap| flatten(&r, src, &doc, Point::default(), &Region::Rect(crop)).unwrap();
        let a = render(&base);
        let mut other = base.clone();
        for y in 14..76 {
            let i = (y * 1024 + 270) * 4;
            other.bgra[i..i + 240].fill(255);
        }
        let b = render(&other);
        for x in [254, 255, 256, 257, 260, 340, 341, 345] {
            assert_eq!(a.pixel(x, 48), b.pixel(x, 48));
        }
    }
}

#[test]
fn text_and_pen_are_both_above_the_dim_and_softness() {
    use snip_draw::{Color, Stroke, TextBox};
    let r = Renderer::new(crate::Backend::Software).unwrap();
    let size = Size { w: 290, h: 140 };
    let mut b = Bitmap::new(size);
    for px in b.bgra.as_chunks_mut::<4>().0 {
        *px = [100, 100, 100, 255];
    }
    let mut doc = lit(size, 60);
    let crop = Rect {
        left: 0,
        top: 0,
        right: 290,
        bottom: 140,
    };
    let render =
        |doc: &Document| flatten(&r, &b, doc, Point::default(), &Region::Rect(crop)).unwrap();
    let base = render(&doc);
    assert_eq!(base.pixel(160, 110), Some([40, 40, 40, 255]));
    doc.add(Object::Stroke(Stroke {
        points: vec![PointF { x: 152., y: 110. }, PointF { x: 240., y: 110. }].into(),
        color: Color {
            r: 255,
            g: 0,
            b: 0,
            a: 255,
        },
        width: 5.,
        highlighter: false,
    }));
    doc.add(Object::Text(TextBox {
        rect: RectF {
            left: 138.,
            top: 4.,
            right: 280.,
            bottom: 95.,
        },
        text: "Light".into(),
        ..TextBox::default()
    }));
    let output = render(&doc);
    assert_eq!(output.pixel(160, 110), Some([0, 0, 255, 255]));
    let mut plain = doc.copy_for_painting();
    plain.set_spotlight(Spotlight::default(), false);
    let plain = render(&plain);
    assert!((4..92).any(|y| {
        (137..278).any(|x| {
            output.pixel(x, y) == plain.pixel(x, y) && output.pixel(x, y) != base.pixel(x, y)
        })
    }));
}
