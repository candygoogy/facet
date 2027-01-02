use super::*;

fn images() -> usize {
    IMAGES.with(std::cell::Cell::take)
}

/// Withhold clipboard answers while the editor keeps taking input.
#[test]
fn text_copy_can_cancel_only_the_picture_waiting_at_the_click() {
    thread_local! {
        static REPLY: RefCell<Option<crate::win_input::TextAnswer>> = const { RefCell::new(None) };
    }
    for (ended, edited, left) in [
        (CopyEnd::Copied, false, false),
        (CopyEnd::Failed, false, false),
        (CopyEnd::Newer, false, false),
        (CopyEnd::Copied, true, false),
        (CopyEnd::Copied, false, true),
        (CopyEnd::Failed, false, true),
    ] {
        let e = editor_with_text(pattern(300, 200));
        e.set_auto_copy(true);
        let mut s = e.state.borrow_mut();
        redact_step(&mut s, redaction(20.0));
        s.copy_text = |text, reply| {
            assert_eq!(text, "copied words");
            REPLY.with_borrow_mut(|r| *r = Some(reply));
        };
        s.markup.set_scan_text(true);
        assert!(s.markup.scan_text_on());
        s.copy_words("copied words");
        assert!(s.copy_due && s.toast.is_none());
        if edited {
            redact_step(&mut s, redaction(120.0));
        }
        if left {
            s.leave_scan_text();
            s.markup.set_scan_text(true);
        }
        REPLY.take().unwrap()(ended);
        s.read_answers(false);
        assert_eq!(s.copy_due, ended != CopyEnd::Copied || edited);
        // Spec §10: a failed clipboard copy while still in Scan text reports the problem,
        // while superseded (`Newer`) and abandoned (`left`) replies stay quiet.
        let expected = match (ended, left) {
            (CopyEnd::Copied, false) => Some((ToastKind::Done, snip_text::QR_TEXT_COPIED)),
            (CopyEnd::Failed, false) => {
                Some((ToastKind::Problem, crate::record_flow::COPY_FAILED_TITLE))
            }
            _ => None,
        };
        assert_eq!(
            s.toast_shown().map(|t| (t.message.kind, t.message.text)),
            expected
        );
        assert!(s.copying_text.is_none());
    }
}

#[test]
fn failed_qr_and_colour_copies_report_failure_without_confirming_or_cancelling() {
    let e = editor_with_text(pattern(400, 300));
    e.set_auto_copy(true);
    let (job, reply) = scan(&e);
    answer(
        &job,
        reply,
        Recognised::default(),
        vec![QrHit {
            text: "https://example.com".into(),
            rect: rect(100, 100, 200, 200),
        }],
    );
    {
        let mut s = e.state.borrow_mut();
        redact_step(&mut s, redaction(20.0));
        s.copy_text = |_, reply| reply(CopyEnd::Failed);
    }
    let copy = centre(e.state.borrow().shown_chips()[0].copy.rect);
    click_at(&e, copy);
    assert_eq!(
        e.toast().as_deref(),
        Some(crate::record_flow::COPY_FAILED_TITLE)
    );
    assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
    assert!(!e.state.borrow().scan.chips[0].copy.copied);
    assert!(e.state.borrow().copy_due);

    // Editor colour copy failing shows problem toast without a check or cancelling auto-copy.
    let e = picker_editor(true, PickerCopyFormat::Last);
    e.set_auto_copy(true);
    {
        let mut s = e.state.borrow_mut();
        redact_step(&mut s, redaction(20.0));
        s.copy_text = |_, reply| reply(CopyEnd::Failed);
    }
    click(&e, ControlId::ColorPick);
    click_at(&e, over(&e, 30.5, 250.5));
    assert_eq!(
        e.toast().as_deref(),
        Some(crate::record_flow::COPY_FAILED_TITLE)
    );
    assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
    assert!(picker_bar(&e).controls.iter().all(|c| !c.copied));
    assert!(e.state.borrow().copy_due);
    let notice = e.state.borrow().toast_shown().unwrap().rest;
    assert!(notice.top > picker_bar(&e).rect.bottom, "behind the picker");
    // A retry that works takes the failure away.
    e.state.borrow_mut().copy_text = record_text;
    click_at(&e, over(&e, 30.5, 250.5));
    let going = |e: &Editor| {
        let s = e.state.borrow();
        s.toast.as_ref().is_none_or(|t| t.dismissed.is_some())
    };
    assert!(going(&e));
    // Failing again right away takes the check back.
    e.state.borrow_mut().copy_text = |_, reply| reply(CopyEnd::Failed);
    click_at(&e, over(&e, 30.5, 250.5));
    assert!(picker_bar(&e).controls.iter().all(|c| !c.copied));
    // On a screen with another scale it still clears the picker's bar.
    let (notice, scale) = {
        let mut s = e.state.borrow_mut();
        let now = s.scale;
        s.scale = now * 2;
        (s.toast_shown().unwrap().rest, now)
    };
    assert!(notice.top > picker_bar(&e).rect.bottom * 2);
    e.state.borrow_mut().scale = scale;
}

