use super::*;

/// The clipboard's answers reach the window as they do from its thread, without the
/// clipboard: a copy by hand that worked says "Copied to clipboard" (no top toast), one
/// that failed (on the clipboard, or before it as the picture was made) says "Couldn't
/// copy that image." (`ErrorCopyToClipboard`), an automatic one
/// says nothing.
#[test]
fn editor_copy_says_copied_or_couldn_t_and_auto_copy_says_nothing() {
    snip_win::set_dpi_awareness().unwrap();
    let picture = Arc::new(Bitmap::new(Size { w: 200, h: 100 }));
    let e = Editor::open_with(
        picture,
        None,
        EditorOptions {
            show: false,
            auto_copy: false,
            ..EditorOptions::default()
        },
    )
    .unwrap();
    let answer = |by_hand: bool, copied: CopyEnd| {
        let hwnd = {
            let mut s = e.state.borrow_mut();
            let manual = by_hand.then_some(s.auto_ticket);
            s.picture_notice = manual.map(|ticket| (ticket, "Copied to clipboard"));
            s.answers.list.lock().unwrap().push((manual, copied));
            s.hwnd
        };
        // SAFETY: our own window, on its thread.
        unsafe { SendMessageW(hwnd, WM_EDITOR_WAKE, Some(WPARAM(0)), Some(LPARAM(0))) };
    };
    answer(false, CopyEnd::Copied);
    assert_eq!(e.toast(), None, "an automatic copy says nothing");
    answer(true, CopyEnd::Newer);
    assert_eq!(e.toast(), None, "something newer was copied and stays");
    answer(true, CopyEnd::Failed);
    assert_eq!(
        e.toast().as_deref(),
        Some("Couldn\u{2019}t copy that image")
    );
    assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
    answer(true, CopyEnd::Copied);
    assert_eq!(e.toast().as_deref(), Some("Copied to clipboard"));
    assert!(
        e.take_requests().is_empty(),
        "the editor's own toast, not the app's top one"
    );
    // The picture could not be made: nothing reaches the clipboard, the same message.
    e.state.borrow_mut().fail_flatten = true;
    e.state.borrow_mut().copy_by_hand(false);
    assert_eq!(
        e.toast().as_deref(),
        Some("Couldn\u{2019}t copy that image")
    );
    assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
}

#[test]
fn a_late_failure_from_an_older_picture_copy_cannot_replace_a_newer_notice() {
    thread_local! {
        static REPLIES: RefCell<Vec<crate::app::CopyDone>> = const { RefCell::new(Vec::new()) };
    }
    let hold_picture = |_: SaveInput, _: ClipTicket, done: crate::app::CopyDone| {
        REPLIES.with_borrow_mut(|list| list.push(done));
    };
    let take_reply = || REPLIES.with_borrow_mut(|list| list.remove(0));

    // Superseded by a newer text copy.
    let e = editor_with_text(pattern(400, 300));
    {
        let mut s = e.state.borrow_mut();
        s.copy_image = hold_picture;
        s.copy_by_hand(false);
        s.markup.set_scan_text(true);
        s.copy_words("newer");
        assert_eq!(s.toast_shown().map(|t| t.message.text), Some("Text copied"));
        take_reply()(Err(snip_output::ClipError::Busy));
        s.read_answers(false);
    }
    assert_eq!(e.toast().as_deref(), Some("Text copied"));
    assert_eq!(toast_kind(&e), Some(ToastKind::Done));

    // Superseded by a newer manual picture copy.
    let e = editor_with_text(pattern(400, 300));
    {
        let mut s = e.state.borrow_mut();
        s.copy_image = hold_picture;
        s.copy_by_hand(false);
        s.copy_by_hand(false);
        let first = take_reply();
        let second = take_reply();
        second(Ok(()));
        s.read_answers(false);
        assert_eq!(
            s.toast_shown().map(|t| t.message.text),
            Some("Copied to clipboard")
        );
        first(Err(snip_output::ClipError::Busy));
        s.read_answers(false);
    }
    assert_eq!(e.toast().as_deref(), Some("Copied to clipboard"));
    assert_eq!(toast_kind(&e), Some(ToastKind::Done));

    // Current picture copy failing keeps its error message; Newer stays quiet.
    let e = editor_with_text(pattern(400, 300));
    {
        let mut s = e.state.borrow_mut();
        s.copy_image = hold_picture;
        s.copy_by_hand(false);
        take_reply()(Err(snip_output::ClipError::Newer));
        s.read_answers(false);
    }
    assert_eq!(e.toast(), None);
    {
        let mut s = e.state.borrow_mut();
        s.copy_by_hand(false);
        take_reply()(Err(snip_output::ClipError::Busy));
        s.read_answers(false);
    }
    assert_eq!(e.toast(), Some(as_toast(COPY_FAILED)));
    assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
}

