//! Focused edge-case tests for Frame and Spotlight in `snip-draw`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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
fn frame_one_pixel_layout_and_accent() {
    let source = rect(0, 0, 1, 1);
    for ratio in [Ratio::Auto, Ratio::Wide, Ratio::Standard, Ratio::Square] {
        let shape = Shape {
            ratio,
            ..Shape::default()
        };
        let layout = Layout::new(source, shape).unwrap();
        assert_eq!(layout.picture().size(), Size { w: 1, h: 1 });
        assert_eq!(layout.radius(), 0.5);
        let p = layout.output_at(Point { x: 0, y: 0 }).unwrap();
        assert_eq!(layout.source_at(p), Some(Point { x: 0, y: 0 }));
    }

    let layout = Layout::new(source, Shape::default()).unwrap();
    let mut doc = Document::new(Size { w: 1, h: 1 });
    let red = accent(layout, &doc, |_| [0, 0, 200, 255]);
    assert_eq!(red, Some(0.0));
    assert_eq!(accent(layout, &doc, |_| [0, 0, 0, 0]), None);
    assert_eq!(accent(layout, &doc, |_| [100, 100, 100, 255]), None);

    doc.add(Object::Redaction(Redaction {
        rect: RectF::from(source),
    }));
    assert_eq!(
        accent(layout, &doc, |_| panic!("redacted pixel read")),
        None
    );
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

#[test]
fn spotlight_edge_and_out_of_bounds_lights() {
    let mut tiny = Document::new(Size { w: 1, h: 1 });
    assert!(tiny.set_spotlight(
        Spotlight {
            lights: vec![Light {
                rect: rect(0, 0, 1, 1),
                part: None,
            }],
            dim: 60,
            blur: 0,
        },
        false,
    ));

    let mut doc = Document::new(Size { w: 100, h: 80 });
    // 1-px strips touching every edge and corner fit inside the canvas.
    for edge in [
        rect(0, 0, 1, 80),
        rect(99, 0, 100, 80),
        rect(0, 0, 100, 1),
        rect(0, 79, 100, 80),
    ] {
        assert!(doc.set_spotlight(
            Spotlight {
                lights: vec![Light {
                    rect: edge,
                    part: None,
                }],
                dim: 60,
                blur: 0,
            },
            false,
        ));
    }

    // Out-of-bounds lights, >3 lights, or out-of-range dim/blur are rejected.
    let before = doc.revision();
    for bad in [
        Spotlight {
            lights: vec![Light {
                rect: rect(-1, 0, 10, 10),
                part: None,
            }],
            dim: 60,
            blur: 0,
        },
        Spotlight {
            lights: vec![Light {
                rect: rect(90, 0, 101, 10),
                part: None,
            }],
            dim: 60,
            blur: 0,
        },
        Spotlight {
            lights: vec![Light {
                rect: rect(0, 70, 10, 81),
                part: None,
            }],
            dim: 60,
            blur: 0,
        },
        Spotlight {
            lights: vec![
                Light {
                    rect: rect(0, 0, 10, 10),
                    part: None,
                },
                Light {
                    rect: rect(10, 0, 20, 10),
                    part: None,
                },
                Light {
                    rect: rect(20, 0, 30, 10),
                    part: None,
                },
                Light {
                    rect: rect(30, 0, 40, 10),
                    part: None,
                },
            ],
            dim: 60,
            blur: 0,
        },
        Spotlight {
            lights: vec![Light {
                rect: rect(0, 0, 10, 10),
                part: None,
            }],
            dim: 19,
            blur: 0,
        },
        Spotlight {
            lights: vec![Light {
                rect: rect(0, 0, 10, 10),
                part: None,
            }],
            dim: 91,
            blur: 0,
        },
        Spotlight {
            lights: vec![Light {
                rect: rect(0, 0, 10, 10),
                part: None,
            }],
            dim: 60,
            blur: 101,
        },
    ] {
        assert!(!doc.set_spotlight(bad, false));
        assert_eq!(doc.revision(), before);
    }
}

#[test]
fn crop_frame_and_spotlight_undo_order() {
    let mut doc = Document::new(Size { w: 200, h: 120 });
    let crop = rect(20, 10, 140, 90);
    let frame = Frame {
        shape: Shape {
            space: 20,
            ..Shape::default()
        },
        background: Background::Colour([30, 60, 90]),
    };
    let spot = Spotlight {
        lights: vec![Light {
            rect: rect(30, 20, 80, 60),
            part: None,
        }],
        dim: 60,
        blur: 15,
    };

    // Order 1: crop -> frame -> undo -> undo -> redo -> redo.
    assert!(doc.set_crop(Some(crop)));
    assert!(doc.set_frame(Some(frame.clone())));
    assert_eq!(doc.picture_change(), PictureChange::Paint);
    assert_eq!(doc.frame_layout().unwrap().size(), Size { w: 160, h: 120 });
    assert!(doc.undo());
    assert!(doc.frame().is_none());
    assert_eq!(doc.crop(), Some(crop));
    assert_eq!(doc.picture_change(), PictureChange::Crop);
    assert!(doc.undo());
    assert_eq!(doc.crop(), None);
    assert_eq!(doc.picture_change(), PictureChange::Original);
    assert!(doc.redo() && doc.redo());
    assert_eq!(doc.crop(), Some(crop));
    assert_eq!(doc.frame(), Some(&frame));

    // Order 2: frame -> spotlight -> crop -> undo -> redo.
    let mut doc2 = Document::new(Size { w: 200, h: 120 });
    assert!(doc2.set_frame(Some(frame.clone())));
    assert!(doc2.set_spotlight(spot.clone(), false));
    assert!(doc2.set_crop(Some(crop)));
    assert_eq!(doc2.frame_layout().unwrap().size(), Size { w: 160, h: 120 });
    assert_eq!(doc2.spotlight(), Some(&spot));
    assert!(doc2.undo());
    assert_eq!(doc2.crop(), None);
    assert_eq!(doc2.frame_layout().unwrap().size(), Size { w: 240, h: 160 });
    assert_eq!(doc2.spotlight(), Some(&spot));
    assert!(doc2.redo());
    assert_eq!(doc2.crop(), Some(crop));
    assert_eq!(doc2.frame_layout().unwrap().size(), Size { w: 160, h: 120 });
}
