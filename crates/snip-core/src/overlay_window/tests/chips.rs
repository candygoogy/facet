//! QR chips, the text menu and tooltips.

use super::*;

/// What the chips handed to Windows since last asked.
fn opened() -> Vec<String> {
    OPENED.with(|o| std::mem::take(&mut *o.borrow_mut()))
}

/// The chips shown, in the order of their codes.
fn chips_of(overlay: &Overlay) -> Vec<snip_render::Chip> {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().scan.chips.clone()
}

/// [`overlay_with_a_rectangle`], scanned: the recogniser finds no words and one QR code
/// saying `text` at 100,100 to 200,200 of the read picture (300,300 to 400,400 on the
/// screen). Its chip.
fn overlay_with_a_code(text: &str) -> (Overlay, snip_render::Chip) {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    overlay.text_done(snip_ocr::Done {
        token: job.token,
        text: Ok(snip_text::Recognised::default()),
        qr: vec![snip_ocr::QrHit {
            text: text.to_owned(),
            rect: rect(100, 100, 200, 200),
        }],
    });
    settle_frames(&mut overlay);
    let chips = chips_of(&overlay);
    assert_eq!(chips.len(), 1);
    let chip = chips[0].clone();
    // Under the code, on the screen.
    assert!(chip.rect.top >= 400, "{:?}", chip.rect);
    (overlay, chip)
}

fn tip_text(overlay: &Overlay) -> Option<String> {
    let state = overlay.state.borrow();
    let s = state.session.as_ref()?;
    s.tip.shown.as_ref().map(|t| t.text.to_string())
}

fn word_menu() -> Option<(snip_render::FlyoutKind, Vec<ControlId>)> {
    use snip_render::TextMenuItem::{CopyText, RedactText, SelectAll};
    Some((
        snip_render::FlyoutKind::TextMenu(snip_render::TextMenuKind::Word),
        [CopyText, SelectAll, RedactText]
            .map(ControlId::TextMenu)
            .to_vec(),
    ))
}

#[test]
fn a_link_codes_chip_opens_the_address_and_the_overlay_closes() {
    let (mut overlay, chip) = overlay_with_a_code("https://example.com/menu");
    assert_eq!(chip.label, "https://example.com/menu");
    let primary = chip.primary.clone().expect("a link has Open link");
    assert_eq!(primary.id, ControlId::QrPrimary(0));
    // Copy's tooltip shows once the pointer rests on it.
    overlay
        .state
        .borrow_mut()
        .on_move(chip.copy.rect.centre(), false);
    overlay.state.borrow_mut().show_tip();
    assert_eq!(tip_text(&overlay).as_deref(), Some("Copy link"));
    // Open link hands the address to Windows; the overlay goes, as with Esc, so the
    // browser shows.
    click_at(&mut overlay, primary.rect.centre());
    assert_eq!(opened(), vec!["https://example.com/menu".to_owned()]);
    assert!(copied_on_click().is_empty());
    assert!(!overlay.is_open());
    settle_frames(&mut overlay);
}

#[test]
fn code_chips_copy_wifi_text_or_a_bare_email_without_opening_it() {
    let text = "WIFI:S:Made-up net;T:WPA;P:not-a-secret;;";
    for (payload, label, link) in [
        (text, text, false),
        (
            "mailto:someone@example.com?subject=Hi",
            "someone@example.com",
            true,
        ),
    ] {
        let (mut overlay, chip) = overlay_with_a_code(payload);
        assert_eq!(chip.label, label, "{payload}");
        assert_eq!(chip.primary.is_some(), link, "{payload}");
        click_at(&mut overlay, chip.copy.rect.centre());
        assert_eq!(copied_on_click(), [label], "{payload}");
        settle_frames(&mut overlay);
        assert_ne!(
            toast_says(&overlay),
            Some(as_toast(snip_text::QR_TEXT_COPIED)),
            "{payload}"
        );
        assert!(chips_of(&overlay)[0].copy.copied, "{payload}");
        assert!(opened().is_empty() && overlay.is_open(), "{payload}");
        settle_frames(&mut overlay);
    }
}

