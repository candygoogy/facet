//! The text tools in the renderer: the toolbar's text buttons, the Quick redact
//! options flyout and its switch rows, the QR chip, the text menu and the word highlights.
//! Off-screen, on the software backend.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use crate::common::{centre, ids, inside, rect};
use snip_draw::{Tool, default_style};
use snip_geometry::{Point, PointF, Rect, RectF, Size};
use snip_render::{
    Backend, Bar, ControlId, ControlState, FlyoutKind, Motion, RecordAction, Renderer,
    TextMenuItem, TextTools, ToolbarKind, ViewTransform, WordLines, assert_picture, chip_tooltip,
    flyout, markup_toolbar, paint_bar, paint_chip, paint_flyout, paint_text_layer, qr_chip,
    text_menu, tooltip_for,
};
use snip_text::{Line, QrKind, Recognised, Word, WordIndex, qr_label};

const ACCENT: [u8; 4] = [0xd4, 0x78, 0x00, 0xff];

/// Windows' default blue as the app passes it: AccentLight2 in the dark theme, AccentDark1
/// in the light one.
fn theme_accent(dark: bool) -> [u8; 4] {
    if dark {
        [0xff, 0xc2, 0x4c, 0xff]
    } else {
        [0xb8, 0x5f, 0x00, 0xff]
    }
}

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

fn control_rect(bar: &Bar, id: ControlId) -> Rect {
    bar.controls.iter().find(|c| c.id == id).unwrap().rect
}

#[test]
fn text_tools_hidden_off_and_on() {
    use ControlId::*;
    let drawing = [Select, Pen, Highlighter, Eraser, Shapes, AddText, Blur];

    let hidden = toolbar(ToolbarKind::Overlay, TextTools::Hidden);
    assert_eq!(
        ids(&hidden),
        [drawing.as_slice(), &[Undo, Redo, Pin, Copy, Save, Discard]].concat()
    );

    let off = toolbar(ToolbarKind::Overlay, TextTools::Off);
    assert_eq!(
        ids(&off),
        [
            drawing.as_slice(),
            &[ScanText, Undo, Redo, Pin, Copy, Save, Discard]
        ]
        .concat()
    );
    let scan = off.controls.iter().find(|c| c.id == ScanText).unwrap();
    assert_eq!(scan.state, ControlState::Normal);
    // Its own group: a divider's room on both sides, wider than the gap between buttons.
    let gap = |a, b| control_rect(&off, b).left - control_rect(&off, a).right;
    assert!(gap(Blur, ScanText) > 2 && gap(ScanText, Undo) > 2);

    let on = toolbar(ToolbarKind::Overlay, TextTools::On);
    let text = [
        ScanText,
        CopyAllText,
        CopySelectedText,
        QuickRedact,
        RedactOptions,
    ];
    assert_eq!(
        ids(&on),
        [
            drawing.as_slice(),
            &text,
            &[Undo, Redo, Pin, Copy, Save, Discard]
        ]
        .concat()
    );
    let scan = on.controls.iter().find(|c| c.id == ScanText).unwrap();
    assert_eq!(scan.state, ControlState::Checked, "Scan text pressed");
    assert!(
        control_rect(&on, RedactOptions).right - control_rect(&on, RedactOptions).left
            < control_rect(&on, QuickRedact).right - control_rect(&on, QuickRedact).left,
        "the options chevron is narrower than a button"
    );
    assert_eq!(
        control_rect(&on, RedactOptions).left - control_rect(&on, QuickRedact).right,
        2,
        "the chevron sits beside Quick redact"
    );

    // The editor: the text group follows the drawing tools there too.
    let ed = toolbar(ToolbarKind::Editor, TextTools::On);
    let e = ids(&ed);
    let blur = e.iter().position(|&i| i == Blur).unwrap();
    assert_eq!(e[blur + 1..blur + 6], text);
    assert_eq!(e[blur + 6], Crop);
    let ed_hidden = toolbar(ToolbarKind::Editor, TextTools::Hidden);
    assert!(!ids(&ed_hidden).contains(&ScanText));
}