/// `ErrorSomethingWentWrong`: the automatic copy of an edit whose picture
/// cannot be made says "Something went wrong." in the toast, not only in the log.
#[test]
fn an_automatic_copy_without_its_picture_says_something_went_wrong() {
    let e = plain_editor(None, true);
    e.state.borrow_mut().fail_flatten = true;
    e.state.borrow_mut().start_auto_copy();
    assert_eq!(e.toast().as_deref(), Some("Something went wrong"));
    assert_eq!(toast_kind(&e), Some(ToastKind::Problem));
}

#[test]
fn picture_copy_uses_shift_on_release() {
    for (down, up, scanning) in [
        (false, true, false),
        (true, true, false),
        (true, false, false),
        (false, false, false),
        (true, true, true),
    ] {
        let e = editor_with_text(pattern(424, 274));
        pictures();
        {
            let mut s = e.state.borrow_mut();
            s.copy_image = keep_image;
            s.markup.set_scan_text(scanning);
            // No file worker here. A PNG request must report the missing
            // worker, never silently put ordinary pixels on the clipboard.
            assert!(s.png_copies.is_none());
        }
        let p = centre(e.control_rect(ControlId::Copy).unwrap());
        let button = || {
            let s = e.state.borrow();
            state_of(s.markup.shown_toolbar().unwrap(), ControlId::Copy)
        };
        let shift = |held: bool| usize::from(held) << 2;
        send(&e, WM_LBUTTONDOWN, MK_LBUTTON | shift(down), p);
        assert_eq!(button(), Some(ControlState::Pressed));
        send(&e, WM_LBUTTONUP, shift(up), p);
        assert_eq!(button(), Some(ControlState::Hovered));
        let sent = pictures();
        if up && !scanning {
            assert!(sent.is_empty());
            assert_eq!(e.toast(), Some(as_toast(COPY_FAILED)));
        } else {
            assert_eq!(sent.len(), 1);
            assert!(e.toast().is_none());
        }
    }
}

#[test]
fn steps_in_a_row_copy_once_when_the_hold_ends_with_the_newest_picture() {
    let e = held_auto_copying();
    let mut s = e.state.borrow_mut();
    let start = Instant::now();
    s.frame_clock = Some(start);
    redact_step(&mut s, redaction(20.0));
    s.frame_clock = Some(start + AUTO_COPY_HOLD / 2);
    redact_step(&mut s, redaction(120.0));
    assert!(
        s.copy_due && s.copy_back.is_none(),
        "held, nothing flattened yet"
    );
    // A message queued for the first step cannot end the second step's hold.
    s.frame_clock = Some(start + AUTO_COPY_HOLD);
    drop(s);
    let tick = || send(&e, WM_TIMER, AUTO_COPY_TIMER, Point { x: 0, y: 0 });
    tick();
    let mut s = e.state.borrow_mut();
    assert!(s.copy_due && s.copy_back.is_none() && pictures().is_empty());
    s.frame_clock = Some(start + AUTO_COPY_HOLD + AUTO_COPY_HOLD / 2);
    drop(s);
    tick();
    let mut s = e.state.borrow_mut();
    assert!(!s.copy_due);
    poll_until_sent(&mut s);
    let sent = pictures();
    assert_eq!(sent.len(), 1, "one copy for both steps");
    assert_eq!(*sent[0], *s.flattened().unwrap());
    assert_eq!(
        sent[0].pixel(130, 40),
        Some([0, 0, 0, 0xff]),
        "the newest step"
    );
    for _ in 0..3 {
        s.poll_copy();
    }
    assert!(pictures().is_empty(), "nothing more follows");
}