/// A scanned overlay whose selection is exactly the QR code saying `text` (300,300 to
/// 400,400 on the screen), and its toolbar.
fn overlay_around_a_code(text: &str) -> (Overlay, Rect) {
    let mut overlay = overlay_with_text(Mode::Rectangle, &[at(300, 300), at(400, 400)]);
    let job = scan(&mut overlay);
    overlay.text_done(snip_ocr::Done {
        token: job.token,
        text: Ok(snip_text::Recognised::default()),
        qr: vec![snip_ocr::QrHit {
            text: text.to_owned(),
            rect: rect(0, 0, 100, 100),
        }],
    });
    settle_frames(&mut overlay);
    let bar = {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        s.markup.shown_toolbar().unwrap().rect
    };
    (overlay, bar)
}

#[test]
fn qr_chips_sit_beside_the_toolbar_outside_a_selection_around_the_code() {
    // A chip under the code was cut off.
    let (mut overlay, bar) = overlay_around_a_code("https://example.com/menu");
    let selection = rect(300, 300, 400, 400);
    let monitor = rect(0, 0, 1280, 720);
    let chips = chips_of(&overlay);
    assert_eq!(chips.len(), 1);
    let c = chips[0].rect;
    assert!(c.intersect(&selection).is_none(), "{c:?}");
    assert!(c.intersect(&bar).is_none(), "{c:?} {bar:?}");
    assert!(
        c.left >= monitor.left
            && c.top >= monitor.top
            && c.right <= monitor.right
            && c.bottom <= monitor.bottom,
        "{c:?}"
    );
    // Attached to the toolbar: a gap below it.
    let gap = dip_to_px(snip_render::TOOLBAR_GAP_DIP, 100);
    assert_eq!(c.top, bar.bottom + gap, "{c:?} {bar:?}");
    // Its buttons moved with it.
    assert!(c.contains(chips[0].copy.rect.centre()));
    click_at(&mut overlay, chips[0].copy.rect.centre());
    assert_eq!(
        copied_on_click(),
        vec!["https://example.com/menu".to_owned()]
    );
    settle_frames(&mut overlay);
}

#[test]
fn escape_or_an_outside_click_closes_the_word_menu() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    assert_eq!(menu_of(&overlay), word_menu());
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert_eq!(menu_of(&overlay), None);
    assert!(overlay.is_open());
    // A click outside closes it too.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    assert!(menu_of(&overlay).is_some());
    click_at(&mut overlay, at(600, 500));
    assert_eq!(menu_of(&overlay), None);
    settle_frames(&mut overlay);
}

#[test]
fn the_text_menus_copy_text_copies_the_selection_and_select_all_selects_every_word() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    // "Hello" is selected: a right-click on "world" selects it alone first.
    overlay.state.borrow_mut().on_down(at(215, 220));
    overlay.state.borrow_mut().on_up(at(215, 220));
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    click_menu(&mut overlay, snip_render::TextMenuItem::CopyText);
    assert_eq!(copied_on_click(), vec!["world".to_owned()]);
    assert_eq!(toast_says(&overlay), Some(as_toast("Text copied")));
    assert_eq!(menu_of(&overlay), None);
    // Select all; a right-click on a selected word keeps the selection.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    click_menu(&mut overlay, snip_render::TextMenuItem::SelectAll);
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    assert_eq!(menu_of(&overlay), word_menu());
    click_menu(&mut overlay, snip_render::TextMenuItem::CopyText);
    assert_eq!(copied_on_click(), vec!["Hello world".to_owned()]);
    assert!(overlay.is_open());
    settle_frames(&mut overlay);
}

/// Codes read after the words get their chips when they come; those of a scan no longer
/// shown get none.
#[test]
fn chips_of_codes_that_come_late_show_when_they_come() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    assert!(chips_of(&overlay).is_empty());
    let late = |token| snip_ocr::Done {
        token,
        text: Ok(snip_text::Recognised::default()),
        qr: vec![snip_ocr::QrHit {
            text: "https://example.com/late".to_owned(),
            rect: rect(100, 100, 200, 200),
        }],
    };
    overlay.text_done(late(job.token + 1));
    assert!(chips_of(&overlay).is_empty(), "of another scan");
    overlay.text_done(late(job.token));
    let chips = chips_of(&overlay);
    assert_eq!(chips.len(), 1);
    assert_eq!(chips[0].label, "https://example.com/late");
    // The words are still there.
    let all = overlay.state.borrow().text.copy_all(&[]);
    assert_eq!(all.as_deref(), Some("Hello world"));
    settle_frames(&mut overlay);
}