#[test]
fn text_button_tooltips() {
    let bar = toolbar(ToolbarKind::Overlay, TextTools::On);
    let big = rect(-5000, -5000, 5000, 5000);
    let text = |id| tooltip_for(&bar, id, big).unwrap().text;
    assert_eq!(text(ControlId::ScanText), "Scan text");
    assert_eq!(
        text(ControlId::CopyAllText),
        "Copy all text in the selected area"
    );
    assert_eq!(
        text(ControlId::CopySelectedText),
        "Copy selected text (Ctrl + C)"
    );
    assert_eq!(text(ControlId::QuickRedact), "Quick redact");
    assert_eq!(text(ControlId::RedactOptions), "Quick redact options");
    let scan = bar
        .controls
        .iter()
        .position(|c| c.id == ControlId::ScanText);
    for c in &bar.controls[scan.unwrap()..scan.unwrap() + 5] {
        assert_ne!(c.icon, '\u{0}', "{:?} has a glyph", c.id);
    }
}

fn redact_flyout(emails: bool, phones: bool) -> snip_render::Flyout {
    let bar = toolbar(ToolbarKind::Overlay, TextTools::On).translate(20, 20);
    flyout(
        FlyoutKind::Redact { emails, phones },
        control_rect(&bar, ControlId::RedactOptions),
        rect(0, 0, 1600, 900),
        100,
        &default_style(),
    )
}

#[test]
fn switch_rows_hit_and_toggle() {
    let mut f = redact_flyout(true, false);
    let row = |f: &snip_render::Flyout, id| f.controls.iter().find(|c| c.id == id).unwrap().rect;
    let emails = row(&f, ControlId::RedactEmails);
    let phones = row(&f, ControlId::RedactPhones);
    let remove = row(&f, ControlId::RemoveAllRedactions);
    assert!(emails.bottom <= phones.top && phones.bottom <= remove.top);
    for r in [emails, phones, remove] {
        assert!(inside(r, f.rect));
    }
    // The whole row is the switch: its label and its toggle at the right.
    assert_eq!(f.hit(centre(emails)), Some(ControlId::RedactEmails));
    let toggle_end = Point {
        x: emails.right - 4,
        y: centre(emails).y,
    };
    assert_eq!(f.hit(toggle_end), Some(ControlId::RedactEmails));
    assert_eq!(f.hit(centre(phones)), Some(ControlId::RedactPhones));
    assert_eq!(f.hit(centre(remove)), Some(ControlId::RemoveAllRedactions));
    assert_eq!(
        f.hit(Point {
            x: f.rect.left + 1,
            y: f.rect.top + 1
        }),
        None
    );

    assert_eq!(f.switch(ControlId::RedactEmails), Some(true));
    assert_eq!(f.switch(ControlId::RedactPhones), Some(false));
    assert_eq!(f.switch(ControlId::RemoveAllRedactions), None);

    assert_eq!(f.toggle(ControlId::RedactEmails), Some(false));
    assert_eq!(
        f.kind,
        FlyoutKind::Redact {
            emails: false,
            phones: false
        }
    );
    assert_eq!(f.toggle(ControlId::RedactPhones), Some(true));
    assert_eq!(f.switch(ControlId::RedactPhones), Some(true));
    assert_eq!(
        f.toggle(ControlId::RemoveAllRedactions),
        None,
        "not a switch"
    );
    assert_eq!(
        f.kind,
        FlyoutKind::Redact {
            emails: false,
            phones: true
        }
    );
    assert_eq!(
        ControlId::RedactEmails.narrator_name(),
        Some("Redact email addresses")
    );
    assert_eq!(
        ControlId::RedactPhones.narrator_name(),
        Some("Redact phone numbers")
    );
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

#[test]
fn qr_chip_copy_has_its_tooltip_and_the_primary_s_height() {
    let bounds = rect(0, 0, 1600, 900);
    let code = rect(700, 400, 800, 500);
    let chip = qr_chip(
        code,
        bounds,
        150,
        "anna@example.com".into(),
        QrKind::Email,
        3,
    );
    let primary = chip.primary.as_ref().unwrap();
    assert_eq!(
        (primary.rect.top, primary.rect.bottom),
        (chip.copy.rect.top, chip.copy.rect.bottom)
    );
    let tip = chip_tooltip(&chip, ControlId::QrCopy(3), bounds).unwrap();
    assert_eq!(tip.text, "Copy email");
    assert!(tip.rect.top >= chip.copy.rect.bottom, "below the button");
    assert!(inside(tip.rect, bounds));
    assert_eq!(chip_tooltip(&chip, ControlId::QrPrimary(3), bounds), None);
    assert_eq!(chip_tooltip(&chip, ControlId::QrCopy(0), bounds), None);
}

#[test]
fn text_menu_items() {
    let at = Point { x: 400, y: 300 };
    let bounds = rect(0, 0, 1600, 900);
    let items = |on_redaction| -> Vec<ControlId> {
        text_menu(on_redaction, at, bounds, 100)
            .controls
            .iter()
            .map(|c| c.id)
            .collect()
    };
    assert_eq!(
        items(false),
        [
            ControlId::TextMenu(TextMenuItem::CopyText),
            ControlId::TextMenu(TextMenuItem::SelectAll),
            ControlId::TextMenu(TextMenuItem::RedactText),
        ]
    );
    assert_eq!(
        items(true),
        [ControlId::TextMenu(TextMenuItem::RemoveRedaction)]
    );
    let m = text_menu(false, at, bounds, 100);
    assert_eq!(
        (m.rect.left, m.rect.top),
        (at.x, at.y),
        "opens at the pointer"
    );
    let labels: Vec<&str> = m.controls.iter().map(|c| c.tooltip).collect();
    assert_eq!(labels, ["Copy text", "Select all", "Redact text"]);
    assert_eq!(
        text_menu(true, at, bounds, 100).controls[0].tooltip,
        "Remove redaction"
    );
    // At the bottom-right corner it turns to stay inside.
    let m = text_menu(false, Point { x: 1599, y: 899 }, bounds, 100);
    assert!(inside(m.rect, bounds), "{:?}", m.rect);
}

fn word(text: &str, left: f32, top: f32, w: f32, h: f32) -> Word {
    Word {
        text: text.into(),
        rect: RectF {
            left,
            top,
            right: left + w,
            bottom: top + h,
        },
    }
}

/// Three words on a light picture shown at 150 %, the middle one selected.
fn text_layer_picture() -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 320, h: 120 };
    let mut t = r.offscreen(size).unwrap();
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
    let mut p = t.begin().unwrap();
    p.clear([0xf0, 0xf0, 0xf0, 0xff]);
    let lines = WordLines::of(&rec);
    paint_text_layer(&mut p, &rec, &lines, Some((mid, mid)), view, ACCENT);
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn text_layer_picture_test() {
    assert_picture("text-layer", &text_layer_picture());
}