#[test]
fn a_held_copy_goes_at_once_on_deactivation_and_on_close() {
    let e = held_auto_copying();
    redact_step(&mut e.state.borrow_mut(), redaction(20.0));
    send(&e, WM_ACTIVATE, WA_INACTIVE as usize, Point { x: 0, y: 0 });
    {
        let mut s = e.state.borrow_mut();
        assert!(
            !s.copy_due && s.copy_back.is_some(),
            "started on deactivation"
        );
        poll_until_sent(&mut s);
    }
    assert_eq!(pictures().len(), 1);
    // Closed while a step's copy is held: it reaches the clipboard anyway.
    let e = held_auto_copying();
    {
        let mut s = e.state.borrow_mut();
        redact_step(&mut s, redaction(120.0));
        assert!(s.copy_due);
        s.markup.doc.mark_saved();
        s.close_asked(false);
    }
    assert!(!e.is_open());
    let sent = pictures();
    assert_eq!(sent.len(), 1, "the held copy went as the window closed");
    assert_eq!(sent[0].pixel(130, 40), Some([0, 0, 0, 0xff]));
    // The same while the copy is on the graphics card, also as Facet quits.
    for quits in [false, true] {
        let e = auto_copying();
        {
            let mut s = e.state.borrow_mut();
            redact_step(&mut s, redaction(120.0));
            assert!(s.copy_back.is_some());
            s.markup.doc.mark_saved();
            if !quits {
                s.close_asked(false);
            }
        }
        drop(e);
        let sent = pictures();
        assert_eq!(sent.len(), 1, "quits: {quits}");
        assert_eq!(sent[0].pixel(130, 40), Some([0, 0, 0, 0xff]));
    }
}

/// Polls the automatic copy as the window's messages do, until it has gone.
fn poll_until_sent(s: &mut State) {
    let end = Instant::now() + Duration::from_secs(5);
    while s.copy_back.is_some() && Instant::now() < end {
        s.poll_copy();
        std::thread::yield_now();
    }
    assert!(s.copy_back.is_none(), "the picture came back");
}

#[test]
fn large_manual_copies_share_the_clicked_crop_without_assembling_it_here() {
    for (w, h) in [(800, 600), (1600, 1200)] {
        let e = editor_with_text(pattern(w, h));
        let mut s = e.state.borrow_mut();
        assert!(s.markup.doc.set_crop(Some(rect(11, 13, 781, 582))));
        redact_step(&mut s, redaction(20.0));
        let expected = s.flattened().unwrap();
        let first = s.clipboard_picture(None).unwrap();
        let second = s.clipboard_picture(None).unwrap();
        if w == 800 {
            assert!(matches!(first, row_copy::Source::Direct(_)));
        } else {
            assert!(matches!(first, row_copy::Source::Pending(_)));
        }
        assert!(s.shared_output.building.ready().is_none());

        // A later edit cannot change either request.
        assert!(s.markup.doc.undo());
        let (send, receive) = std::sync::mpsc::channel();
        for picture in [first, second] {
            let send = send.clone();
            s.row_copies.submit(picture, move |pixels| {
                send.send((pixels, std::thread::current().id())).unwrap();
            });
        }
        s.row_copies.finish();
        let (a, worker) = receive.try_recv().unwrap();
        let (b, _) = receive.try_recv().unwrap();
        match (&a, &b) {
            (SaveInput::Rows(a), SaveInput::Rows(b)) => assert!(Arc::ptr_eq(a, b)),
            (SaveInput::Ready(a), SaveInput::Ready(b)) => {
                assert_ne!(worker, std::thread::current().id());
                assert!(Arc::ptr_eq(a, b));
            }
            _ => panic!("the same requests used different pictures"),
        }
        assert_eq!(copy_pixels(a), expected, "{w}x{h}");
    }
}

