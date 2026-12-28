//! Scan text on the overlay.

use super::*;

/// The same software device as the overlay, without creating a window.
pub(super) fn pointer_fixture() -> (Frozen, snip_geometry::Bitmap) {
    let bounds = rect(0, 0, 96, 64);
    let layout = Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds,
        scale_percent: 100,
        hdr: false,
    }])
    .unwrap();
    let clean = snip_geometry::Bitmap::new(bounds.size());
    let mut dirty = clean.clone();
    dirty.bgra.fill(255);
    let renderer = Renderer::new(Backend::Software).unwrap();
    (
        Frozen::from_pictures(&renderer.device(), &layout, &[dirty]).unwrap(),
        clean,
    )
}

fn scan_pixels(scan: &mut Scan, frozen: &Frozen) -> snip_geometry::Bitmap {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(p) = scan.poll_read(Some(frozen)).unwrap() {
            return p.bitmap;
        }
        assert!(
            Instant::now() < until,
            "the scan did not deliver any pixels"
        );
        std::thread::yield_now();
    }
}

fn check_fallback_scan(scan: &mut Scan, frozen: &Frozen) {
    let mut text = TextActions::with_submit(true, keep_job);
    text.start(scan_pixels(scan, frozen), &TextSink::new(|_| {}))
        .unwrap();
    let jobs = take_jobs();
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].qr);
    assert_eq!(jobs[0].picture.pixel(0, 0), Some([255; 4]));
}

#[test]
fn clean_scan_starts_immediately_on_a_game_frame_with_no_clean_job() {
    let (mut frozen, _) = pointer_fixture();
    frozen.keep_immediate_pointer(0);
    assert!(frozen.notes()[0].pointer_in_picture());
    assert_eq!(frozen.notes()[0].clean(), CleanPicture::NotNeeded);
    let mut scan = Scan::default();
    scan.begin_read(&frozen, Region::Rect(rect(12, 4, 33, 24)), None)
        .unwrap();
    assert!(matches!(
        scan.reading,
        Some(super::super::scan::ScanRead::Staged(_))
    ));
    check_fallback_scan(&mut scan, &frozen);
}

#[test]
fn clean_scan_and_edges_use_the_initial_picture_when_the_worker_fails() {
    let (mut frozen, _) = pointer_fixture();
    frozen.clean_later(0, None, Duration::ZERO).unwrap();
    let bounds = frozen.layout().virtual_bounds();
    let mut scan = Scan::default();
    let mut magnetic = MagneticState::default();
    scan.begin_read(&frozen, Region::Rect(bounds), None)
        .unwrap();
    assert!(scan.poll_read(Some(&frozen)).unwrap().is_none());
    magnetic.start_pixels(&frozen, bounds);
    magnetic.poll_pixels(true);
    assert!(magnetic.ready_luma().is_none());

    frozen.settle();
    assert_eq!(frozen.notes()[0].clean(), CleanPicture::NotDelivered);
    check_fallback_scan(&mut scan, &frozen);
    magnetic.start_pixels(&frozen, bounds);
    magnetic.poll_pixels(true);
    assert!(
        magnetic
            .ready_luma()
            .unwrap()
            .luma
            .iter()
            .all(|l| *l == snip_geometry::luma_bgra([255; 4]))
    );
}

#[test]
fn clean_scan_magnifier_previews_the_first_frame_then_refreshes_before_a_pick() {
    let (mut frozen, clean) = pointer_fixture();
    frozen.clean_when_waited_for(0, clean).unwrap();
    let layout = frozen.layout().clone();
    let format = ColorFormat::Hex;
    let bar = snip_render::color_picker_bar(&layout.monitors()[0], [0; 4], format, false);
    let blank = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 4);
    let point = at(39, 31);
    let mut picker = Picker::by_key(
        &frozen,
        &layout,
        bar,
        blank,
        format,
        Some(point),
        false,
        Duration::ZERO,
    );
    // No frozen source for follow: only the key's very first read can provide the pixels.
    assert_eq!(picker.readbacks_started(), (true, false));
    assert!(picker.follow(Some(point), &layout, None));
    assert_eq!(picker.live(), Some([255; 4]));
    assert!(picker.view(Instant::now()).is_some());
    assert!(frozen.clean_pending_in(Rect::from_points(point, point)));
    assert!(!picker.presented(&frozen, &layout));
    assert_eq!(picker.readbacks_started(), (true, false));

    frozen.settle();
    picker.reread(&frozen, &layout, Some(point));
    assert_eq!(picker.live(), Some([0, 0, 0, 255]));
    assert_eq!(picker.fix(point, Some(&frozen), &layout), Some(true));
    assert_eq!(picker.color, [0, 0, 0, 255]);
}

