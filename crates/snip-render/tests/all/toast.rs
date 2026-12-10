//! The "copied" toast: placement (pure), and pictures on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::rect;
use snip_geometry::{Bitmap, Size};
use snip_render::{
    Backend, ColorFormat, Renderer, Surface, ToastColour, ToastKind, ToastMessage, ToastSays,
    ToastView, assert_picture, paint_toast, paint_toast_surface, toast_layout, toast_message_width,
    toast_rect, toast_text, toast_text_width,
};

#[test]
fn toast_sits_top_centre_of_the_work_area() {
    // 100 %: 40 DIPs of padding and icon, the text, 16 more; 16 DIPs down, 40 high.
    let r = toast_rect(rect(0, 0, 1920, 1032), 100, 191.4);
    assert_eq!(r, rect(836, 16, 1084, 56));
    // A second monitor left of the primary one, at 150 %, its taskbar at the top: the
    // toast goes under the work area's top, centred on that monitor.
    let r = toast_rect(rect(-2560, 72, 0, 1440), 150, 288.0);
    assert_eq!(r, rect(-1466, 96, -1094, 156));
    assert_eq!((r.left + r.right) / 2, -1280);
}

#[test]
fn toast_width_follows_its_text() {
    let r = Renderer::new(Backend::Software).unwrap();
    let w100 = toast_text_width(&r, toast_text(false), 100).unwrap();
    let w150 = toast_text_width(&r, toast_text(false), 150).unwrap();
    // "Screenshot copied to clipboard" in 14 px Segoe UI Variable: about 192 px.
    assert!((170.0..215.0).contains(&w100), "{w100}");
    assert!((w150 / w100 - 1.5).abs() < 0.05, "{w100} {w150}");
    // "Screenshot copied and saved" is a little shorter.
    let saved = toast_text_width(&r, toast_text(true), 100).unwrap();
    assert!(saved > 150.0 && saved < w100, "{saved} {w100}");
}

/// Room around the toast in the pictures, so its corners show.
const MARGIN: i32 = 16;

/// The toast at 100 % over a plain desktop, saying `text`, with the acrylic layers it
/// paints over Windows' backdrop (the backdrop itself is Windows' and cannot be painted
/// here).
fn toast_picture(dark: bool, text: &str) -> Bitmap {
    toast_message_picture(
        dark,
        ToastMessage {
            kind: ToastKind::Done,
            text,
        },
    )
}

/// [`toast_picture`] saying `message`, with its icon.
fn toast_message_picture(dark: bool, message: ToastMessage<'_>) -> Bitmap {
    toast_painted(dark, message, Surface::System, &paint_toast).0
}

/// The toast saying `message` over a plain desktop, painted by `paint` on `surface`, and
/// its layout.
fn toast_painted(
    dark: bool,
    message: ToastMessage<'_>,
    surface: Surface,
    paint: &dyn Fn(&mut snip_render::Painter<'_>, &ToastView<'_>),
) -> (Bitmap, snip_render::ToastLayout) {
    let scale = 100;
    let r = Renderer::new(Backend::Software).unwrap();
    let placed = toast_rect(
        rect(0, 0, 600, 400),
        scale,
        toast_message_width(&r, &message, scale).unwrap(),
    );
    let toast = rect(
        MARGIN,
        MARGIN,
        MARGIN + placed.right - placed.left,
        MARGIN + placed.bottom - placed.top,
    );
    let layout = toast_layout(toast, scale);
    let size = Size {
        w: (toast.right + MARGIN) as u32,
        h: (toast.bottom + MARGIN) as u32,
    };
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear(if dark {
        [0x20, 0x20, 0x20, 0xff]
    } else {
        [0xe8, 0xe4, 0xe0, 0xff]
    });
    paint(
        &mut p,
        &ToastView {
            layout: &layout,
            message,
            dark,
            surface,
        },
    );
    p.finish().unwrap();
    (t.read_back().unwrap(), layout)
}