#[test]
fn manual_copy_repaints_after_a_different_or_missing_read_back() {
    for changed in [false, true] {
        let e = auto_copying();
        let mut s = e.state.borrow_mut();
        redact_step(&mut s, redaction(20.0));
        if changed {
            assert!(s.markup.doc.set_crop(Some(rect(10, 10, 140, 180))));
        } else {
            let (_, read) = s.copy_back.as_mut().unwrap();
            assert!(read.wait().unwrap().is_some());
        }
        s.copy_by_hand(false);
        s.poll_copy();
        let sent = pictures();
        assert_eq!(sent.len(), 1);
        assert_eq!(*sent[0], *s.flattened().unwrap());
        assert_eq!(s.auto, AutoCopy::default());
        assert!(s.copy_back.is_none());
    }
}

#[test]
fn output_pixels_are_shared_only_while_owned_and_for_the_exact_edit() {
    let size = Size { w: 70, h: 60 };
    let mut doc = snip_draw::Document::new(size);
    let mark = |x| snip_draw::Object::Redaction(snip_draw::Redaction { rect: redaction(x) });
    let id = doc.add(mark(2.0));
    let mut shared = SharedOutput::default();
    let pixels = Arc::new(Bitmap::new(size));
    let first = doc.revision();
    shared.remember(first, &pixels);
    assert_eq!(Arc::strong_count(&pixels), 1);
    doc.mark_saved();
    assert!(Arc::ptr_eq(&pixels, &shared.get(doc.revision()).unwrap()));
    assert!(doc.set_crop(Some(rect(1, 2, 60, 53))));
    assert!(shared.get(doc.revision()).is_none());
    assert!(doc.undo());
    assert!(Arc::ptr_eq(&pixels, &shared.get(doc.revision()).unwrap()));
    assert!(doc.replace_again(id, mark(7.0)));
    assert!(shared.get(doc.revision()).is_none());
    shared.remember(doc.revision(), &pixels);
    assert!(doc.replace_again(id, mark(12.0)));
    assert!(shared.get(doc.revision()).is_none());
    drop(pixels);
    assert!(shared.get(shared.revision).is_none());
}

#[test]
fn only_a_plain_editor_picture_can_go_out_without_copying_pixels() {
    let e = auto_copying();
    let mut s = e.state.borrow_mut();
    assert!(Arc::ptr_eq(&s.flattened().unwrap(), &s.picture));

    assert!(s.markup.doc.set_crop(Some(rect(10, 10, 250, 180))));
    let cropped = s.flattened().unwrap();
    assert_eq!(cropped.size, Size { w: 240, h: 170 });
    assert_eq!(cropped.pixel(0, 0), s.picture.pixel(10, 10));
    assert!(s.markup.doc.undo());

    redact_step(&mut s, redaction(20.0));
    s.markup.doc.mark_saved();
    assert_eq!(s.flattened().unwrap().pixel(30, 40), Some([0, 0, 0, 0xff]));
    assert!(s.copy_back.is_some());
    // Undo before the redaction's read-back finishes. Only the original goes out.
    assert!(s.markup.doc.undo());
    s.auto.note(Effect::Changed);
    s.after_message();
    assert!(s.copy_back.is_none());
    let sent = pictures();
    assert_eq!(sent.len(), 1);
    assert!(Arc::ptr_eq(&sent[0], &s.picture));
}

/// Text copied from the editor, or the automatic copy turned off, while a step's picture
/// is still on the graphics card: that picture never comes.
#[test]
fn a_picture_on_its_way_gives_way_to_a_newer_copy_and_to_the_switch() {
    for off in [false, true] {
        let e = auto_copying();
        e.state.borrow_mut().copy_text = |_, answer| answer(CopyEnd::Copied);
        redact_step(&mut e.state.borrow_mut(), redaction(20.0));
        assert!(e.state.borrow().copy_back.is_some());
        if off {
            e.set_auto_copy(false);
        } else {
            e.state.borrow_mut().copy_words("newer");
        }
        let mut s = e.state.borrow_mut();
        poll_until_sent(&mut s);
        assert!(pictures().is_empty(), "off: {off}");
        assert_eq!(s.auto, AutoCopy::default(), "off: {off}");
    }
}