#[test]
fn clean_scan_waits_for_the_worker_and_can_be_cancelled_before_it_answers() {
    for cancel in [true, false] {
        let (mut frozen, clean) = pointer_fixture();
        frozen.clean_when_waited_for(0, clean).unwrap();
        let region = Region::Rect(rect(12, 4, 33, 24));
        let mut scan = Scan::default();
        scan.begin_read(&frozen, region.clone(), None).unwrap();
        let early = scan.poll_read(Some(&frozen)).unwrap();
        if cancel {
            scan = scan.cleared();
        }
        assert_eq!(frozen.settle(), [MonitorId(1)]);
        assert!(!invalidate_analysis(
            &mut MagneticState::default(),
            &mut scan,
            &mut TextActions::with_submit(true, keep_job),
            frozen.layout().virtual_bounds(),
        ));
        if cancel {
            assert!(scan.poll_read(Some(&frozen)).unwrap().is_none());
            assert!(scan.region.is_none());
            continue;
        }
        assert!(
            early.is_none(),
            "started recognition before the clean pixels arrived"
        );
        assert_eq!(scan.region, Some(region));
        assert_eq!(
            scan_pixels(&mut scan, &frozen).pixel(0, 0),
            Some([0, 0, 0, 255])
        );
    }
}

#[test]
fn clean_scan_replacement_discards_only_overlapping_recognition_and_late_words() {
    let region = rect(12, 4, 33, 24);
    let mut scan = Scan {
        region: Some(Region::Rect(region)),
        ..Scan::default()
    };
    let mut text = TextActions::with_submit(true, keep_job);
    let token = text
        .start(
            snip_geometry::Bitmap::new(region.size()),
            &TextSink::new(|_| {}),
        )
        .unwrap();
    assert!(take_jobs()[0].qr);
    let mut magnetic = MagneticState::default();
    assert!(!invalidate_analysis(
        &mut magnetic,
        &mut scan,
        &mut text,
        rect(40, 4, 50, 20)
    ));
    assert_eq!(text.state(), &TextState::Running { token });
    assert!(invalidate_analysis(
        &mut magnetic,
        &mut scan,
        &mut text,
        rect(30, 8, 41, 12)
    ));
    text.finish(snip_ocr::Done {
        token,
        text: Ok(hello_world()),
        qr: Vec::new(),
    });
    assert_eq!(text.state(), &TextState::Off);
    assert!(!text.late_codes(snip_ocr::Done {
        token,
        text: Ok(hello_world()),
        qr: vec![snip_ocr::QrHit {
            text: "late".into(),
            rect: region
        }],
    }));
    assert!(scan.region.is_none() && !scan.words && scan.chips.is_empty());
}

#[test]
fn clean_scan_does_not_keep_pixels_outside_the_cursor_before_a_whole_replacement() {
    let (mut frozen, clean) = pointer_fixture();
    frozen.clean_when_waited_for(0, clean).unwrap();
    let mut scan = Scan::default();
    scan.begin_read(&frozen, Region::Rect(rect(80, 46, 90, 58)), None)
        .unwrap();
    assert!(scan.poll_read(Some(&frozen)).unwrap().is_none());
    frozen.settle();
    assert_eq!(
        scan_pixels(&mut scan, &frozen).pixel(0, 0),
        Some([0, 0, 0, 255])
    );
}

#[test]
fn clean_scan_edges_cannot_lock_onto_an_early_cursor() {
    let (mut frozen, clean) = pointer_fixture();
    let bounds = frozen.layout().virtual_bounds();
    frozen.clean_when_waited_for(0, clean).unwrap();
    let mut magnetic = MagneticState::default();
    magnetic.start_pixels(&frozen, bounds);
    magnetic.poll_pixels(true);
    assert!(magnetic.ready_luma().is_none());
    frozen.settle();
    magnetic.start_pixels(&frozen, bounds);
    magnetic.poll_pixels(true);
    assert!(magnetic.ready_luma().unwrap().luma.iter().all(|l| *l == 0));
}

