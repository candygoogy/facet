//! Quick redact, Redact text and removing redactions.

use super::*;

/// Clicks the open flyout's control `id`.
fn click_flyout_control(overlay: &mut Overlay, id: ControlId) {
    let p = {
        let state = overlay.state.borrow();
        let f = state.session.as_ref().unwrap().markup.flyout.as_ref();
        let r = f
            .unwrap()
            .controls
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .rect;
        at((r.left + r.right) / 2, (r.top + r.bottom) / 2)
    };
    overlay.state.borrow_mut().on_down(p);
    overlay.state.borrow_mut().on_up(p);
}

#[test]
fn quick_redact_before_any_scan_starts_one_and_redacts_when_its_result_comes() {
    let mut overlay = overlay_with_a_rectangle();
    // Scan text mode with no scan run (as after one that could not start).
    {
        let mut state = overlay.state.borrow_mut();
        state.session.as_mut().unwrap().markup.set_scan_text(true);
    }
    click_button(&mut overlay, ControlId::QuickRedact);
    let job = wait_for_job(&mut overlay);
    assert_eq!(redactions_of(&overlay), vec![]);
    answer(&mut overlay, &job, mail_words());
    // 70,10..120,30 of the picture, whose top-left is at 200,200, grown by 2.
    assert_eq!(
        redactions_of(&overlay),
        vec![RectF {
            left: 268.0,
            top: 208.0,
            right: 322.0,
            bottom: 232.0,
        }]
    );
    assert_eq!(
        toast_says(&overlay).as_deref(),
        Some("1 email redacted. Check the rest before you share.")
    );
    // With the words in, at once: nothing new.
    click_button(&mut overlay, ControlId::QuickRedact);
    assert_eq!(toast_says(&overlay), Some(as_toast(NOTHING_TO_REDACT)));
    assert_eq!(redactions_of(&overlay).len(), 1);
    click_button(&mut overlay, ControlId::CopyAllText);
    assert_eq!(copied_on_click(), vec!["Mail [REDACTED]".to_owned()]);
    assert!(overlay.is_open());
    settle_frames(&mut overlay);
}

#[test]
fn quick_redact_during_a_scan_waits_for_its_result_and_the_options_apply() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    // The chevron opens the options; email addresses off.
    click_button(&mut overlay, ControlId::RedactOptions);
    assert_eq!(
        menu_of(&overlay).map(|(kind, _)| kind),
        Some(snip_render::FlyoutKind::Redact {
            emails: true,
            phones: true
        })
    );
    click_flyout_control(&mut overlay, ControlId::RedactEmails);
    assert_eq!(
        menu_of(&overlay).map(|(kind, _)| kind),
        Some(snip_render::FlyoutKind::Redact {
            emails: false,
            phones: true
        })
    );
    click_button(&mut overlay, ControlId::QuickRedact);
    answer(&mut overlay, &job, mail_words());
    assert_eq!(redactions_of(&overlay), vec![]);
    assert_eq!(toast_says(&overlay), Some(as_toast(NOTHING_TO_REDACT)));
    // The options stay off when the flyout opens again.
    click_button(&mut overlay, ControlId::RedactOptions);
    click_flyout_control(&mut overlay, ControlId::RedactEmails);
    click_button(&mut overlay, ControlId::QuickRedact);
    assert_eq!(redactions_of(&overlay).len(), 1);
    click_button(&mut overlay, ControlId::RedactOptions);
    click_flyout_control(&mut overlay, ControlId::RemoveAllRedactions);
    assert_eq!(redactions_of(&overlay), vec![]);
    assert_eq!(toast_says(&overlay), Some(as_toast(ALL_REDACTIONS_REMOVED)));
    assert_eq!(menu_of(&overlay), None);
    settle_frames(&mut overlay);
}

#[test]
fn the_text_menu_redacts_the_selected_words_and_removes_a_redaction() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    // A right-click on "world" selects it; Redact text covers it.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    click_menu(&mut overlay, snip_render::TextMenuItem::RedactText);
    assert_eq!(
        redactions_of(&overlay),
        vec![RectF {
            left: 268.0,
            top: 208.0,
            right: 322.0,
            bottom: 232.0,
        }]
    );
    assert_eq!(toast_says(&overlay), Some(as_toast(SELECTION_REDACTED)));
    click_button(&mut overlay, ControlId::CopyAllText);
    assert_eq!(copied_on_click(), vec!["Hello [REDACTED]".to_owned()]);
    // A right-click on the box: Remove redaction.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    click_menu(&mut overlay, snip_render::TextMenuItem::RemoveRedaction);
    assert_eq!(redactions_of(&overlay), vec![]);
    assert_eq!(toast_says(&overlay), Some(as_toast(SELECTION_UNREDACTED)));
    settle_frames(&mut overlay);
}