#[test]
fn a_newer_step_replaces_a_copy_still_on_the_graphics_card() {
    let e = auto_copying();
    let mut s = e.state.borrow_mut();
    redact_step(&mut s, redaction(20.0));
    let first = s.flattened().unwrap();
    assert!(s.copy_back.is_some());
    redact_step(&mut s, redaction(120.0));
    poll_until_sent(&mut s);
    let sent = pictures();
    assert_eq!(sent.len(), 1, "the older picture never comes");
    assert_eq!(*sent[0], *s.flattened().unwrap());
    assert_ne!(*sent[0], *first);
    // Nothing more follows: the clipboard's answer lets the next step go.
    for _ in 0..3 {
        s.poll_copy();
    }
    assert!(pictures().is_empty());
}

#[test]
fn auto_copy_recovers_after_device_loss() {
    let e = auto_copying();
    let mut s = e.state.borrow_mut();
    redact_step(&mut s, redaction(20.0));
    assert!(s.copy_back.is_some());
    // Lost: the copy never comes, and the next step copies again.
    s.renderer.simulate_device_lost();
    s.poll_copy();
    assert!(s.copy_back.is_none());
    assert_eq!(s.auto, AutoCopy::default(), "no copy waits for an answer");
    assert!(s.recover());
    redact_step(&mut s, redaction(120.0));
    assert!(s.copy_back.is_some());
}

fn state_of(bar: &Bar, id: ControlId) -> Option<ControlState> {
    bar.controls.iter().find(|c| c.id == id).map(|c| c.state)
}

#[test]
fn annotation_copy_supersedes_older_picture_work_only_on_success() {
    for readback in [false, true] {
        let e = held_auto_copying();
        let point = over(&e, 120.0, 100.0);
        {
            let mut s = e.state.borrow_mut();
            s.copy_text = |_, reply| reply(CopyEnd::Failed);
            redact_step(&mut s, redaction(20.0));
        }
        click(&e, ControlId::AddText);
        click_at(&e, point);
        click(&e, ControlId::Undo);
        assert_eq!(redactions(&e), [redaction(20.0)]);
        assert!(e.state.borrow().markup.editing_label());
        send(&e, WM_CHAR, 65, Point { x: 1, y: 0 });
        click(&e, ControlId::Redo);
        assert!(e.state.borrow().markup.editing_label());
        let ctrl = |key| press_with(&e, VIRTUAL_KEY(key), &[VK_CONTROL], false, false);
        ctrl(0x41);
        ctrl(0x43);
        {
            let mut s = e.state.borrow_mut();
            assert!(s.copy_due, "failed copy must retain the held picture");
            if readback {
                s.fire_held_copy(true);
                assert!(s.copy_back.is_some());
                // Not ready before the text is copied: it would rightly go out first.
                s.hold_read_back = true;
            }
            s.copy_text = record_text;
            s.auto.note(Effect::Changed);
        }
        ctrl(if readback { 0x58 } else { 0x43 });
        assert_eq!(copied(), ["A"]);
        let mut s = e.state.borrow_mut();
        s.hold_read_back = false;
        s.fire_held_copy(true);
        s.poll_copy();
        assert!(!s.copy_due && s.copy_back.is_none() && pictures().is_empty());
        redact_step(&mut s, redaction(70.0));
        assert!(s.copy_due, "the next change must still copy");
    }
}

/// The copy button showing the check on the picker's bar, as the window shows it now.
fn checked(e: &Editor) -> Option<ControlId> {
    e.state.borrow_mut().schedule();
    let marked: Vec<ControlId> = picker_bar(e)
        .controls
        .iter()
        .filter(|c| c.copied)
        .map(|c| c.id)
        .collect();
    assert!(marked.len() <= 1, "{marked:?}");
    marked.first().copied()
}

