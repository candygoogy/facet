//! Focused edge-case tests for Frame and Spotlight in `snip-draw`.

use snip_draw::frame::{Background, Frame, accent};
use snip_draw::spotlight::{Light, Spotlight};
use snip_draw::{Document, Object, PictureChange, Redaction};
use snip_geometry::frame::{Layout, Ratio, Shape};
use snip_geometry::{Point, Rect, RectF, Size};

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

#[test]
fn frame_tall_65536_limits_and_crop() {
    let size = Size { w: 16, h: 65_536 };
    let mut doc = Document::new(size);
    let default_frame = Frame {
        shape: Shape::default(),
        background: Background::Colour([10, 20, 30]),
    };
    // Default padding (+104 px height) exceeds 65,536 and must be refused before history changes.
    assert!(!doc.set_frame(Some(default_frame.clone())));
    assert!(!doc.can_undo());

    // Square ratio at 65,536 height exceeds the 1 GiB pixel limit and must be refused.
    let square = Frame {
        shape: Shape {
            space: 0,
            ratio: Ratio::Square,
            ..Shape::default()
        },
        background: Background::None,
    };
    assert!(!doc.set_frame(Some(square)));
    assert!(!doc.can_undo());

    // Zero padding with Auto ratio fits exactly at 65,536 height.
    let tight = Frame {
        shape: Shape {
            space: 0,
            ratio: Ratio::Auto,
            ..Shape::default()
        },
        background: Background::None,
    };
    assert!(doc.set_frame(Some(tight)));
    assert_eq!(doc.frame_layout().unwrap().size(), size);
    assert!(doc.undo());
    assert!(doc.frame().is_none());

    // Crop first, then default Frame succeeds; uncropping while framed is refused cleanly.
    let crop = rect(0, 100, 16, 200);
    assert!(doc.set_crop(Some(crop)));
    assert!(doc.set_frame(Some(default_frame)));
    assert_eq!(doc.frame_layout().unwrap().size(), Size { w: 120, h: 204 });
    let rev = doc.revision();
    assert!(!doc.set_crop(None));
    assert_eq!(doc.revision(), rev);

    // Undo removes Frame first, then restores the full 65,536 height.
    assert!(doc.undo());
    assert!(doc.frame().is_none());
    assert_eq!(doc.crop(), Some(crop));
    assert!(doc.undo());
    assert_eq!(doc.crop(), None);
}