#[test]
fn clean_scan_picker_uses_the_shown_frame_when_a_patch_is_rejected() {
    let (mut frozen, changed) = pointer_fixture();
    frozen
        .clean_later_over(0, changed, None, rect(32, 24, 48, 40))
        .unwrap();
    let layout = &frozen.layout().clone();
    let format = ColorFormat::Hex;
    let bar = snip_render::color_picker_bar(&layout.monitors()[0], [0; 4], format, false);
    let blank = Selection::new(Mode::Rectangle, layout.clone(), Vec::new(), 4);
    let mut picker = Picker::new(&frozen, layout, bar, blank, format);
    // The first picture is available both beside and over the pointer.
    assert!(frozen.clean_pending_in(Rect::from_points(at(48, 31), at(48, 31))));
    picker.follow(Some(at(48, 31)), layout, Some(&frozen));
    assert_eq!(picker.live(), Some([255; 4]));
    picker.follow(Some(at(39, 31)), layout, Some(&frozen));
    assert_eq!(picker.live(), Some([255; 4]));
    assert!(frozen.clean_pending());
    frozen.settle();
    assert_eq!(frozen.notes()[0].clean(), CleanPicture::NotDelivered);
    assert_eq!(picker.fix(at(39, 31), Some(&frozen), layout), Some(true));
    assert!(picker.value().is_some());
    assert_eq!(picker.fix(at(72, 43), Some(&frozen), layout), Some(false));
    assert_eq!(picker.color, [255; 4]);
}

fn text_state(overlay: &Overlay) -> crate::text_actions::TextState {
    overlay.state.borrow().text.state().clone()
}

fn button_state(overlay: &Overlay, id: ControlId) -> Option<ControlState> {
    let state = overlay.state.borrow();
    let bar = state.session.as_ref()?.markup.shown_toolbar()?;
    bar.controls.iter().find(|c| c.id == id).map(|c| c.state)
}

#[test]
fn ctrl_c_with_words_selected_copies_their_text_and_the_overlay_stays() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    assert!(scan_text_on(&overlay));
    // The selection's pixels, top-left at 200,200.
    assert_eq!(job.picture.size, Size { w: 601, h: 401 });
    answer(&mut overlay, &job, hello_world());
    settle_frames(&mut overlay);
    // A press and release on "Hello" selects it.
    overlay.state.borrow_mut().on_down(at(215, 220));
    overlay.state.borrow_mut().on_up(at(220, 220));
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    assert!(overlay.is_open());
    assert!(overlay.take_result().is_none());
    // The tests' clipboard ([`record_copy`]): the real one is never touched.
    assert_eq!(copied_on_click(), vec!["Hello".to_owned()]);
    assert_eq!(toast_says(&overlay), Some(as_toast("Text copied")));
    // A drag from "Hello" to "world" selects both.
    pointer_drag(&overlay, at(215, 220), at(290, 222));
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    assert_eq!(copied_on_click(), vec!["Hello world".to_owned()]);
    // Ctrl+A selects them all; Copy selected text does as Ctrl+C.
    overlay.state.borrow_mut().on_down(at(215, 220));
    overlay.state.borrow_mut().on_up(at(215, 220));
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'A'), CTRL));
    click_button(&mut overlay, ControlId::CopySelectedText);
    assert_eq!(copied_on_click(), vec!["Hello world".to_owned()]);
    click_button(&mut overlay, ControlId::CopyAllText);
    assert_eq!(copied_on_click(), vec!["Hello world".to_owned()]);
    assert!(overlay.is_open());
    settle_frames(&mut overlay);
}

#[test]
fn ctrl_c_without_words_selected_still_copies_the_capture() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    assert_eq!(
        copied(&mut overlay),
        Some(Region::Rect(rect(200, 200, 801, 601)))
    );
    assert!(copied_on_click().is_empty());
    // Closing drops the words.
    assert_eq!(text_state(&overlay), crate::text_actions::TextState::Off);
    settle_frames(&mut overlay);
}