/// A failed text copy and a picture copied by hand: the newer one's notice wins.
#[test]
fn the_newer_of_a_failed_text_and_a_picture_copy_has_the_notice() {
    thread_local! {
        static PIC: RefCell<Option<crate::app::CopyDone>> = const { RefCell::new(None) };
        static TXT: RefCell<Option<crate::win_input::TextAnswer>> = const { RefCell::new(None) };
    }
    let e = editor_with_text(pattern(400, 300));
    {
        let mut s = e.state.borrow_mut();
        s.copy_image = |_, _, done| PIC.set(Some(done));
        s.copy_text = |_, reply| TXT.set(Some(reply));
        // Older picture vs newer failed text: text failure wins.
        s.copy_by_hand(false);
        s.markup.set_scan_text(true);
        s.copy_words("newer");
        TXT.take().unwrap()(CopyEnd::Failed);
        s.read_answers(false);
        PIC.take().unwrap()(Ok(()));
        s.read_answers(false);
        assert_eq!(
            s.toast_shown().map(|t| (t.message.kind, t.message.text)),
            Some((ToastKind::Problem, crate::record_flow::COPY_FAILED_TITLE))
        );
        // Older failed text vs newer picture: picture wins and old text stays quiet.
        s.copy_words("older");
        s.copy_by_hand(false);
        TXT.take().unwrap()(CopyEnd::Failed);
        s.read_answers(false);
        PIC.take().unwrap()(Ok(()));
        s.read_answers(false);
        assert_eq!(
            s.toast_shown().map(|t| (t.message.kind, t.message.text)),
            Some((ToastKind::Done, "Copied to clipboard"))
        );
    }
}

/// Clicks Scan text: the job the stand-in recogniser got, and where its result goes.
fn scan(e: &Editor) -> (snip_ocr::Job, Reply) {
    click(e, ControlId::ScanText);
    JOBS.with(|j| j.borrow_mut().pop())
        .expect("Scan text started a scan")
}

/// Words of one line in the scanned picture's pixels, each 50 by 20 at `(x, y)`.
fn words_at(words: &[(&str, f32, f32)]) -> snip_text::Recognised {
    snip_text::Recognised {
        lines: vec![snip_text::Line {
            words: words
                .iter()
                .map(|&(text, x, y)| snip_text::Word {
                    text: text.to_owned(),
                    height: None,
                    rect: RectF {
                        left: x,
                        top: y,
                        right: x + 50.0,
                        bottom: y + 20.0,
                    },
                })
                .collect(),
        }],
    }
}

fn hello_world() -> snip_text::Recognised {
    words_at(&[("Hello", 10.0, 10.0), ("world", 70.0, 10.0)])
}