/// A link's chip in the dark theme (Open link hovered) over a light theme's, on a mid-grey.
fn qr_chip_picture() -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 480, h: 200 };
    let mut t = r.offscreen(size).unwrap();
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
    let mut p = t.begin().unwrap();
    p.clear([0x80, 0x80, 0x80, 0xff]);
    paint_chip(
        &mut p,
        &dark,
        Some(ControlId::QrPrimary(0)),
        true,
        theme_accent(true),
    );
    paint_chip(&mut p, &light, None, false, theme_accent(false));
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn qr_chip_link_picture() {
    assert_picture("qr-chip-link", &qr_chip_picture());
}

/// An email's chip and a text's (copy-only, Copy hovered), dark on the left and light on
/// the right, on a mid-grey.
fn qr_chip_kinds_picture() -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 800, h: 200 };
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([0x80, 0x80, 0x80, 0xff]);
    for (dark, x) in [(true, 0), (false, 400)] {
        let bounds = rect(x, 0, x + 400, size.h as i32);
        let mid = x + 200;
        let email = qr_chip(
            rect(mid - 40, 4, mid + 40, 44),
            bounds,
            100,
            qr_label("mailto:anna@example.com"),
            QrKind::Email,
            0,
        );
        let text = qr_chip(
            rect(mid - 40, 100, mid + 40, 140),
            bounds,
            100,
            qr_label("WIFI:T:WPA;S:Example;P:secret;;"),
            QrKind::Text,
            1,
        );
        paint_chip(&mut p, &email, None, dark, theme_accent(dark));
        paint_chip(
            &mut p,
            &text,
            Some(ControlId::QrCopy(1)),
            dark,
            theme_accent(dark),
        );
    }
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn qr_chip_kinds_picture_test() {
    assert_picture("qr-chip-kinds", &qr_chip_kinds_picture());
}

