//! The text tools in the renderer: the toolbar's text buttons, the Quick redact
//! options flyout and its switch rows, the QR chip, the text menu and the word highlights.
//! Off-screen, on the software backend.

// Test helpers outside `#[test]` functions unwrap too.

use crate::common::{
    centre, control_rect, default_accent, ids, inside, paint_offscreen, rect, row_control,
};
use snip_draw::{Tool, default_style};
use snip_geometry::{Point, PointF, RectF, Size, dip_to_px};
use snip_render::{
    Backdrop, Backend, Bar, ControlId, ControlState, FlyoutKind, Highlights, Motion, RecordAction,
    Renderer, TextAlign, TextStyle, TextTools, ToolbarKind, UI_FONT, ViewTransform, WordLines,
    assert_picture, chip_tooltip, flyout, markup_toolbar, paint_bar, paint_chip_with, paint_flyout,
    paint_text_layer_faded, qr_chip,
};
use snip_text::{Line, QrKind, Recognised, Word, WordIndex, qr_label};

const ACCENT: [u8; 4] = [0xd4, 0x78, 0x00, 0xff];

fn toolbar(kind: ToolbarKind, text: TextTools) -> Bar {
    markup_toolbar(
        kind,
        100,
        Tool::Pen,
        &default_style(),
        true,
        true,
        text,
        RecordAction::Hidden,
    )
}

#[test]
fn text_tools_follow_scan_availability_and_selection() {
    use ControlId::*;
    let text = [
        ScanText,
        CopyAllText,
        CopySelectedText,
        QuickRedact,
        RedactOptions,
    ];
    for kind in [ToolbarKind::Overlay, ToolbarKind::Editor] {
        for (mode, n, state) in [
            (TextTools::Hidden, 0, None),
            (TextTools::Off, 1, Some(ControlState::Normal)),
            (TextTools::On, text.len(), Some(ControlState::Checked)),
        ] {
            let bar = toolbar(kind, mode);
            let buttons = ids(&bar);
            for (i, id) in text.iter().enumerate() {
                assert_eq!(buttons.contains(id), i < n, "{kind:?} {mode:?} {id:?}");
            }
            if let Some(state) = state {
                assert_eq!(
                    row_control(&bar, ScanText).state,
                    state,
                    "{kind:?} {mode:?}"
                );
            }
        }
    }
}

#[test]
fn qr_chip_stays_inside_its_bounds() {
    let bounds = rect(1920, 0, 3840, 1080);
    let label = qr_label("https://example.com/a/rather/long/path/that/goes/on/and/on");
    // A code in the bottom-right corner of the monitor: no room below or to the right.
    let code = rect(3700, 940, 3840, 1080);
    let chip = qr_chip(code, bounds, 100, label.clone(), QrKind::Link, 2);
    assert!(inside(chip.rect, bounds), "{:?}", chip.rect);
    assert!(
        chip.rect.bottom <= code.top,
        "above the code when no room below"
    );
    let primary = chip.primary.as_ref().unwrap();
    assert_eq!(primary.id, ControlId::QrPrimary(2));
    assert_eq!(primary.tooltip, "Open link");
    assert_eq!(chip.copy.id, ControlId::QrCopy(2));
    assert_eq!(chip.copy.tooltip, "Copy link");
    for c in [primary, &chip.copy] {
        assert!(inside(c.rect, chip.rect));
    }
    assert_eq!(
        chip.hit(centre(primary.rect)),
        Some(ControlId::QrPrimary(2))
    );
    assert_eq!(chip.hit(centre(chip.copy.rect)), Some(ControlId::QrCopy(2)));
    assert_eq!(chip.label, label);

    // At the top-left corner: under the code, inside.
    let code = rect(1920, 0, 2000, 80);
    let chip = qr_chip(code, bounds, 150, "x".into(), QrKind::Email, 0);
    assert!(inside(chip.rect, bounds), "{:?}", chip.rect);
    assert!(chip.rect.top >= code.bottom, "under the code");
    assert_eq!(chip.primary.unwrap().tooltip, "Send email");

    // Plain text is copy-only.
    let code = rect(2400, 400, 2500, 500);
    let chip = qr_chip(code, bounds, 100, "WIFI:S:x;;".into(), QrKind::Text, 1);
    assert!(chip.primary.is_none());
    assert_eq!(chip.copy.tooltip, "Copy text");
    assert!(inside(chip.rect, bounds));
    let phone = qr_chip(code, bounds, 100, "+39".into(), QrKind::Phone, 1);
    assert_eq!(phone.primary.unwrap().tooltip, "Call phone number");
    assert_eq!(phone.copy.tooltip, "Copy phone number");
}

