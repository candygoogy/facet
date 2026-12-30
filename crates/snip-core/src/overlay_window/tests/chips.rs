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
        .on_move(centre_of(chip.copy.rect), false);
    overlay.state.borrow_mut().show_tip();
    assert_eq!(tip_text(&overlay).as_deref(), Some("Copy link"));
    // Open link hands the address to Windows; the overlay goes, as with Esc, so the
    // browser shows.
    click_at(&mut overlay, centre_of(primary.rect));
    assert_eq!(opened(), vec!["https://example.com/menu".to_owned()]);
    assert!(copied_on_click().is_empty());
    assert!(!overlay.is_open());
    settle_frames(&mut overlay);
}

#[test]
fn a_wifi_codes_chip_only_copies_its_text() {
    let text = "WIFI:S:Made-up net;T:WPA;P:not-a-secret;;";
    let (mut overlay, chip) = overlay_with_a_code(text);
    assert!(chip.primary.is_none());
    assert_eq!(chip.label, text);
    click_at(&mut overlay, centre_of(chip.copy.rect));
    assert_eq!(copied_on_click(), vec![text.to_owned()]);
    // The chip shows what it copied: its copy button confirms it with the check, no toast
    // (the scan's note, no words found, stays its time).
    settle_frames(&mut overlay);
    assert_ne!(
        toast_says(&overlay),
        Some(as_toast(snip_text::QR_TEXT_COPIED))
    );
    assert!(chips_of(&overlay)[0].copy.copied);
    assert!(opened().is_empty());
    assert!(overlay.is_open());
    settle_frames(&mut overlay);
}

#[test]
fn an_email_codes_chip_shows_and_copies_the_bare_address() {
    let (mut overlay, chip) = overlay_with_a_code("mailto:someone@example.com?subject=Hi");
    assert_eq!(chip.label, "someone@example.com");
    assert!(chip.primary.is_some());
    click_at(&mut overlay, centre_of(chip.copy.rect));
    assert_eq!(copied_on_click(), vec!["someone@example.com".to_owned()]);
    assert!(opened().is_empty());
    settle_frames(&mut overlay);
}

#[test]
fn a_tooltip_showing_swaps_to_the_next_button_at_once() {
    // As WinUI's, the next button's tooltip shows on the move
    // that reaches it, without the hover time; the old one is gone.
    let mut overlay = overlay_with_a_rectangle();
    let pen = toolbar_button(&overlay, ControlId::Pen);
    let highlighter = toolbar_button(&overlay, ControlId::Highlighter);
    overlay.state.borrow_mut().on_move(pen, false);
    assert_eq!(tip_text(&overlay), None);
    overlay.state.borrow_mut().show_tip();
    let first = tip_text(&overlay).expect("Pen's tooltip");
    overlay.state.borrow_mut().on_move(highlighter, false);
    let now = {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        let bar = s.markup.shown_toolbar().unwrap();
        let bounds = state.layout.nearest(centre_of_rect(bar.rect)).bounds;
        (
            s.tip.shown.clone(),
            tooltip_for(bar, ControlId::Highlighter, bounds),
        )
    };
    assert!(now.0.is_some());
    assert_eq!(now.0, now.1);
    assert_ne!(tip_text(&overlay), Some(first));
    // Leaving the toolbar hides it; back on a button, the hover time is waited again.
    overlay.state.borrow_mut().on_move(at(500, 400), false);
    assert_eq!(tip_text(&overlay), None);
    overlay.state.borrow_mut().on_move(pen, false);
    assert_eq!(tip_text(&overlay), None);
    // A press hides it too, and the next button waits.
    overlay.state.borrow_mut().show_tip();
    assert!(tip_text(&overlay).is_some());
    overlay.state.borrow_mut().hide_tip();
    overlay.state.borrow_mut().on_move(highlighter, false);
    assert_eq!(tip_text(&overlay), None);
    settle_frames(&mut overlay);
}

#[test]
fn a_hint_and_a_bar_tooltip_never_show_together() {
    // "Text copied" fading out beside the pointer on the toolbar
    // while the next button's tooltip came looked like two tooltips at once.
    let mut overlay = overlay_with_a_rectangle();
    let pen = toolbar_button(&overlay, ControlId::Pen);
    let highlighter = toolbar_button(&overlay, ControlId::Highlighter);
    let hint_or_leaving = |o: &Overlay| {
        let state = o.state.borrow();
        let s = state.session.as_ref().unwrap();
        s.hint.is_some() || s.hint_leaving.is_some()
    };
    // A tooltip showing: a hint replaces it.
    overlay.state.borrow_mut().on_move(pen, false);
    overlay.state.borrow_mut().show_tip();
    assert!(tip_text(&overlay).is_some());
    overlay
        .state
        .borrow_mut()
        .show_hint("Right-click to start over".into(), pen, HINT_SHOWS);
    assert_eq!(tip_text(&overlay), None);
    assert!(hint_shown(&overlay));
    // The next button's tooltip, once it shows, replaces the hint at once: no fade out.
    overlay.state.borrow_mut().on_move(highlighter, false);
    overlay.state.borrow_mut().show_tip();
    assert!(tip_text(&overlay).is_some());
    assert!(!hint_or_leaving(&overlay));
    settle_frames(&mut overlay);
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
    assert!(c.contains(centre_of(chips[0].copy.rect)));
    click_at(&mut overlay, centre_of(chips[0].copy.rect));
    assert_eq!(
        copied_on_click(),
        vec!["https://example.com/menu".to_owned()]
    );
    settle_frames(&mut overlay);
}