/// A newer toast taking the window over paints the surface alone under its cross-fade:
/// exactly the full toast with its icon and text out of the way (laid out outside it and
/// clipped off, the way it was painted before), and the full toast away from them.
#[test]
fn the_surface_alone_is_the_full_toast_without_icon_and_text() {
    let message = ToastMessage {
        kind: ToastKind::Done,
        text: toast_text(false),
    };
    let without_insides = |p: &mut snip_render::Painter<'_>, view: &ToastView<'_>| {
        let l = view.layout;
        let away = (l.toast.bottom - l.toast.top) * 4;
        let moved = snip_render::ToastLayout {
            icon: l.icon.translate(0, away),
            text: l.text.translate(0, away),
            ..l.clone()
        };
        p.clip(l.toast.into(), |p| {
            paint_toast(
                p,
                &ToastView {
                    layout: &moved,
                    ..*view
                },
            );
        });
    };
    for dark in [true, false] {
        for surface in [Surface::System, Surface::Solid] {
            let (full, layout) = toast_painted(dark, message, surface, &paint_toast);
            let (bare, _) = toast_painted(dark, message, surface, &paint_toast_surface);
            let (reference, _) = toast_painted(dark, message, surface, &without_insides);
            assert!(bare == reference, "{dark} {surface:?}");
            let insides = |x: i32, y: i32| {
                [layout.icon, layout.text]
                    .iter()
                    .any(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
            };
            let mut differ = 0;
            for y in 0..full.size.h {
                for x in 0..full.size.w {
                    let (f, b) = (full.pixel(x, y).unwrap(), bare.pixel(x, y).unwrap());
                    if insides(x as i32, y as i32) {
                        differ += usize::from(f != b);
                    } else {
                        assert_eq!(b, f, "{dark} {surface:?} at {x},{y}");
                    }
                }
            }
            assert!(differ > 100, "{dark} {surface:?}: the icon and text show");
        }
    }
}

#[test]
fn toast_pictures() {
    for (theme, dark) in [("dark", true), ("light", false)] {
        assert_picture(
            &format!("toast-copied-{theme}"),
            &toast_picture(dark, toast_text(false)),
        );
        assert_picture(
            &format!("toast-saved-{theme}"),
            &toast_picture(dark, toast_text(true)),
        );
    }
}

/// Any other line the top-centre toast is given (the video helper's "A recording is
/// already running"): its kind's icon, its text, its kind's hold.
#[test]
fn toast_says_a_line() {
    let says = ToastSays::Say(ToastKind::Problem, "A recording is already running");
    assert_eq!(says.kind(), ToastKind::Problem);
    assert_eq!(says.text(), "A recording is already running");
    assert_eq!(ToastSays::Copied.kind(), ToastKind::Done);
    let message = ToastMessage {
        kind: says.kind(),
        text: says.text(),
    };
    for (theme, dark) in [("dark", true), ("light", false)] {
        assert_picture(
            &format!("toast-say-problem-{theme}"),
            &toast_message_picture(dark, message),
        );
    }
}

/// "Colour copied": the one toast, the colour's swatch in the icon's slot (16 DIP, its
/// 1 DIP edge so a white or black swatch reads on the acrylic) and its value after the
/// text, which makes the toast wider.
#[test]
fn a_colour_toast_shows_its_swatch_and_value() {
    let r = Renderer::new(Backend::Software).unwrap();
    for (color, format) in [
        ([44, 200, 7, 255], ColorFormat::Hex),
        ([0xff, 0xff, 0xff, 0xff], ColorFormat::Rgb),
        ([0, 0, 0, 0xff], ColorFormat::Hex),
    ] {
        let colour = ToastColour { color, format };
        let says = ToastSays::ColourCopied(colour);
        let message = ToastMessage {
            kind: says.kind(),
            text: says.text(),
        };
        let plain = toast_text_width(&r, says.text(), 100).unwrap();
        let value = toast_text_width(&r, &colour.value(), 100).unwrap();
        let wide = toast_message_width(&r, &message, 100).unwrap();
        assert_eq!(wide, plain + 8.0 + value, "{colour:?}");
        for dark in [true, false] {
            let (picture, layout) = toast_painted(dark, message, Surface::Solid, &paint_toast);
            let px = |x: i32, y: i32| picture.pixel(x as u32, y as u32).unwrap();
            let icon = layout.icon;
            assert_eq!(icon.right - icon.left, 16);
            let (cx, cy) = ((icon.left + icon.right) / 2, (icon.top + icon.bottom) / 2);
            assert_eq!(px(cx, cy), color, "{colour:?} {dark}: the swatch's middle");
            // Its edge: light on dark, dark on light (over a swatch of its own tone it
            // cannot show, nor does it need to).
            let own_tone = color == if dark { [0xff; 4] } else { [0, 0, 0, 0xff] };
            if !own_tone {
                assert_ne!(px(cx, icon.top), color, "{colour:?} {dark}: its edge");
            }
            // The value's pixels, past the text and the gap.
            let from = layout.text.left + plain.ceil() as i32 + 8;
            let inked = (from..layout.text.right)
                .flat_map(|x| (layout.text.top..layout.text.bottom).map(move |y| (x, y)))
                .filter(|&(x, y)| px(x, y) != px(layout.text.right, y))
                .count();
            assert!(inked > 40, "{colour:?} {dark}: the value shows ({inked})");
        }
    }
}