/// What says where a chip's button leads is never cut, at any scale: a link's whole host, an
/// email's whole domain and a phone number have the room they are drawn in, whichever
/// characters they are made of.
#[test]
fn what_a_chip_opens_is_never_cut() {
    let r = Renderer::new(Backend::Software).unwrap();
    let mut target = r.offscreen(Size { w: 8, h: 8 }).unwrap();
    let mut painter = target.begin().unwrap();
    let bounds = rect(0, 0, 8000, 1000);
    let code = rect(3000, 100, 3100, 200);
    let mut cases = vec![
        (
            "mailto:support@accounts.example.com.session-verify.evil.example".to_owned(),
            QrKind::Email,
        ),
        (
            format!("mailto:{}@mail.example", "long.name.".repeat(12) + "x"),
            QrKind::Email,
        ),
        (
            "tel:(555) 010-9999-(555)-010-9999".to_owned(),
            QrKind::Phone,
        ),
    ];
    for c in ('a'..='z').chain('0'..='9').chain(['-', '_']) {
        let host = format!("{}.example", c.to_string().repeat(60));
        cases.push((format!("https://{host}/path"), QrKind::Link));
        cases.push((format!("mailto:anna@{host}"), QrKind::Email));
    }
    for (text, kind) in cases {
        let target = snip_text::qr_target(&text);
        assert_eq!(target.kind, kind, "{text}");
        for scale in [100, 125, 150, 175, 250] {
            let px = |dip: f32| dip_to_px(dip, scale);
            let c = qr_chip(code, bounds, scale, target.label.clone(), kind, 0);
            // The label's box: after the glyph, up to the space before the button.
            let room = c.primary.as_ref().unwrap().rect.left
                - px(12.0)
                - (c.rect.left + px(12.0) + px(16.0) + px(8.0));
            let must_show = match kind {
                // Up to the path, of which as much shows as fits.
                QrKind::Link => &c.label[..text.len() - "/path".len()],
                _ => c.label.as_str(),
            };
            let style = TextStyle {
                family: UI_FONT,
                size: dip_to_px(14.0, scale) as f32,
                weight: 400,
                align: TextAlign::Start,
            };
            let drawn = painter.text_width(must_show, &style);
            assert!(
                drawn <= room as f32,
                "{must_show} at {scale} %: {drawn} px drawn in {room}"
            );
            if kind == QrKind::Email {
                let domain = &target.label[target.label.rfind('@').unwrap()..];
                assert!(c.label.ends_with(domain), "{:?} loses {domain}", c.label);
                assert!(c.label.chars().count() <= target.label.chars().count());
            }
        }
    }
    painter.finish().unwrap();
    // Only the part before the domain is cut, and says so; a short address is whole.
    let label = |text: &str| {
        let t = snip_text::qr_target(text);
        qr_chip(code, bounds, 100, t.label, t.kind, 0).label
    };
    let long = label(&format!("mailto:{}@mail.example", "n".repeat(60)));
    assert!(
        long.starts_with("nnnn") && long.ends_with("…@mail.example"),
        "{long}"
    );
    assert_eq!(label("mailto:anna@example.com"), "anna@example.com");
}

fn word(text: &str, left: f32, top: f32, w: f32, h: f32) -> Word {
    Word {
        text: text.into(),
        height: None,
        rect: RectF {
            left,
            top,
            right: left + w,
            bottom: top + h,
        },
    }
}