#[test]
fn once_a_drawing_tool_is_picked_ctrl_c_copies_the_capture_despite_selected_words() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'A'), CTRL));
    click_button(&mut overlay, ControlId::Pen);
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    assert!(copied(&mut overlay).is_some());
    assert!(copied_on_click().is_empty());
    settle_frames(&mut overlay);
}

/// A large scan's pixels are copied out on the copy thread, which wakes the loop once it
/// is done (the recogniser then gets them on that turn, not at the next frame's). A small
/// one is copied on this thread as it is taken: nothing to wake for.
#[test]
fn a_large_scan_s_copy_wakes_the_loop_once_it_is_done() {
    // 1.8 MB of pixels, and 0.24 MB: the copy thread takes those of 1 MiB and more.
    for (corner, size, wakes) in [
        (at(1000, 600), Size { w: 901, h: 501 }, true),
        (at(400, 300), Size { w: 301, h: 201 }, false),
    ] {
        let mut overlay = overlay_with_text(Mode::Rectangle, &[at(100, 100), corner]);
        let (wake, ready) = std::sync::mpsc::channel();
        overlay.state.borrow_mut().scan_wake = Some(Arc::new(move || {
            let _ = wake.send(());
        }));
        let job = scan(&mut overlay);
        assert_eq!(job.picture.size, size);
        if wakes {
            ready
                .recv_timeout(Duration::from_secs(2))
                .expect("the copy never woke the loop");
        }
        assert!(ready.try_recv().is_err(), "unexpected wake for {size:?}");
        settle_frames(&mut overlay);
    }
}

#[test]
fn a_resize_of_the_selection_cancels_a_running_scan_and_its_late_result_is_dropped() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    assert_eq!(
        text_state(&overlay),
        crate::text_actions::TextState::Running { token: job.token }
    );
    assert_eq!(
        button_state(&overlay, ControlId::ScanText),
        Some(ControlState::Pressed)
    );
    // The bottom-right corner drags the selection bigger.
    pointer_drag(&overlay, at(800, 600), at(900, 650));
    assert_eq!(text_state(&overlay), crate::text_actions::TextState::Off);
    // Scan text mode ends with the words it was for.
    assert!(!scan_text_on(&overlay));
    assert_eq!(
        button_state(&overlay, ControlId::ScanText),
        Some(ControlState::Normal)
    );
    answer(&mut overlay, &job, hello_world());
    assert_eq!(text_state(&overlay), crate::text_actions::TextState::Off);
    // A new scan reads the selection as it is now; the old result still counts for
    // nothing.
    let again = scan(&mut overlay);
    assert_ne!(again.token, job.token);
    assert_eq!(again.picture.size, Size { w: 701, h: 451 });
    answer(&mut overlay, &job, hello_world());
    assert_eq!(
        text_state(&overlay),
        crate::text_actions::TextState::Running { token: again.token }
    );
    settle_frames(&mut overlay);
}

#[test]
fn a_freeform_scan_reads_white_outside_the_shape_and_drops_words_outside_it() {
    fn recognise(job: snip_ocr::Job, deliver: snip_ocr::Deliver) -> bool {
        let token = job.token;
        // The overlay hands off the original mask. Only the worker sees white paper.
        assert_eq!(job.picture.pixel(0, 0).unwrap()[3], 0);
        assert_eq!(job.part().unwrap().pixel(0, 0), Some([0xff; 4]));
        TEXT_JOBS.with(|jobs| jobs.borrow_mut().push(job));
        // At y=240.5 the edge is at x=110.04, between centres 109.5 and 110.5.
        let words = words_at(&[
            ("inside", 150.0, 150.0),
            ("outside", -20.0, 270.0),
            ("out", -15.1, 140.0),
            ("in", -15.0, 140.0),
        ]);
        deliver(snip_ocr::Done {
            token,
            text: Ok(words),
            qr: Vec::new(),
        });
        true
    }

    let shape = [at(100, 100), at(400, 90), at(450, 350), at(120, 380)];
    let mut overlay = overlay_with_text(Mode::Freeform, &shape);
    let (send, received) = std::sync::mpsc::channel();
    {
        let mut state = overlay.state.borrow_mut();
        state.text = TextActions::with_submit(true, recognise);
        state.text_sink = Some(TextSink::new(move |done| send.send(done).unwrap()));
    }
    let job = scan(&mut overlay);
    // The shape's bounds, from 100,90.
    let bounds = {
        let state = overlay.state.borrow();
        region_bounds(state.session.as_ref().unwrap().selection.region().unwrap())
    };
    assert_eq!((bounds.left, bounds.top), (100, 90));
    assert_eq!(job.picture.size, bounds.size());
    assert_eq!(job.picture.pixel(150, 150), Some([0x80, 0x80, 0x80, 0xff]));
    // The result sent back to Core already excludes both outside centres.
    let done = received.try_recv().unwrap();
    assert_eq!(done.text.as_ref().unwrap().lines[0].words.len(), 2);
    overlay.text_done(done);
    let all = overlay.state.borrow().text.copy_all(&[]);
    assert_eq!(all.as_deref(), Some("inside in"));
    settle_frames(&mut overlay);
}

