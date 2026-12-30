use super::*;
use crate::fixtures::rect;
use proptest::prelude::*;

#[test]
fn approved_sizes_and_half_open_edges() {
    let source = rect(20, 40, 500, 340);
    let shape = Shape::default();
    let layout = Layout::new(source, shape).unwrap();
    assert_eq!(layout.size(), Size { w: 584, h: 404 });
    assert_eq!(layout.picture(), rect(52, 52, 532, 352));
    assert_eq!(layout.radius(), 12.);
    assert_eq!(layout.shadow(), 0.55);
    assert_eq!(
        layout.source_at(Point { x: 52, y: 52 }),
        Some(Point { x: 20, y: 40 })
    );
    assert_eq!(layout.source_at(Point { x: 532, y: 52 }), None);
    assert_eq!(layout.source_at(Point { x: 100, y: 352 }), None);
    for (ratio, w, h) in [
        (Ratio::Wide, 719, 404),
        (Ratio::Standard, 584, 438),
        (Ratio::Square, 584, 584),
    ] {
        let layout = Layout::new(source, Shape { ratio, ..shape }).unwrap();
        assert_eq!(layout.size(), Size { w, h });
    }
}

#[test]
fn refuse_overflow_and_large_ratios_before_allocating() {
    let shape = Shape {
        space: 0,
        ..Shape::default()
    };
    for bad in [
        Rect::default(),
        rect(i32::MIN, 0, i32::MAX, 1),
        rect(0, 0, 65537, 1),
        rect(0, 0, 16385, 16384),
    ] {
        assert!(Layout::new(bad, shape).is_none());
    }
    let at_limit = Layout::new(rect(0, 0, 65536, 4096), shape).unwrap();
    assert_eq!(at_limit.byte_len(), 1 << 30);
    assert!(
        Layout::new(
            rect(0, 0, 100, 30000),
            Shape {
                ratio: Ratio::Wide,
                ..shape
            }
        )
        .is_none()
    );
    assert_eq!(Layout::new(rect(0, 0, 1, 1), shape).unwrap().radius(), 0.5);
}

proptest! {
    #[test]
    fn integer_pixels_round_trip_with_odd_surplus(
        x in -4000..4000i32, y in -4000..4000i32, w in 1..5000i32, h in 1..5000i32,
        space in 0..=100u8, index in 0..4usize, i in any::<u16>(), j in any::<u16>()
    ) {
        let ratio = [Ratio::Auto, Ratio::Wide, Ratio::Standard, Ratio::Square][index];
        let crop = rect(x, y, x + w, y + h);
        let layout = Layout::new(crop, Shape { space, ratio, ..Shape::default() }).unwrap();
        let p = layout.picture();
        prop_assert_eq!(p.size(), crop.size());
        prop_assert!(p.left.min(p.top) >= i32::from(space));
        prop_assert!((layout.size().w as i32 - p.right - p.left).abs() <= 1);
        prop_assert!((layout.size().h as i32 - p.bottom - p.top).abs() <= 1);
        let src = Point { x: x + i32::from(i) % w, y: y + i32::from(j) % h };
        let out = layout.output_at(src).unwrap();
        prop_assert_eq!(layout.source_at(out), Some(src));
    }
}
