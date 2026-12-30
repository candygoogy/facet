use super::*;
use crate::{Blur, BlurLook, Redaction};
use snip_geometry::{RectF, Size};

#[test]
fn sampling_skips_every_hidden_pixel_before_reading() {
    let source = Rect {
        left: 10,
        top: 20,
        right: 80,
        bottom: 60,
    };
    let layout = Layout::new(source, Shape::default()).unwrap();
    let mut doc = Document::new(Size { w: 100, h: 100 });
    // Reversed, fractional edges, overlapping objects and a feathered blur.
    doc.add(Object::Redaction(Redaction {
        rect: RectF {
            left: 25.2,
            top: 60.,
            right: 10.,
            bottom: 20.,
        },
    }));
    doc.add(Object::Blur(Blur {
        rect: RectF {
            left: 23.,
            top: 20.,
            right: 35.2,
            bottom: 60.,
        },
        look: BlurLook::Pixelate,
        strength: 5,
    }));
    doc.add(Object::Blur(Blur {
        rect: RectF {
            left: 40.,
            top: 20.,
            right: 50.,
            bottom: 60.,
        },
        look: BlurLook::Blur,
        strength: 2,
    }));
    let mut count = 0;
    let sample = accent(layout, &doc, |p| {
        assert!(source.contains(p));
        assert!(p.x >= 54);
        assert!(p.x != 79 || p.y != 59);
        count += 1;
        [114, 145, 63, 255]
    });
    assert!(count > 0);
    assert!((sample.unwrap() - 157.).abs() < 1.);
    doc.add(Object::Redaction(Redaction {
        rect: source.into(),
    }));
    assert_eq!(accent(layout, &doc, |_| panic!("hidden sample")), None);
}

#[test]
fn accent_is_bounded_and_finds_colour_in_a_mostly_white_picture() {
    let size = Size { w: 3840, h: 2160 };
    let layout = Layout::new(
        Rect {
            right: 3840,
            bottom: 2160,
            ..Rect::default()
        },
        Shape::default(),
    )
    .unwrap();
    let doc = Document::new(size);
    let mut reads = 0;
    let found = accent(layout, &doc, |p| {
        reads += 1;
        if p.x < 80 {
            [0, 0, 180, 255]
        } else {
            [254, 255, 255, 255]
        }
    });
    assert_eq!(found, Some(0.));
    assert!(reads <= 128 * 128);
    assert_eq!(accent(layout, &doc, |_| [0, 0, 0, 0]), None);
    assert_eq!(accent(layout, &doc, |_| [128, 128, 128, 255]), None);
}