#[test]
fn a_drawing_tool_picked_in_scan_text_mode_ends_it_and_keeps_the_words() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    assert_eq!(
        button_state(&overlay, ControlId::Pen),
        Some(ControlState::Normal)
    );
    click_button(&mut overlay, ControlId::Pen);
    assert!(!scan_text_on(&overlay));
    assert_eq!(tool_of(&overlay), snip_draw::Tool::Pen);
    assert_eq!(button_state(&overlay, ControlId::CopyAllText), None);
    let all = overlay.state.borrow().text.copy_all(&[]);
    assert_eq!(all.as_deref(), Some("Hello world"));
    // Back in Scan text mode the words are there at once: no new scan.
    click_button(&mut overlay, ControlId::ScanText);
    assert!(scan_text_on(&overlay));
    for _ in 0..5 {
        overlay.poll_text();
        turn(&mut overlay);
    }
    assert!(take_jobs().is_empty());
    click_button(&mut overlay, ControlId::CopyAllText);
    assert_eq!(copied_on_click(), vec!["Hello world".to_owned()]);
    settle_frames(&mut overlay);
}

// Ctrl+C and Scan text.

/// Ctrl+C on the overlay: what it copied as a capture, and as text.
fn ctrl_c(overlay: &mut Overlay) -> (Option<Region>, Vec<String>) {
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    (copied(overlay), copied_on_click())
}

#[test]
fn ctrl_c_after_redact_text_copies_the_capture() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    // A right-click on "world" selects it; Redact text covers it.
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    click_menu(&mut overlay, snip_render::TextMenuItem::RedactText);
    assert_eq!(redactions_of(&overlay).len(), 1);
    let (capture, text) = ctrl_c(&mut overlay);
    assert_eq!(capture, Some(Region::Rect(rect(200, 200, 801, 601))));
    assert!(text.is_empty(), "{text:?}");
    settle_frames(&mut overlay);
}

#[test]
fn ctrl_c_after_quick_redact_copies_the_capture() {
    // At once, with every word selected; and when the scan it waited for lands.
    for waits in [false, true] {
        let mut overlay = overlay_with_a_rectangle();
        let job = scan(&mut overlay);
        if waits {
            click_button(&mut overlay, ControlId::QuickRedact);
            answer(&mut overlay, &job, mail_words());
        } else {
            answer(&mut overlay, &job, mail_words());
            assert!(overlay.state.borrow_mut().on_key(u16::from(b'A'), CTRL));
            click_button(&mut overlay, ControlId::QuickRedact);
        }
        assert_eq!(redactions_of(&overlay).len(), 1, "waits {waits}");
        let (capture, text) = ctrl_c(&mut overlay);
        assert!(capture.is_some(), "waits {waits}");
        assert!(text.is_empty(), "waits {waits}: {text:?}");
        settle_frames(&mut overlay);
    }
}

#[test]
fn every_text_copy_says_text_copied() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    let says = |overlay: &mut Overlay, what: &str| {
        assert_eq!(copied_on_click().len(), 1, "{what}");
        assert_eq!(toast_says(overlay), Some(as_toast("Text copied")), "{what}");
        overlay.state.borrow_mut().session.as_mut().unwrap().toast = None;
    };
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'A'), CTRL));
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    says(&mut overlay, "Ctrl+C");
    click_button(&mut overlay, ControlId::CopySelectedText);
    says(&mut overlay, "Copy selected text");
    click_button(&mut overlay, ControlId::CopyAllText);
    says(&mut overlay, "Copy all text");
    overlay.state.borrow_mut().on_right_down(at(285, 220));
    click_menu(&mut overlay, snip_render::TextMenuItem::CopyText);
    says(&mut overlay, "Copy text");
    settle_frames(&mut overlay);
}

