//! The "copied" toast: placement (pure), and pictures on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{paint_offscreen, rect};
use snip_geometry::{Bitmap, Size};
use snip_render::{
    Backend, ColorFormat, Painter, Renderer, Surface, ToastColour, ToastKind, ToastLayout,
    ToastMessage, ToastSays, ToastView, assert_picture, paint_toast, paint_toast_surface,
    toast_layout, toast_message_width, toast_rect, toast_text_width,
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
}

#[test]
fn toast_width_follows_its_text() {
    let r = Renderer::new(Backend::Software).unwrap();
    let w100 = toast_text_width(&r, ToastSays::screenshot(false).text(), 100).unwrap();
    let w150 = toast_text_width(&r, ToastSays::screenshot(false).text(), 150).unwrap();
    // "Screenshot copied to clipboard" in 14 px Segoe UI Variable: about 192 px.
    assert!((170.0..215.0).contains(&w100), "{w100}");
    assert!((w150 / w100 - 1.5).abs() < 0.05, "{w100} {w150}");
    // "Screenshot copied and saved" is a little shorter.
    let saved = toast_text_width(&r, ToastSays::screenshot(true).text(), 100).unwrap();
    assert!(saved > 150.0 && saved < w100, "{saved} {w100}");
}

/// Room around the toast in the pictures, so its corners show.
const MARGIN: i32 = 16;

/// A 100% toast with room around all four corners.
fn layout_for(width: f32) -> ToastLayout {
    let placed = toast_rect(rect(0, 0, 600, 400), 100, width);
    let toast = rect(
        MARGIN,
        MARGIN,
        MARGIN + placed.right - placed.left,
        MARGIN + placed.bottom - placed.top,
    );
    toast_layout(toast, 100)
}

fn toast_painted(
    r: &Renderer,
    view: &ToastView<'_>,
    paint: impl FnOnce(&mut Painter<'_>, &ToastView<'_>),
) -> Bitmap {
    let toast = view.layout.toast;
    let size = Size {
        w: (toast.right + MARGIN) as u32,
        h: (toast.bottom + MARGIN) as u32,
    };
    paint_offscreen(r, size, |p| {
        p.clear(if view.dark {
            [0x20, 0x20, 0x20, 0xff]
        } else {
            [0xe8, 0xe4, 0xe0, 0xff]
        });
        paint(p, view);
    })
}

/// The acrylic layers over a plain desktop. Windows paints the backdrop itself.
fn pictures(r: &Renderer, name: &str, message: ToastMessage<'_>) {
    let layout = layout_for(toast_message_width(r, &message, 100).unwrap());
    for (theme, dark) in [("dark", true), ("light", false)] {
        let view = ToastView {
            layout: &layout,
            message,
            dark,
            surface: Surface::System,
        };
        assert_picture(
            &format!("toast-{name}-{theme}"),
            &toast_painted(r, &view, paint_toast),
        );
    }
}

/// A newer toast taking the window over paints the surface alone under its cross-fade:
/// exactly the full toast with its icon and text out of the way (laid out outside it and
/// clipped off, the way it was painted before), and the full toast away from them.
#[test]
fn the_surface_alone_is_the_full_toast_without_icon_and_text() {
    let message = ToastMessage {
        kind: ToastKind::Done,
        text: ToastSays::screenshot(false).text(),
    };
    let r = Renderer::new(Backend::Software).unwrap();
    let layout = layout_for(toast_message_width(&r, &message, 100).unwrap());
    let without_insides = |p: &mut Painter<'_>, view: &ToastView<'_>| {
        let l = view.layout;
        let away = (l.toast.bottom - l.toast.top) * 4;
        let moved = ToastLayout {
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
            let view = ToastView {
                layout: &layout,
                message,
                dark,
                surface,
            };
            let full = toast_painted(&r, &view, paint_toast);
            let bare = toast_painted(&r, &view, paint_toast_surface);
            let reference = toast_painted(&r, &view, without_insides);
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
    let r = Renderer::new(Backend::Software).unwrap();
    for (name, saved) in [("copied", false), ("saved", true)] {
        pictures(
            &r,
            name,
            ToastMessage {
                kind: ToastKind::Done,
                text: ToastSays::screenshot(saved).text(),
            },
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
    let r = Renderer::new(Backend::Software).unwrap();
    pictures(&r, "say-problem", message);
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
        let layout = layout_for(wide);
        let icon = layout.icon;
        assert_eq!(icon.right - icon.left, 16, "{colour:?}");
        let (cx, cy) = ((icon.left + icon.right) / 2, (icon.top + icon.bottom) / 2);
        for dark in [true, false] {
            let view = ToastView {
                layout: &layout,
                message,
                dark,
                surface: Surface::Solid,
            };
            let picture = toast_painted(&r, &view, paint_toast);
            let px = |x: i32, y: i32| picture.pixel(x as u32, y as u32).unwrap();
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