#[test]
fn a_pick_copies_its_value_and_the_bar_confirms_it_with_the_check() {
    use ControlId::{ColorPick, FormatRgb, HexValue, RgbValue};
    let e = picker_editor(true, PickerCopyFormat::Last);
    click(&e, ColorPick);
    let at = over(&e, 30.5, 250.5);
    click_at(&e, at);
    let first = pattern_colour(30, 250);
    let hex = ColorFormat::Hex.text(first);
    assert_eq!(
        copied(),
        vec![hex.clone()],
        "HEX until one is copied by hand"
    );
    let bar = picker_bar(&e);
    assert_eq!(bar.ink, vec![(HexValue, first)]);
    assert_eq!(state_of(&bar, HexValue), Some(ControlState::Normal));
    assert_eq!(e.flyout(), None);
    // The bar shows what was copied: its value's copy button shows the check,
    // not a toast.
    assert_eq!(checked(&e), Some(HexValue));
    assert_eq!(e.toast(), None);
    // The bar's value copies it again.
    click(&e, HexValue);
    assert_eq!(copied(), vec![hex]);
    assert_eq!(checked(&e), Some(HexValue));
    // RGB from the format menu: the value shown is no longer what was copied.
    click(&e, ControlId::ColorFormat);
    assert!(picker_bar(&e).menu_open());
    click(&e, FormatRgb);
    let bar = picker_bar(&e);
    assert!(!bar.menu_open());
    assert_eq!(state_of(&bar, RgbValue), Some(ControlState::Normal));
    assert_eq!(e.state.borrow().picker_format, ColorFormat::Rgb);
    assert_eq!(checked(&e), None);
    // RGB copied by hand: the next pick copies RGB, and its check shows.
    click(&e, RgbValue);
    assert_eq!(copied(), vec![ColorFormat::Rgb.text(first)]);
    assert_eq!(checked(&e), Some(RgbValue));
    let second = pattern_colour(60, 270);
    click_at(&e, over(&e, 60.5, 270.5));
    assert_eq!(copied(), vec![ColorFormat::Rgb.text(second)]);
    assert_eq!(picker_bar(&e).ink, vec![(RgbValue, second)]);
    assert_eq!(checked(&e), Some(RgbValue));
    assert_eq!(e.toast(), None);
    // With the menu open, a click on the picture only closes it.
    click(&e, ControlId::ColorFormat);
    click_at(&e, over(&e, 40.5, 260.5));
    assert!(!picker_bar(&e).menu_open());
    assert!(copied().is_empty());
    assert_eq!(picker_bar(&e).ink, vec![(RgbValue, second)]);
}

/// "Copy on click" is one setting for every window: the editor's toggle asks Core to
/// remember it (Core then tells the other editors), and a change from elsewhere (the
/// overlay's toggle, the settings) shows on the bar.
#[test]
fn the_copy_on_click_toggle_is_the_overlay_s_setting() {
    let e = picker_editor(true, PickerCopyFormat::Last);
    click(&e, ControlId::ColorPick);
    e.take_requests();
    click(&e, ControlId::CopyOnClick);
    assert_eq!(
        e.take_requests(),
        vec![EditorRequest::PickerCopyOnClick(false)]
    );
    assert_ne!(
        state_of(&picker_bar(&e), ControlId::CopyOnClick),
        Some(ControlState::Checked)
    );
    // Off: a pick only shows.
    click_at(&e, over(&e, 30.5, 250.5));
    assert!(copied().is_empty());
    assert_eq!(e.toast(), None);
    // Turned on elsewhere, in RGB.
    e.set_picker_options(true, PickerCopyFormat::Rgb);
    assert_eq!(
        state_of(&picker_bar(&e), ControlId::CopyOnClick),
        Some(ControlState::Checked)
    );
    click_at(&e, over(&e, 30.5, 250.5));
    assert_eq!(
        copied(),
        vec![ColorFormat::Rgb.text(pattern_colour(30, 250))]
    );
}