#[test]
fn a_scan_after_a_crop_reads_the_cropped_picture_and_its_words_lie_there() {
    let picture = pattern(400, 300);
    let e = editor_with_text(Arc::clone(&picture));
    {
        let mut s = e.state.borrow_mut();
        assert!(s.markup.doc.set_crop(Some(rect(100, 50, 300, 250))));
        s.fit();
    }
    let (job, reply) = scan(&e);
    // The editor's own picture goes, not a copy, with the crop to read.
    assert!(Arc::ptr_eq(&job.picture, &picture));
    assert_eq!(job.crop, Some(rect(100, 50, 300, 250)));
    let part = job.part().unwrap();
    assert_eq!(part.size, Size { w: 200, h: 200 });
    assert_eq!(part.pixel(0, 0), picture.pixel(100, 50));
    assert_eq!(part.pixel(199, 199), picture.pixel(299, 249));
    answer(&job, reply, hello_world(), Vec::new());
    // "Hello" lies at 10,10 of the cropped picture: 110,60 of the whole.
    click_at(&e, over(&e, 130.0, 70.0));
    key(&e, EditorKey::Copy);
    assert_eq!(copied(), vec!["Hello".to_owned()]);
    // Zoomed in, the words follow: "world" is where the zoom shows it.
    key(&e, EditorKey::ZoomIn);
    key(&e, EditorKey::ZoomIn);
    click_at(&e, over(&e, 190.0, 70.0));
    key(&e, EditorKey::Copy);
    assert_eq!(copied(), vec!["world".to_owned()]);
    assert_eq!(images(), 0);
}

/// Scan text's glow shows only once a scan has run for 167 ms, round the picture, and
/// fades out over the words; a scan answered sooner never shows it.
#[test]
fn a_slow_scan_glows_round_the_picture_and_a_quick_one_never_does() {
    let e = animated_editor_with_text(true);
    let (job, reply) = scan(&e);
    let started = {
        let s = e.state.borrow();
        let (started, fading) = s.scan_glow.expect("a scan runs");
        assert!(fading.is_none());
        assert!(s.glow_at(started + Duration::from_millis(160)).is_none());
        assert!(s.glow_at(started + snip_render::SCAN_GLOW_DELAY).is_some());
        started
    };
    // Answered late, 300 ms on by the frames' clock: the glow fades out over the words.
    e.state.borrow_mut().frame_clock = Some(started + Duration::from_millis(300));
    answer(&job, reply, hello_world(), Vec::new());
    let s = e.state.borrow();
    let (_, fading) = s.scan_glow.expect("fading out");
    let fading = fading.unwrap();
    assert!(s.glow_at(fading).is_some());
    assert!(s.glow_at(fading + snip_render::GLOW_FADE).is_none());
    drop(s);
    // A quick scan: answered at once, nothing glows.
    let e = animated_editor_with_text(true);
    e.state.borrow_mut().frame_clock = Some(started);
    let (job, reply) = scan(&e);
    answer(&job, reply, hello_world(), Vec::new());
    assert!(e.state.borrow().scan_glow.is_none());
}

#[test]
fn ctrl_c_with_words_selected_copies_their_text_and_not_the_picture() {
    let e = editor_with_text(pattern(400, 300));
    let (job, reply) = scan(&e);
    answer(&job, reply, hello_world(), Vec::new());
    // A drag from "Hello" to "world" selects both.
    let (from, to) = (over(&e, 20.0, 20.0), over(&e, 100.0, 22.0));
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, from);
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, to);
    send(&e, WM_LBUTTONUP, 0, to);
    key(&e, EditorKey::Copy);
    assert_eq!(copied(), vec!["Hello world".to_owned()]);
    assert_eq!(images(), 0);
    assert_eq!(e.toast(), Some(as_toast("Text copied")));
    // Copy all text, Ctrl+A then Copy selected text: the same.
    click(&e, ControlId::CopyAllText);
    click_at(&e, over(&e, 20.0, 20.0));
    key(&e, EditorKey::SelectAll);
    click(&e, ControlId::CopySelectedText);
    assert_eq!(copied(), vec!["Hello world".to_owned(); 2]);
    // With no word selected, Ctrl+C copies the picture, and the words go.
    click_at(&e, over(&e, 300.0, 200.0));
    key(&e, EditorKey::Copy);
    assert!(copied().is_empty());
    assert_eq!(images(), 1);
    assert_eq!(*e.state.borrow().text.state(), TextState::Off);
    assert!(e.is_open());
}