#[test]
fn a_scan_with_words_says_how_to_select_them_but_not_one_quick_redact_started() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    assert_eq!(toast_says(&overlay), Some(as_toast(DRAG_TO_SELECT)));
    overlay.cancel(CloseReason::DisplayChanged);
    settle_frames(&mut overlay);
    // Quick redact with no scan yet (Scan text mode with none run): its own message.
    let mut overlay = overlay_with_a_rectangle();
    {
        let mut state = overlay.state.borrow_mut();
        state.session.as_mut().unwrap().markup.set_scan_text(true);
    }
    click_button(&mut overlay, ControlId::QuickRedact);
    let job = wait_for_job(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    assert_eq!(toast_says(&overlay), Some(as_toast(NOTHING_TO_REDACT)));
    settle_frames(&mut overlay);
}

#[test]
fn scan_text_clicked_again_turns_the_mode_off_and_a_third_click_shows_the_words_again() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'A'), CTRL));
    click_button(&mut overlay, ControlId::ScanText);
    assert!(!scan_text_on(&overlay));
    assert_eq!(
        button_state(&overlay, ControlId::ScanText),
        Some(ControlState::Normal)
    );
    assert_eq!(button_state(&overlay, ControlId::CopyAllText), None);
    // The words are kept, unselected: Ctrl+C now would copy the capture.
    assert!(matches!(
        text_state(&overlay),
        crate::text_actions::TextState::Ready { .. }
    ));
    click_button(&mut overlay, ControlId::ScanText);
    assert!(scan_text_on(&overlay));
    for _ in 0..5 {
        overlay.poll_text();
        turn(&mut overlay);
    }
    // One scan in all: the stand-in recogniser got no second job.
    assert!(take_jobs().is_empty());
    click_button(&mut overlay, ControlId::CopyAllText);
    assert_eq!(copied_on_click(), vec!["Hello world".to_owned()]);
    let (capture, text) = ctrl_c(&mut overlay);
    assert!(capture.is_some());
    assert!(text.is_empty(), "{text:?}");
    settle_frames(&mut overlay);
}

fn words_kept(overlay: &Overlay) -> bool {
    matches!(
        text_state(overlay),
        crate::text_actions::TextState::Ready { text, .. } if !text.is_empty()
    )
}

#[test]
fn after_a_scan_with_words_a_press_outside_is_held_back_and_the_words_stay() {
    // The scan counts as work, as a drawing does.
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().hide_hint();
    let region = drawing_state(&overlay).0;
    // A drag that would have started a new selection.
    pointer_drag(&overlay, at(1000, 650), at(1200, 700));
    assert!(flashing(&overlay));
    assert_eq!(
        hint_text(&overlay).as_deref(),
        Some("Right-click to start over")
    );
    assert_eq!(drawing_state(&overlay).0, region);
    assert!(words_kept(&overlay));
    assert!(scan_text_on(&overlay));
    settle_frames(&mut overlay);
}

#[test]
fn after_a_scan_with_words_it_takes_two_right_clicks_to_start_over_and_ctrl_z_undoes_it() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().hide_hint();
    let region = drawing_state(&overlay).0;
    overlay.state.borrow_mut().on_right_down(at(1000, 650));
    assert_eq!(
        hint_text(&overlay).as_deref(),
        Some("Right-click again to start over")
    );
    assert_eq!(drawing_state(&overlay).0, region);
    assert!(words_kept(&overlay));
    // The second one starts over: the words go with the selection.
    overlay.state.borrow_mut().on_right_down(at(1000, 650));
    assert_eq!(drawing_state(&overlay).0, None);
    assert_eq!(text_state(&overlay), crate::text_actions::TextState::Off);
    // Ctrl+Z right after brings back the selection, its words and Scan text mode.
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'Z'), CTRL));
    assert_eq!(drawing_state(&overlay).0, region);
    assert!(words_kept(&overlay));
    assert!(scan_text_on(&overlay));
    // The words still select and copy.
    overlay.state.borrow_mut().on_down(at(215, 220));
    overlay.state.borrow_mut().on_up(at(220, 220));
    assert!(overlay.state.borrow_mut().on_key(u16::from(b'C'), CTRL));
    assert_eq!(copied_on_click(), vec!["Hello".to_owned()]);
    settle_frames(&mut overlay);
}