#[test]
fn hovering_a_qr_chip_outlines_its_code() {
    let (mut overlay, _) = overlay_around_a_code("https://example.com/menu");
    let outline = |o: &Overlay| {
        let state = o.state.borrow();
        qr_outline(state.session.as_ref().unwrap())
    };
    assert_eq!(outline(&overlay), None);
    let chip = chips_of(&overlay)[0].clone();
    // Over the chip's panel, off its buttons, too.
    let label = at(chip.rect.left + 4, (chip.rect.top + chip.rect.bottom) / 2);
    overlay.state.borrow_mut().on_move(label, false);
    assert_eq!(outline(&overlay), Some(rect(300, 300, 400, 400)));
    overlay.state.borrow_mut().on_move(at(600, 200), false);
    assert_eq!(outline(&overlay), None);
    settle_frames(&mut overlay);
}

#[test]
fn in_scan_text_mode_a_right_click_on_a_word_opens_the_text_menu_elsewhere_it_starts_over() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    assert_eq!(menu_of(&overlay), word_menu());
    // It opens at the pointer, its top-left corner there.
    {
        let state = overlay.state.borrow();
        let f = state.session.as_ref().unwrap().markup.flyout.as_ref();
        let r = f.unwrap().rect;
        assert_eq!((r.left, r.top), (285, 220));
    }
    // Esc closes it; the overlay stays.
    assert!(overlay.state.borrow_mut().on_key(VK_ESCAPE.0, NO_MODS));
    assert_eq!(menu_of(&overlay), None);
    assert!(overlay.is_open());
    // A click outside closes it too.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    assert!(menu_of(&overlay).is_some());
    click_at(&mut overlay, at(600, 500));
    assert_eq!(menu_of(&overlay), None);
    // On the picture off the words, it starts over: with words found,
    // after a second right-click.
    overlay.state.borrow_mut().on_right_down(at(600, 500));
    assert_eq!(menu_of(&overlay), None);
    assert!(
        overlay
            .state
            .borrow()
            .session
            .as_ref()
            .unwrap()
            .selection
            .region()
            .is_some()
    );
    overlay.state.borrow_mut().on_right_down(at(600, 500));
    assert_eq!(menu_of(&overlay), None);
    {
        let state = overlay.state.borrow();
        assert!(state.session.as_ref().unwrap().selection.region().is_none());
    }
    assert!(!scan_text_on(&overlay));
    settle_frames(&mut overlay);
}

#[test]
fn in_scan_text_mode_a_right_click_on_a_redaction_offers_to_remove_it() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    {
        let mut state = overlay.state.borrow_mut();
        let s = state.session.as_mut().unwrap();
        s.markup.doc.add(Object::Redaction(snip_draw::Redaction {
            rect: RectF {
                left: 400.0,
                top: 400.0,
                right: 500.0,
                bottom: 450.0,
            },
        }));
    }
    overlay.state.borrow_mut().on_right_down(at(450, 420));
    assert_eq!(
        menu_of(&overlay),
        Some((
            snip_render::FlyoutKind::TextMenu(snip_render::TextMenuKind::Redaction),
            vec![ControlId::TextMenu(
                snip_render::TextMenuItem::RemoveRedaction
            )],
        ))
    );
    click_menu(&mut overlay, snip_render::TextMenuItem::RemoveRedaction);
    assert_eq!(menu_of(&overlay), None);
    assert_eq!(redactions_of(&overlay), vec![]);
    assert!(overlay.is_open());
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

/// The bars' motion at `at`, as the overlay's last frame took it.
fn motion_at(overlay: &Overlay, at: Instant) -> snip_render::Motion {
    let state = overlay.state.borrow();
    state.session.as_ref().unwrap().motion.motion(at)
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
fn scan_text_s_highlights_and_qr_chips_fade_in_and_out_as_tooltips() {
    // They appear when the scan is done and go when Scan text turns off, each
    // with a tooltip's fade (167 ms); at once with Windows' "Animation effects" off.
    for animations in [true, false] {
        let mut overlay = overlay_with_text_animated(
            Mode::Rectangle,
            &[at(200, 200), at(800, 600)],
            animations,
            true,
        );
        let job = scan(&mut overlay);
        overlay.text_done(snip_ocr::Done {
            token: job.token,
            text: Ok(hello_world()),
            qr: vec![snip_ocr::QrHit {
                text: "https://example.com".to_owned(),
                rect: rect(100, 100, 200, 200),
            }],
        });
        let shown = Instant::now();
        let m = motion_at(&overlay, shown);
        assert_eq!(m.words_fade.is_some(), animations, "{m:?}");
        assert_eq!(!m.chips_fade.is_empty(), animations, "{m:?}");
        let later = motion_at(&overlay, shown + snip_render::CLOSE);
        assert!(later.words_fade.is_none() && later.chips_fade.is_empty());
        // Scan text off: gone for input at once, fading out as ghosts.
        click_button(&mut overlay, ControlId::ScanText);
        assert!(!scan_text_on(&overlay));
        let off = Instant::now();
        let m = motion_at(&overlay, off);
        assert_eq!(m.words_ghost.is_some(), animations, "{m:?}");
        assert_eq!(!m.chips_ghost.is_empty(), animations, "{m:?}");
        let gone = motion_at(&overlay, off + snip_render::CLOSE);
        assert!(gone.words_ghost.is_none() && gone.chips_ghost.is_empty());
        settle_frames(&mut overlay);
    }
}