#[test]
fn a_selection_dragged_down_a_line_repaints_that_line_not_the_canvas() {
    let e = editor_with_text(pattern(400, 300));
    let (job, reply) = scan(&e);
    // Four lines of three words, 30 px apart.
    let lines = (0..4)
        .map(|line| {
            let y = 10.0 + line as f32 * 30.0;
            words_at(&[("one", 10.0, y), ("two", 70.0, y), ("six", 130.0, y)])
                .lines
                .remove(0)
        })
        .collect();
    answer(&job, reply, snip_text::Recognised { lines }, Vec::new());
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, over(&e, 20.0, 20.0));
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, over(&e, 170.0, 50.0));
    {
        // Nothing else changes meanwhile: the toast saying how to select words goes, and
        // what waits to be painted is dropped.
        let mut s = e.state.borrow_mut();
        s.toast = None;
        s.schedule();
        s.parts.clear();
    }
    // Down to the last word of line 3: only that line's highlights change.
    send(&e, WM_MOUSEMOVE, MK_LBUTTON, over(&e, 170.0, 80.0));
    let (canvas, parts) = {
        let s = e.state.borrow();
        (s.canvas(), s.scheduled.clone())
    };
    let parts = parts.expect("parts, not the whole window");
    let (a, z) = (over(&e, 10.0, 70.0), over(&e, 180.0, 90.0));
    let band = Rect {
        left: a.x - 8,
        top: a.y - 8,
        right: z.x + 8,
        bottom: z.y + 8,
    };
    assert!(!parts.is_empty());
    for r in &parts {
        assert_ne!(*r, canvas);
        assert_eq!(r.intersect(&band), Some(*r), "{r:?} outside {band:?}");
    }
    send(&e, WM_LBUTTONUP, 0, over(&e, 170.0, 80.0));
}

#[test]
fn quick_redact_waits_for_the_scan_and_the_redactions_can_be_removed() {
    let e = editor_with_text(pattern(400, 300));
    let (job, reply) = scan(&e);
    // Clicked while the scan runs: applied when its result comes.
    click(&e, ControlId::QuickRedact);
    assert!(redactions(&e).is_empty());
    let words = words_at(&[("Mail", 10.0, 10.0), ("anna@example.com", 70.0, 10.0)]);
    answer(&job, reply, words, Vec::new());
    let boxed = RectF {
        left: 68.0,
        top: 8.0,
        right: 122.0,
        bottom: 32.0,
    };
    assert_eq!(redactions(&e), vec![boxed]);
    assert_eq!(
        e.toast().as_deref(),
        Some("1 email redacted. Check the rest before you share.")
    );
    click(&e, ControlId::CopyAllText);
    assert_eq!(copied(), vec!["Mail [REDACTED]".to_owned()]);
    // A right-click on the box: Remove redaction.
    send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
    click(&e, ControlId::TextMenu(TextMenuItem::RemoveRedaction));
    assert!(redactions(&e).is_empty());
    assert_eq!(e.toast(), Some(as_toast(snip_text::SELECTION_UNREDACTED)));
    // Redact text on the word under a right-click.
    send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
    click(&e, ControlId::TextMenu(TextMenuItem::RedactText));
    assert_eq!(redactions(&e), vec![boxed]);
    assert_eq!(e.toast(), Some(as_toast(snip_text::SELECTION_REDACTED)));
    // The chevron's flyout: Remove all redactions.
    click(&e, ControlId::RedactOptions);
    assert_eq!(
        e.flyout(),
        Some(FlyoutKind::Redact {
            emails: true,
            phones: true
        })
    );
    click(&e, ControlId::RemoveAllRedactions);
    assert!(redactions(&e).is_empty());
    assert_eq!(e.toast(), Some(as_toast(snip_text::ALL_REDACTIONS_REMOVED)));
    assert_eq!(e.flyout(), None);
    assert!(e.is_open());
}

fn line_over_mail() -> snip_draw::Object {
    snip_draw::Object::Stroke(snip_draw::Stroke {
        points: vec![PointF { x: 65.0, y: 20.0 }, PointF { x: 125.0, y: 20.0 }].into(),
        color: snip_draw::Color {
            a: 255,
            ..snip_draw::Color::default()
        },
        width: 12.0,
        highlighter: false,
    })
}