/// One scan survives leaving Scan text to draw. Reopening it, undo, redo
/// and switching the pen rule must use the current drawing, without a rescan.
#[test]
fn covered_chips_follow_edits_to_a_kept_scan() {
    let code = rect(75, 12, 91, 28);
    for pen in [true, false] {
        let mut overlay = overlay_with_a_rectangle();
        let job = scan(&mut overlay);
        overlay.text_done(snip_ocr::Done {
            token: job.token,
            text: Ok(mail_words()),
            qr: vec![
                snip_ocr::QrHit {
                    text: "one".into(),
                    rect: code,
                },
                snip_ocr::QrHit {
                    text: "two".into(),
                    rect: rect(145, 12, 161, 28),
                },
            ],
        });
        let ids = |o: &Overlay| {
            chips_of(o)
                .into_iter()
                .map(|c| c.copy.id)
                .collect::<Vec<_>>()
        };
        let both = [ControlId::QrCopy(0), ControlId::QrCopy(1)];
        assert_eq!(ids(&overlay), both);
        if pen {
            click_button(&mut overlay, ControlId::ScanText);
            let line = Object::Stroke(snip_draw::Stroke {
                points: vec![PointF { x: 265., y: 220. }, PointF { x: 325., y: 220. }].into(),
                color: snip_draw::Color {
                    a: 255,
                    ..Default::default()
                },
                width: 12.,
                highlighter: false,
            });
            let mut s = overlay.state.borrow_mut();
            let (_, effect) = s
                .session
                .as_mut()
                .unwrap()
                .markup
                .edit_drawing(|d| d.add(line));
            s.drawn(effect, true);
            drop(s);
            click_button(&mut overlay, ControlId::ScanText);
        } else {
            click_button(&mut overlay, ControlId::QuickRedact);
        }
        assert_eq!(ids(&overlay), both[1..]);
        assert!(key(&overlay, u16::from(b'Z'), CTRL));
        assert_eq!(ids(&overlay), both);
        assert!(key(&overlay, u16::from(b'Y'), CTRL));
        assert_eq!(ids(&overlay), both[1..]);
        overlay.set_pen_hides(false);
        assert_eq!(ids(&overlay), if pen { &both[..] } else { &both[1..] });
        overlay.set_pen_hides(true);
        assert_eq!(ids(&overlay), both[1..]);
        assert!(take_jobs().is_empty());
    }
}

#[test]
fn failed_overlay_words_and_qr_copies_show_problem_toast_without_confirming() {
    use crate::app::CopyEnd;
    let mut overlay = overlay_with_a_rectangle();
    overlay.state.borrow_mut().copy_text = |_, reply| reply(CopyEnd::Failed);
    let job = scan(&mut overlay);
    overlay.text_done(snip_ocr::Done {
        token: job.token,
        text: Ok(hello_world()),
        qr: vec![snip_ocr::QrHit {
            text: "https://example.com".into(),
            rect: rect(100, 100, 200, 200),
        }],
    });
    click_button(&mut overlay, ControlId::CopyAllText);
    assert_eq!(
        toast_says(&overlay).as_deref(),
        Some(crate::record_flow::COPY_FAILED_TITLE)
    );
    assert_eq!(toast_kind(&overlay), Some(snip_render::ToastKind::Problem));
    overlay.state.borrow_mut().session.as_mut().unwrap().toast = None;
    let chip_copy = chips_of(&overlay)[0].copy.rect.centre();
    click_at(&mut overlay, chip_copy);
    assert_eq!(
        toast_says(&overlay).as_deref(),
        Some(crate::record_flow::COPY_FAILED_TITLE)
    );
    assert_eq!(toast_kind(&overlay), Some(snip_render::ToastKind::Problem));
    assert!(!chips_of(&overlay)[0].copy.copied);
    // Superseded (`Newer`) stays quiet.
    overlay.state.borrow_mut().session.as_mut().unwrap().toast = None;
    overlay.state.borrow_mut().copy_text = |_, reply| reply(CopyEnd::Newer);
    click_button(&mut overlay, ControlId::CopyAllText);
    assert_eq!(toast_says(&overlay), None);
    settle_frames(&mut overlay);
}