/// A link's chip on a mid-grey in theme `dark`, its copy button showing the check when
/// `copied`; with the chip.
fn qr_chip_copied_picture(dark: bool, copied: bool) -> (snip_geometry::Bitmap, snip_render::Chip) {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 480, h: 100 };
    let bounds = rect(0, 0, size.w as i32, size.h as i32);
    let label = qr_label("https://example.com/menu");
    let mut chip = qr_chip(rect(200, 4, 280, 44), bounds, 100, label, QrKind::Link, 0);
    chip.copy.copied = copied;
    let mut t = r.offscreen(size).unwrap();
    let mut p = t.begin().unwrap();
    p.clear([0x80, 0x80, 0x80, 0xff]);
    paint_chip(&mut p, &chip, None, dark, theme_accent(dark));
    p.finish().unwrap();
    (t.read_back().unwrap(), chip)
}

/// A QR chip shows what its Copy copies, so Copy confirms a copy in place as the picker's
/// bar does: the check on the button, nothing else changing, its tooltip "Copied".
#[test]
fn a_qr_chip_s_copy_confirms_a_copy_with_the_check() {
    for dark in [false, true] {
        let (plain, chip) = qr_chip_copied_picture(dark, false);
        let (copied, marked) = qr_chip_copied_picture(dark, true);
        let button = chip.copy.rect;
        assert!(crate::common::changed_only_in(&plain, &copied, button) > 10);
        let c = crate::common::glyph_contrast(&copied, button);
        assert!(c >= 3.0, "dark {dark}: contrast {c}");
        let tip = chip_tooltip(&marked, ControlId::QrCopy(0), rect(0, 0, 480, 100)).unwrap();
        assert_eq!(tip.text, snip_render::COPIED_TIP);
    }
}

/// The overlay toolbar with Scan text on and the Quick redact options open (email
/// addresses on, phone numbers off, the phone row hovered), dark on the left, light on the
/// right.
fn redact_flyout_picture() -> snip_geometry::Bitmap {
    let r = Renderer::new(Backend::Software).unwrap();
    let size = Size { w: 1568, h: 300 };
    let mut t = r.offscreen(size).unwrap();
    let style = default_style();
    let mut p = t.begin().unwrap();
    p.clear([0x80, 0x80, 0x80, 0xff]);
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
        paint_bar(&mut p, &bar, dark, ACCENT, None);
        paint_flyout(&mut p, &f, dark, ACCENT, None, &Motion::SETTLED);
    }
    p.finish().unwrap();
    t.read_back().unwrap()
}

#[test]
fn redact_flyout_picture_test() {
    assert_picture("redact-flyout", &redact_flyout_picture());
}

#[test]
fn the_text_extractor_bar_has_its_two_switches_copy_all_text_and_close() {
    use ControlId::*;
    let m = crate::common::monitor(rect(0, 0, 1920, 1080), 100);
    let bar = snip_render::extractor_bar(&m, true, false, false, false);
    assert_eq!(
        ids(&bar),
        [
            ExtractorAutoCopy,
            ExtractorRemoveLineBreaks,
            CopyAllText,
            Close
        ]
    );
    assert_eq!(bar.rect.top, 16, "where the capture bar is");
    let big = rect(-5000, -5000, 5000, 5000);
    let tip = |id| tooltip_for(&bar, id, big).unwrap().text;
    // Snipping Tool's labels.
    assert_eq!(tip(ExtractorAutoCopy), "Automatically copy text");
    assert_eq!(tip(ExtractorRemoveLineBreaks), "Remove line breaks");
    let state = |bar: &Bar, id| bar.controls.iter().find(|c| c.id == id).unwrap().state;
    assert_eq!(state(&bar, ExtractorAutoCopy), ControlState::Checked);
    assert_eq!(state(&bar, ExtractorRemoveLineBreaks), ControlState::Normal);
    // "Copy all text" waits for words.
    assert_eq!(state(&bar, CopyAllText), ControlState::Disabled);
    let words = snip_render::extractor_bar(&m, false, true, true, false);
    assert_eq!(state(&words, CopyAllText), ControlState::Normal);
    assert_eq!(state(&words, ExtractorAutoCopy), ControlState::Normal);
    assert_eq!(
        state(&words, ExtractorRemoveLineBreaks),
        ControlState::Checked
    );
}