/// A thick pen line hides the word and the code under it, until the settings' switch is
/// turned off in the open window; a black box hides them either way.
#[test]
fn the_pen_lines_switch_works_in_an_open_editor() {
    let e = editor_with_text(pattern(400, 300));
    let (job, reply) = scan(&e);
    e.state.borrow_mut().markup.doc.add(line_over_mail());
    let code = snip_ocr::QrHit {
        text: "https://example.com/".into(),
        rect: rect(75, 12, 91, 28),
    };
    answer(&job, reply, mail_words(), vec![code]);
    let copies = |want: &str, chips: usize| {
        click(&e, ControlId::CopyAllText);
        assert_eq!(copied(), vec![want.to_owned()]);
        let mut s = e.state.borrow_mut();
        s.place_chips();
        assert_eq!(s.scan.chips.len(), chips, "{want}");
    };
    copies("Mail [REDACTED]", 0);
    e.set_pen_hides(false);
    copies("Mail anna@example.com", 1);
    e.set_pen_hides(true);
    copies("Mail [REDACTED]", 0);
    e.set_pen_hides(false);
    click(&e, ControlId::QuickRedact);
    copies("Mail [REDACTED]", 0);
}

fn mail_words() -> snip_text::Recognised {
    words_at(&[("Mail", 10.0, 10.0), ("anna@example.com", 70.0, 10.0)])
}

/// Ctrl+C copied the picture, and no text.
fn ctrl_c_copies_the_picture(e: &Editor, what: &str) {
    key(e, EditorKey::Copy);
    assert_eq!(images(), 1, "{what}");
    assert!(copied().is_empty(), "{what}");
}

#[test]
fn ctrl_c_after_redacting_copies_the_picture() {
    for action in ["menu", "quick", "pending"] {
        let e = editor_with_text(pattern(400, 300));
        let (job, reply) = scan(&e);
        match action {
            "menu" => {
                answer(&job, reply, hello_world(), Vec::new());
                send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
                click(&e, ControlId::TextMenu(TextMenuItem::RedactText));
            }
            "pending" => {
                click(&e, ControlId::QuickRedact);
                answer(&job, reply, mail_words(), Vec::new());
            }
            _ => {
                answer(&job, reply, mail_words(), Vec::new());
                key(&e, EditorKey::SelectAll);
                click(&e, ControlId::QuickRedact);
            }
        }
        assert_eq!(redactions(&e).len(), 1, "{action}");
        ctrl_c_copies_the_picture(&e, action);
    }
}

#[test]
fn every_text_copy_says_text_copied() {
    let e = editor_with_text(pattern(400, 300));
    let (job, reply) = scan(&e);
    answer(&job, reply, hello_world(), Vec::new());
    let says = |what: &str| {
        assert_eq!(copied().len(), 1, "{what}");
        assert_eq!(e.toast(), Some(as_toast("Text copied")), "{what}");
        e.state.borrow_mut().toast = None;
    };
    key(&e, EditorKey::SelectAll);
    key(&e, EditorKey::Copy);
    says("Ctrl+C");
    click(&e, ControlId::CopySelectedText);
    says("Copy selected text");
    click(&e, ControlId::CopyAllText);
    says("Copy all text");
    send(&e, WM_RBUTTONUP, 0, over(&e, 90.0, 20.0));
    click(&e, ControlId::TextMenu(TextMenuItem::CopyText));
    says("Copy text");
    assert_eq!(images(), 0);
}

#[test]
fn a_scan_with_words_says_how_to_select_them_but_not_one_quick_redact_started() {
    let e = editor_with_text(pattern(400, 300));
    let (job, reply) = scan(&e);
    answer(&job, reply, hello_world(), Vec::new());
    assert_eq!(e.toast(), Some(as_toast(DRAG_TO_SELECT)));
    // Quick redact with no scan yet (Scan text mode with none run): its own message.
    let e = editor_with_text(pattern(400, 300));
    e.state.borrow_mut().markup.set_scan_text(true);
    click(&e, ControlId::QuickRedact);
    let (job, reply) = JOBS
        .with(|j| j.borrow_mut().pop())
        .expect("Quick redact started a scan");
    answer(&job, reply, hello_world(), Vec::new());
    assert_eq!(e.toast().as_deref(), Some(snip_text::NOTHING_TO_REDACT));
}