#[test]
fn a_scan_that_found_no_words_holds_nothing_back() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, words_at(&[]));
    settle_frames(&mut overlay);
    overlay.state.borrow_mut().hide_hint();
    overlay.state.borrow_mut().on_right_down(at(1000, 650));
    assert_eq!(drawing_state(&overlay).0, None);
    settle_frames(&mut overlay);
}

#[test]
fn a_scan_that_finds_nothing_shows_the_shared_toast_beyond_the_toolbar_away_from_the_selection() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, snip_text::Recognised::default());
    // The toast, a note, not a hint beside the pointer.
    assert_eq!(
        toast_says(&overlay),
        Some(as_toast(snip_text::NO_TEXT_OR_QR))
    );
    assert_eq!(toast_kind(&overlay), Some(snip_render::ToastKind::Note));
    assert_eq!(hint_text(&overlay), None);
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    let now = Instant::now();
    let toast = super::super::extractor::session_toast(s, &state.layout, now).unwrap();
    let toolbar = s.markup.shown_toolbar().unwrap().rect;
    assert_eq!(toast.anchor.bar, toolbar);
    let selection = super::super::region_bounds(s.selection.region().unwrap());
    let away = if toolbar.top >= selection.bottom {
        snip_render::ToastSide::Below
    } else {
        snip_render::ToastSide::Above
    };
    assert_eq!(toast.anchor.side, away);
}

#[test]
fn a_new_message_replaces_the_toast_showing_and_never_stacks() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, snip_text::Recognised::default());
    let first = overlay
        .state
        .borrow()
        .session
        .as_ref()
        .unwrap()
        .toast
        .clone()
        .unwrap();
    assert_eq!(first.kind, snip_render::ToastKind::Note);
    // Quick redact with no words: the next message takes its place, its own kind and time.
    overlay.state.borrow_mut().quick_redact();
    let state = overlay.state.borrow();
    let now = state.session.as_ref().unwrap().toast.clone().unwrap();
    assert_eq!(now.text, as_toast(snip_text::NOTHING_TO_REDACT));
    assert_eq!(now.kind, snip_render::ToastKind::Note);
    assert!(now.since >= first.since);
    drop(state);
    overlay
        .state
        .borrow_mut()
        .show_note(snip_render::ToastKind::Done, "Text copied".into());
    let state = overlay.state.borrow();
    let s = state.session.as_ref().unwrap();
    let t = s.toast.as_ref().unwrap();
    assert_eq!(
        (t.kind, &*t.text),
        (snip_render::ToastKind::Done, "Text copied")
    );
    assert!(t.since > first.since);
}

#[test]
fn hovering_a_recognised_word_sets_hover_state_and_ibeam_cursor() {
    let mut overlay = overlay_with_a_rectangle();
    let job = scan(&mut overlay);
    answer(&mut overlay, &job, hello_world());
    settle_frames(&mut overlay);

    // Selection is at (200, 200)..(801, 601); "Hello" is at local (10..50, 10..30) -> (210..250, 210..230).
    let on_hello = at(225, 220);
    overlay.state.borrow_mut().on_move(on_hello, false);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(
            s.scan.shared.hovered,
            Some(snip_text::WordIndex { line: 0, word: 0 })
        );
        assert_eq!(state.shape_at(Some(on_hello)), Some(Shape::IBeam));
    }

    // Moving to empty space inside the selection clears hover and leaves the I-beam.
    let empty_inside = at(500, 450);
    overlay.state.borrow_mut().on_move(empty_inside, false);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.scan.shared.hovered, None);
        assert_eq!(state.shape_at(Some(empty_inside)), Some(Shape::Arrow));
    }

    // Starting a text drag clears hover and holds the I-beam while dragging.
    overlay.state.borrow_mut().on_down(on_hello);
    overlay.state.borrow_mut().on_move(empty_inside, true);
    {
        let state = overlay.state.borrow();
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.scan.shared.hovered, None);
        assert_eq!(state.shape_at(Some(empty_inside)), Some(Shape::IBeam));
    }
    overlay.state.borrow_mut().on_up(empty_inside);
}