fn picture(name: &str, size: Size, grey: u8, paint: impl FnOnce(&mut snip_render::Painter<'_>)) {
    let r = Renderer::new(Backend::Software).unwrap();
    let result = paint_offscreen(&r, size, |p| {
        p.clear([grey, grey, grey, 0xff]);
        paint(p);
    });
    assert_picture(name, &result);
}

/// Three words on a light picture shown at 150 %, the middle one selected.
#[test]
fn text_layer_picture_test() {
    let size = Size { w: 320, h: 120 };
    let rec = Recognised {
        lines: vec![Line {
            words: vec![
                word("Made", 10.0, 20.0, 40.0, 16.0),
                word("up", 56.0, 20.0, 22.0, 16.0),
                word("words", 84.0, 20.0, 50.0, 16.0),
            ],
        }],
    };
    let mid = WordIndex { line: 0, word: 1 };
    let view = ViewTransform {
        scale: 1.5,
        offset: PointF { x: 20.0, y: 10.0 },
    };
    let highlights = Highlights {
        lines: WordLines::of(&rec).into(),
        words: rec.into(),
        selected: Some((mid, mid)),
        hovered: None,
        origin: Point { x: 0, y: 0 },
    };
    picture("text-layer", size, 0xf0, |p| {
        paint_text_layer_faded(p, &highlights, view, ACCENT, 1.0);
    });
}

/// A link's chip in the dark theme (Open link hovered) over a light theme's, on a mid-grey.
#[test]
fn qr_chip_link_picture() {
    let size = Size { w: 480, h: 200 };
    let bounds = rect(0, 0, size.w as i32, size.h as i32);
    let label = qr_label("https://example.com/menu");
    let dark = qr_chip(
        rect(200, 4, 280, 44),
        bounds,
        100,
        label.clone(),
        QrKind::Link,
        0,
    );
    let light = qr_chip(
        rect(200, 100, 280, 140),
        bounds,
        100,
        label,
        QrKind::Link,
        1,
    );
    picture("qr-chip-link", size, 0x80, |p| {
        paint_chip_with(
            p,
            &dark,
            Some(ControlId::QrPrimary(0)),
            true,
            default_accent(true),
            &Backdrop::new(0.0),
            &[],
        );
        paint_chip_with(
            p,
            &light,
            None,
            false,
            default_accent(false),
            &Backdrop::new(0.0),
            &[],
        );
    });
}

/// A QR chip shows what its Copy copies, so Copy confirms a copy in place as the picker's
/// bar does: the check on the button, nothing else changing, its tooltip "Copied".
#[test]
fn a_qr_chip_s_copy_confirms_a_copy_with_the_check() {
    let r = Renderer::new(Backend::Software).unwrap();
    let bounds = rect(0, 0, 480, 100);
    let label = qr_label("https://example.com/menu");
    let mut chip = qr_chip(rect(200, 4, 280, 44), bounds, 100, label, QrKind::Link, 0);
    let button = chip.copy.rect;
    for dark in [false, true] {
        let paint = |chip: &snip_render::Chip| {
            paint_offscreen(&r, bounds.size(), |p| {
                p.clear([0x80, 0x80, 0x80, 0xff]);
                paint_chip_with(
                    p,
                    chip,
                    None,
                    dark,
                    default_accent(dark),
                    &Backdrop::new(0.0),
                    &[],
                );
            })
        };
        chip.copy.copied = false;
        let plain = paint(&chip);
        chip.copy.copied = true;
        let copied = paint(&chip);
        assert!(crate::common::changed_only_in(&plain, &copied, button) > 10);
        let c = crate::common::glyph_contrast(&copied, button);
        assert!(c >= 3.0, "dark {dark}: contrast {c}");
        let tip = chip_tooltip(&chip, ControlId::QrCopy(0), bounds).unwrap();
        assert_eq!(tip.text, snip_render::COPIED_TIP);
    }
}

/// The overlay toolbar with Scan text on and the Quick redact options open (email
/// addresses on, phone numbers off, the phone row hovered), dark on the left, light on the
/// right.
#[test]
fn redact_flyout_picture_test() {
    let size = Size { w: 1568, h: 300 };
    let style = default_style();
    picture("redact-flyout", size, 0x80, |p| {
        for (dark, x) in [(true, 8), (false, 792)] {
            let bounds = rect(x - 8, 0, x + 776, size.h as i32);
            let bar = markup_toolbar(
                ToolbarKind::Overlay,
                100,
                Tool::Select,
                &style,
                true,
                false,
                TextTools::On,
                RecordAction::Hidden,
            )
            .translate(x, 8);
            let mut f = flyout(
                FlyoutKind::Redact {
                    emails: true,
                    phones: false,
                },
                control_rect(&bar, ControlId::RedactOptions),
                bounds,
                100,
                &style,
            );
            for c in &mut f.controls {
                if c.id == ControlId::RedactPhones {
                    c.state = ControlState::Hovered;
                }
            }
            paint_bar(p, &bar, dark, ACCENT, None);
            paint_flyout(p, &f, dark, ACCENT, None, &Motion::SETTLED);
        }
    });
}