#[test]
fn an_empty_scan_says_no_text_or_qr() {
    let e = editor_with_text(pattern(400, 300));
    let (job, reply) = scan(&e);
    answer(&job, reply, snip_text::Recognised::default(), Vec::new());
    assert_eq!(e.toast(), Some(as_toast(snip_text::NO_TEXT_OR_QR)));
    let s = e.state.borrow();
    let toast = s.toast_shown().unwrap();
    // The overlay's toast, a note, 8 DIPs under the row, centred over the canvas.
    assert_eq!(toast.message.kind, ToastKind::Note);
}

#[test]
fn scan_text_clicked_again_turns_the_mode_off_and_a_third_click_shows_the_words_again() {
    let e = editor_with_text(pattern(400, 300));
    let (job, reply) = scan(&e);
    answer(&job, reply, hello_world(), Vec::new());
    key(&e, EditorKey::SelectAll);
    click(&e, ControlId::ScanText);
    assert!(!e.state.borrow().markup.scan_text_on());
    assert!(e.control_rect(ControlId::CopyAllText).is_none());
    assert!(matches!(
        *e.state.borrow().text.state(),
        TextState::Ready { .. }
    ));
    click(&e, ControlId::ScanText);
    assert!(e.state.borrow().markup.scan_text_on());
    // One scan in all: the stand-in recogniser got no second job.
    assert_eq!(JOBS.with(|j| j.borrow().len()), 0);
    click(&e, ControlId::CopyAllText);
    assert_eq!(copied(), vec!["Hello world".to_owned()]);
    ctrl_c_copies_the_picture(&e, "after the third click");
}

#[test]
fn scan_chip_actions_stay_live_when_the_code_fills_the_canvas() {
    let e = editor_with_text(pattern(160, 160));
    let (job, reply) = scan(&e);
    let code = QrHit {
        text: "https://example.com".into(),
        rect: rect(0, 0, 160, 160),
    };
    answer(&job, reply, Recognised::default(), vec![code]);
    let mut s = e.state.borrow_mut();
    let (client, zoom, pan) = (s.client, s.zoom, s.pan);
    // A view occupied entirely by the code, then back to the original view.
    s.client = Size { w: 800, h: 500 };
    s.zoom.factor = 8.0;
    s.pan = PointF::default();
    s.place_chips();
    let chip = &s.shown_chips()[0];
    assert_eq!(chip.rect.intersect(&s.canvas()), Some(chip.rect));
    assert_eq!(chip.rect.top, s.canvas().top);
    let open = centre(chip.primary.as_ref().unwrap().rect);
    let copy = centre(chip.copy.rect);
    drop(s);
    click_at(&e, open);
    assert_eq!(opened(), vec!["https://example.com".to_owned()]);
    click_at(&e, copy);
    assert_eq!(copied(), vec!["https://example.com".to_owned()]);
    let mut s = e.state.borrow_mut();
    (s.client, s.zoom, s.pan) = (client, zoom, pan);
    s.place_chips();
    let copy = centre(s.shown_chips()[0].copy.rect);
    drop(s);
    click_at(&e, copy);
    assert_eq!(copied(), vec!["https://example.com".to_owned()]);
}

/// Codes read after the words get their chips when they come.
#[test]
fn chips_of_codes_that_come_late_show_when_they_come() {
    let e = editor_with_text(pattern(300, 240));
    let (job, reply) = scan(&e);
    reply(Done {
        token: job.token,
        text: Ok(words_at(&[("word", 10.0, 10.0)])),
        qr: Vec::new(),
    });
    pump();
    assert!(e.state.borrow().shown_chips().is_empty());
    reply(Done {
        token: job.token,
        text: Ok(snip_text::Recognised::default()),
        qr: vec![QrHit {
            text: "https://example.com/late".into(),
            rect: rect(100, 100, 200, 200),
        }],
    });
    pump();
    let s = e.state.borrow();
    assert_eq!(s.shown_chips().len(), 1);
    assert!(s.text.copy_all(&[]).is_some());
}

#[test]
fn a_qr_result_keeps_a_recognition_error_and_misses_its_notice() {
    let e = editor_with_text(pattern(300, 240));
    let (job, reply) = scan(&e);
    reply(Done {
        token: job.token,
        text: Err(snip_ocr::OcrError::NoLanguage),
        qr: vec![QrHit {
            text: "hello".into(),
            rect: rect(10, 10, 290, 230),
        }],
    });
    pump();
    let s = e.state.borrow();
    let toast = s.toast_shown().unwrap();
    assert_eq!(toast.message.kind, ToastKind::Problem);
    assert!(s.shown_chips()[0].rect.intersect(&toast.rest).is_none());
}

#[test]
fn a_link_codes_open_button_opens_it_and_the_editor_stays() {
    let e = editor_with_text(pattern(1200, 800));
    let (job, reply) = scan(&e);
    let code = QrHit {
        text: "https://example.com/menu".to_owned(),
        rect: rect(500, 100, 600, 200),
    };
    answer(&job, reply, snip_text::Recognised::default(), vec![code]);
    let chips = e.state.borrow().scan.chips.clone();
    assert_eq!(chips.len(), 1);
    // The fit margin is tight here, so the chip can use the picture below the code.
    let bottom = over(&e, 550.0, 200.0).y;
    let picture = e.state.borrow().shown().whole_pixels();
    assert!(chips[0].rect.top >= bottom, "{:?}", chips[0].rect);
    assert!(chips[0].rect.top <= picture.bottom + e.state.borrow().px(8.0));
    let primary = chips[0].primary.clone().unwrap();
    click_at(&e, centre(primary.rect));
    assert_eq!(opened(), vec!["https://example.com/menu".to_owned()]);
    assert!(e.is_open());
    click_at(&e, centre(chips[0].copy.rect));
    assert_eq!(copied(), vec!["https://example.com/menu".to_owned()]);
    // The chip confirms Copy with its own check.
    e.state.borrow_mut().schedule();
    assert_eq!(e.toast(), None);
    assert!(e.state.borrow().scan.chips[0].copy.copied);
    assert!(opened().is_empty());
}

#[test]
fn annotation_cancel_during_undo_press_keeps_the_redaction() {
    let e = held_auto_copying();
    let mask = redaction(20.0);
    e.state
        .borrow_mut()
        .markup
        .doc
        .add(snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: mask,
        }));
    click(&e, ControlId::AddText);
    click_at(&e, over(&e, 120.0, 100.0));
    send(&e, WM_CHAR, 65, Point { x: 1, y: 0 });
    let undo = centre(e.control_rect(ControlId::Undo).unwrap());
    send(&e, WM_LBUTTONDOWN, MK_LBUTTON, undo);
    press_key(&e, VK_ESCAPE.0);
    send(&e, WM_LBUTTONUP, 0, undo);
    assert_eq!(redactions(&e), [mask]);
    let s = e.state.borrow();
    assert!(!s.markup.editing_label());
    assert!(s.markup.doc.can_undo() && !s.markup.doc.can_redo());
    assert!(!s.copy_due && s.copy_back.is_none() && pictures().is_empty());
}

#[test]
fn caption_cut_waits_for_success_and_drops_the_reply_on_close() {
    thread_local! {
        static REPLY: RefCell<Option<crate::win_input::TextAnswer>> = const { RefCell::new(None) };
    }
    for close in [false, true] {
        let e = editor_with_text(pattern(300, 200));
        e.state.borrow_mut().copy_text = |text, reply| {
            assert_eq!(text, "hello");
            REPLY.set(Some(reply));
        };
        click(&e, ControlId::AddText);
        write_at(&e, over(&e, 120.0, 100.0), "hello");
        for key in *b"AX" {
            press_with(&e, VIRTUAL_KEY(key.into()), &[VK_CONTROL], false, false);
        }
        let mut s = e.state.borrow_mut();
        assert!(s.markup.label_modified());
        let reply = REPLY.take().unwrap();
        if close {
            s.close_now();
            assert!(s.copying_text.is_none());
            reply(CopyEnd::Copied);
            assert!(!s.answers.pending.load(Ordering::Acquire));
        } else {
            reply(CopyEnd::Copied);
            s.read_answers(false);
            assert!(!s.markup.label_modified());
        }
    }
}
