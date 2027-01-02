use super::*;

#[test]
fn a_save_is_written_off_the_window_s_thread_and_its_answer_marks_it_saved() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-bg-save-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("picture.png");
    let e = plain_editor(Some(file.clone()), false);
    e.mark_modified_for_tests();
    // Held before it encodes: the call has returned with nothing written yet.
    let (release, gate) = std::sync::mpsc::channel();
    e.state.borrow_mut().save_gate = Some(gate);
    assert!(e.state.borrow_mut().save_over_file(Saving::Background));
    assert!(!file.exists() && e.toast().is_none() && e.is_modified());
    let session_may_end = crate::app::finish_saves_for_session_end;
    assert!(!session_may_end(Duration::ZERO), "a sign-out waits for it");
    release.send(()).unwrap();
    assert!(session_may_end(Duration::from_secs(10)) && file.exists());
    e.state.borrow_mut().read_answers(true);
    assert_eq!(e.toast().as_deref(), Some("File saved"));
    assert!(!e.is_modified(), "marked saved");
    let background = std::fs::read(&file).unwrap();
    // The same bytes as a save that waits.
    let waited = dir.join("waited.png");
    {
        let mut s = e.state.borrow_mut();
        assert!(s.save_to(waited.clone(), ImageFormat::Png, Saving::Wait));
    }
    assert_eq!(std::fs::read(&waited).unwrap(), background);
    assert_eq!(e.title(), window_title(Some(&waited)));
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_during_save_moves_the_clean_point_to_the_drawing_written() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-save-undo-{}", std::process::id()));
    for save_as in [false, true] {
        let e = plain_editor(Some(dir.join("first.png")), false);
        e.mark_modified_for_tests();
        let (release, gate) = std::sync::mpsc::channel();
        {
            let mut s = e.state.borrow_mut();
            assert!(s.save_over_file(Saving::Wait));
            assert!(s.markup.doc.clear());
            s.save_gate = Some(gate);
            let to = dir.join(if save_as { "second.png" } else { "first.png" });
            assert!(s.save_to(to, ImageFormat::Png, Saving::Background));
            assert!(s.markup.doc.undo());
        }
        let pending = e.is_modified();
        release.send(()).unwrap();
        assert!(e.state.borrow_mut().finish_saves());
        assert!(e.is_modified(), "the file no longer contains the redaction");
        assert!(
            pending,
            "Quit must consult the editor before the answer too"
        );
        assert!(e.state.borrow_mut().markup.doc.redo());
        assert!(!e.is_modified(), "the removal is what was written");
        assert!(e.state.borrow_mut().markup.doc.undo());
        e.state.borrow_mut().close_asked(false);
        assert!(e.is_open() && e.asking());
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn two_editors_keep_the_newer_save_even_with_different_path_case() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-save-two-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Picture.png");
    for how in [Saving::Wait, Saving::Background] {
        std::fs::write(&path, b"before").unwrap();
        let a = plain_editor(None, false);
        let b = plain_editor(Some(dir.join("PICTURE.PNG")), false);
        b.mark_modified_for_tests();
        let (release, gate) = std::sync::mpsc::channel();
        a.state.borrow_mut().save_gate = Some(gate);
        assert!(
            a.state
                .borrow_mut()
                .save_to(path.clone(), ImageFormat::Png, Saving::Background)
        );
        assert!(b.state.borrow_mut().save_over_file(how));
        assert!(b.state.borrow_mut().finish_saves());
        let masked = std::fs::read(&path).unwrap();
        release.send(()).unwrap();
        let first = a.state.borrow_mut().finish_saves();
        assert!(
            std::fs::read(&path).unwrap() == masked,
            "an older save landed last"
        );
        assert!(!first && toast_kind(&a) == Some(ToastKind::Problem));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Save pressed while a Save as is still being written goes to the file chosen there,
/// without waiting, and never to the one open before, also when the new one cannot be
/// written.
#[test]
fn save_during_a_save_as_goes_to_the_new_file() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-save-as-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let original = dir.join("original.png");
    // A file where the second case's folder would be: nothing can be written there.
    std::fs::write(dir.join("blocked"), b"in the way").unwrap();
    for (to, works) in [("copy.png", true), ("blocked/copy.png", false)] {
        std::fs::write(&original, b"the original").unwrap();
        let to = dir.join(to);
        let e = plain_editor(Some(original.clone()), false);
        e.mark_modified_for_tests();
        let (release, gate) = std::sync::mpsc::channel();
        e.state.borrow_mut().save_gate = Some(gate);
        {
            let mut s = e.state.borrow_mut();
            assert!(s.save_to(to.clone(), ImageFormat::Png, Saving::Background));
            // Returns with the first save still held: nothing waits for it.
            assert!(s.save_over_file(Saving::Background));
        }
        release.send(()).unwrap();
        assert_eq!(e.state.borrow_mut().finish_saves(), works);
        assert_eq!(to.exists(), works);
        assert_eq!(std::fs::read(&original).unwrap(), b"the original");
        let open = if works { &to } else { &original };
        assert_eq!(e.title(), window_title(Some(open)));
        assert_eq!(e.is_modified(), !works);
        // With every answer read, Save is over the open file again.
        assert!(e.state.borrow().saving_to.is_none());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Closing right after Save hides the window at once, with no question about edits
/// already on their way to the file, and closes it once the file is written. A save that
/// fails, or ends without an answer, brings it back. Quitting waits for the file, and so
/// does an editor dropped as Core ends.
#[test]
fn closing_right_after_a_save_hides_the_window_until_the_file_is_written() {
    thread_local! {
        static SHOWN: std::cell::RefCell<Vec<SHOW_WINDOW_CMD>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-save-close-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // A nonblocking close must leave the save held. A blocking
    // close and Drop have to join it, which releases the worker.
    let saving = |file: &Path| {
        let e = plain_editor(Some(file.to_path_buf()), false);
        e.mark_modified_for_tests();
        // Only a deadlock guard. No test depends on when it fires.
        let (release, held) = std::sync::mpsc::channel();
        let (open, gate) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = held.recv_timeout(Duration::from_secs(5));
            let _ = open.send(());
        });
        let mut s = e.state.borrow_mut();
        s.save_gate = Some(gate);
        s.release_at_join = Some(release);
        assert!(s.save_over_file(Saving::Background));
        s.fg_hooks.show_window = |_, how| SHOWN.with_borrow_mut(|l| l.push(how));
        s.fg_hooks.full_screen_app = || None;
        drop(s);
        e
    };
    let release = |e: &Editor| {
        let held = e.state.borrow_mut().release_at_join.take().unwrap();
        held.send(()).unwrap();
    };
    let close = |e: &Editor| {
        // As a shown window for the calls that hide it; the window itself stays hidden.
        e.state.borrow_mut().show = true;
        e.state.borrow_mut().close_asked(false);
        e.state.borrow_mut().show = false;
    };
    let answered = |e: &Editor| {
        let running = e.state.borrow_mut().save_running.take();
        running.unwrap().join().unwrap();
        e.state.borrow_mut().show = true;
        e.state.borrow_mut().read_answers(true);
        if e.is_open() {
            e.state.borrow_mut().show = false;
        }
    };
    let shown = || SHOWN.with_borrow_mut(std::mem::take);

    let closed = dir.join("closed.png");
    let e = saving(&closed);
    close(&e);
    assert!(!closed.exists(), "nothing waited for the file");
    assert_eq!(shown(), [SW_HIDE]);
    assert!(
        e.is_open() && !e.asking() && e.is_modified(),
        "not let go yet"
    );
    send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
    send(&e, WM_TIMER, CLOSING_TIMER, Point { x: 0, y: 0 });
    assert!(e.is_open(), "still being written");
    assert!(e.state.borrow().release_at_join.is_some());
    release(&e);
    answered(&e);
    assert!(!e.is_open() && closed.exists());
    assert_eq!(shown(), []);

    // A file where the folder should be: the save fails.
    let e = saving(&closed.join("never.png"));
    close(&e);
    release(&e);
    answered(&e);
    assert_eq!(shown(), [SW_HIDE, SW_SHOW], "back");
    assert!(e.is_open() && !e.asking() && e.is_modified());
    assert_eq!(
        e.toast().as_deref(),
        Some("Couldn\u{2019}t save that image")
    );
    drop(e);

    // The save's thread is gone and never answered: the window asks again.
    let e = saving(&dir.join("unanswered.png"));
    close(&e);
    release(&e);
    let running = e.state.borrow_mut().save_running.take();
    running.unwrap().join().unwrap();
    e.state.borrow().answers.saves.lock().unwrap().clear();
    e.state
        .borrow()
        .answers
        .pending
        .store(false, Ordering::Release);
    send(&e, WM_TIMER, CLOSING_TIMER, Point { x: 0, y: 0 });
    assert!(e.is_open() && e.asking() && e.is_modified());
    drop(e);

    // Quitting asks each editor to close: this one waits for its file.
    let quit = dir.join("quit.png");
    let e = saving(&quit);
    close(&e);
    assert!(e.ask_close() && quit.exists());
    assert!(e.state.borrow().release_at_join.is_none());
    // Changed after the save took it: asked about once the file is written.
    let e = saving(&quit);
    e.mark_modified_for_tests();
    close(&e);
    assert!(e.is_open() && e.asking());
    assert!(e.state.borrow().release_at_join.is_none());
    drop(e);
    for hidden in [false, true] {
        let dropped = dir.join(format!("dropped-{hidden}.png"));
        let e = saving(&dropped);
        if hidden {
            close(&e);
        }
        drop(e);
        assert!(dropped.exists(), "written before Core ends");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A hidden editor with an unsaved redaction, its unsaved question asked (WM_CLOSE).
fn asking_editor(file: Option<PathBuf>) -> Editor {
    let e = plain_editor(file, false);
    e.mark_modified_for_tests();
    send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
    assert!(e.is_open() && e.asking(), "the question asks in the window");
    e
}

fn failed_write_at_close(e: &Editor) {
    {
        let mut s = e.state.borrow_mut();
        s.saves_out = 1;
        s.answers.saves.lock().unwrap().push((
            SaveRevision {
                drawing: s.markup.doc.revision(),
                original: false,
                framed: false,
            },
            SaveOutcome::NeedsOtherFolder {
                stage: snip_output::SaveStage::Write,
                kind: snip_win::SaveFailure::DiskFull,
                reason: "disk full".into(),
                code: None,
            },
            Instant::now(),
        ));
        s.answers.pending.store(true, Ordering::Release);
    }
    send(e, WM_CLOSE, 0, Point { x: 0, y: 0 });
}

#[test]
fn older_export_success_cannot_redirect_a_newer_failed_export() {
    for older_first in [false, true] {
        let e = plain_editor(Some("original.jpg".into()), false);
        e.mark_modified_for_tests();
        let first = e.state.borrow().markup.doc.revision();
        e.mark_modified_for_tests();
        {
            let mut s = e.state.borrow_mut();
            let revision = SaveRevision {
                drawing: first,
                original: false,
                framed: false,
            };
            s.saving_to = Some((Replacement::new("first-export.png".into()), revision));
            s.saves_out = 1;
            s.answers.saves.lock().unwrap().push((
                revision,
                SaveOutcome::Saved("first-export.png".into()),
                Instant::now(),
            ));
            if older_first {
                s.read_answers(true);
            }
            s.fail_flatten = true; // No disk write, even on a wrong destination.
            s.test_picker_cancelled = Some(false);
            assert!(!s.save_to(
                "revision-two.png".into(),
                ImageFormat::Png,
                Saving::Background
            ));
            s.read_answers(true);
            assert_eq!(s.file.as_deref(), Some(Path::new("first-export.png")));
            assert!(s.markup.doc.is_modified());
            assert!(s.markup.doc.undo() && !s.markup.doc.is_modified());
            assert!(s.markup.doc.redo());
        }
        assert_eq!(
            e.toast().as_deref(),
            Some(SAVE_FAILED.trim_end_matches('.'))
        );
        send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
        assert!(e.asking());
        e.answer_question_for_tests(CloseChoice::Save);
        assert_eq!(e.state.borrow().test_picker_cancelled, Some(true));
        assert!(e.is_open() && e.needs_save_on_exit());
    }
}

#[test]
fn a_failed_write_on_close_requires_a_decision_only_without_an_original() {
    for saved in [true, false] {
        let e = plain_editor(saved.then(|| "original.jpg".into()), false);
        assert!(!e.is_modified(), "saved={saved}");
        failed_write_at_close(&e);
        assert!(e.is_open(), "saved={saved}");
        assert_eq!(e.asking(), !saved, "saved={saved}");
        assert_eq!(e.needs_save_on_exit(), !saved, "saved={saved}");
        if saved {
            assert_eq!(
                e.toast().as_deref(),
                Some(SAVE_FAILED.trim_end_matches('.'))
            );
            assert!(!e.blocks_update());
            send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
            assert!(!e.is_open());
        } else {
            e.answer_question_for_tests(CloseChoice::Cancel);
            assert!(e.is_open());
        }
    }
}

/// Quit asks without a message to the window, so nothing else would paint the question
/// while the window is in front already.
#[test]
fn the_question_quit_asks_is_painted_at_once() {
    let e = plain_editor(None, false);
    e.mark_modified_for_tests();
    send(&e, WM_MOUSEMOVE, 0, Point { x: 5, y: 5 });
    assert!(!e.state.borrow().whole, "nothing left to paint");
    assert!(!e.ask_close() && e.asking());
    let s = e.state.borrow();
    assert!(!s.whole || s.deferred, "painted, or its next frame comes");
}

#[test]
fn unsaved_question_allows_cancel_discard_or_save_on_enter() {
    let e = asking_editor(None);
    click_at(&e, Point { x: 5, y: 5 });
    send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
    assert!(e.is_open() && e.asking());
    press_key(&e, VK_ESCAPE.0);
    assert!(e.is_open() && !e.asking() && e.is_modified());
    send(&e, WM_CLOSE, 0, Point { x: 0, y: 0 });
    let discard = e.state.borrow().question.as_ref().unwrap().bar.controls[1].rect;
    click_at(&e, centre(discard));
    assert!(!e.is_open(), "closed without saving");
    assert!(!e.blocks_update());
    let dir = crate::fixtures::test_dir("unsaved");
    let file = dir.join("edited.png");
    let e = asking_editor(Some(file.clone()));
    press_key(&e, VK_RETURN.0);
    assert!(!e.is_open());
    assert!(file.exists(), "saved over its file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn closing_during_save_sends_the_held_mask_once_with_its_original_ticket() {
    thread_local! {
        static TICKETS: RefCell<Vec<ClipTicket>> = const { RefCell::new(Vec::new()) };
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-save-held-{}", std::process::id()));
    let e = held_auto_copying();
    let mut s = e.state.borrow_mut();
    s.copy_image = |b, ticket, done| {
        TICKETS.with_borrow_mut(|tickets| tickets.push(ticket));
        keep_image(b, ticket, done);
    };
    redact_step(&mut s, redaction(120.0));
    let ticket = s.auto_ticket;
    let (release, gate) = std::sync::mpsc::channel();
    s.save_gate = Some(gate);
    s.hold_read_back = true;
    assert!(s.save_to(
        dir.join("picture.png"),
        ImageFormat::Png,
        Saving::Background
    ));
    s.close_asked(false);
    assert!(s.closing);
    release.send(()).unwrap();
    s.save_running.take().unwrap().join().unwrap();
    s.read_answers(true);
    assert!(s.closed);
    let sent = pictures();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].pixel(130, 40), Some([0, 0, 0, 0xff]));
    assert_eq!(TICKETS.with_borrow_mut(std::mem::take), [ticket]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn saving_on_close_writes_the_edited_rows_without_reading_the_image_again() {
    let dir = crate::fixtures::test_dir("close-rows");
    let path = dir.join("held.png");
    std::fs::write(&path, b"old file").unwrap();
    let e = editor_with_text(pattern(800, 600));
    let (expected, before) = {
        let mut s = e.state.borrow_mut();
        s.auto_copy = false;
        s.file = Some(path.clone());
        s.test_picker_cancelled = Some(false);
        redact_step(&mut s, redaction(20.0));
        let expected = s.flattened().unwrap();
        s.ask_unsaved();
        (expected, s.renderer.copies().1)
    };
    e.answer_question_for_tests(CloseChoice::Save);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let _ = std::fs::remove_dir(dir);
    let s = e.state.borrow();
    assert!(s.closed && !s.failed_save);
    assert_eq!(s.test_picker_cancelled, Some(false));
    assert_eq!(snip_output::encode::decode_png(&bytes).unwrap(), *expected);
    assert_eq!(s.renderer.copies().1, before);
}

#[test]
fn a_background_save_keeps_its_rows_through_the_automatic_hold() {
    static SENT: Mutex<Option<(SaveInput, ClipTicket)>> = Mutex::new(None);
    let dir = crate::fixtures::test_dir("held-rows");
    let path = dir.join("held.png");
    let e = editor_with_text(pattern(800, 600));
    let mut s = e.state.borrow_mut();
    s.copy_image = |b, ticket, done| {
        assert!(SENT.lock().unwrap().replace((b, ticket)).is_none());
        done(Ok(()));
    };
    s.auto_copy = true;
    s.copy_hold = AUTO_COPY_HOLD;
    assert!(s.markup.doc.set_crop(Some(rect(11, 13, 781, 582))));
    redact_step(&mut s, redaction(20.0));
    let ticket = s.auto_ticket;
    assert!(s.copy_due);
    let expected = s.flattened().unwrap();
    assert!(s.save_to(path.clone(), ImageFormat::Png, Saving::Background));
    assert!(s.finish_saves());
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let _ = std::fs::remove_dir(dir);
    assert_eq!(snip_output::encode::decode_png(&bytes).unwrap(), *expected);
    assert!(SENT.lock().unwrap().is_none());
    assert!(matches!(
        s.shared_output.for_save(s.markup.doc.revision()),
        Some(SaveInput::Rows(_))
    ));
    // The saved snapshot is enough even if the device has gone.
    s.image = None;
    s.fire_held_copy(true);
    s.row_copies.finish();
    let (input, issued) = SENT.lock().unwrap().take().unwrap();
    assert_eq!(issued, ticket);
    assert!(matches!(input, SaveInput::Rows(_)));
    assert_eq!(copy_pixels(input), expected);
    assert!(s.read_answers(true));
    assert_eq!(s.auto, AutoCopy::default());
}

#[test]
fn manual_copy_reuses_saved_pixels_only_for_the_same_edit() {
    for changed in [true, false] {
        let e = held_auto_copying();
        let mut s = e.state.borrow_mut();
        redact_step(&mut s, redaction(20.0));
        assert!(s.copy_due);
        let revision = s.markup.doc.revision();
        let pixels = s.save_pixels(revision).unwrap();
        let held = Arc::downgrade(&pixels);
        s.saved_copy = Some((revision, SaveInput::Ready(pixels)));
        if changed {
            assert!(s.markup.doc.set_crop(Some(rect(5, 6, 125, 160))));
        }
        s.copy_by_hand(false);
        s.fire_held_copy(true);
        assert!(!s.copy_due && s.saved_copy.is_none());
        let sent = pictures();
        assert_eq!(sent.len(), 1);
        assert_eq!(*sent[0], *s.flattened().unwrap());
        assert_eq!(
            held.upgrade().is_some_and(|p| Arc::ptr_eq(&p, &sent[0])),
            !changed
        );
    }
}

#[test]
fn a_save_can_finish_the_automatic_read_back_only_for_its_edit() {
    let r = Renderer::new(snip_render::Backend::Software).unwrap();
    for size in [Size { w: 132, h: 148 }, Size { w: 132, h: 18_023 }] {
        let picture = Arc::new(Bitmap::new(size));
        let image = r.image_of(&picture).unwrap();
        let mut doc = snip_draw::Document::new(size);
        doc.add(snip_draw::Object::Redaction(snip_draw::Redaction {
            rect: redaction(20.0),
        }));
        let origin = Point { x: 0, y: 0 };
        let out = Region::Rect(rect(0, 0, 132, size.h as i32));
        let before = r.copies().1;
        let make = |doc: &snip_draw::Document| {
            let work = start_flatten_image(&r, &picture, &image, doc, origin, &out, None).unwrap();
            (doc.revision(), work)
        };
        let mut pending = make(&doc);
        let mut shared = SharedOutput::default();
        assert!(doc.set_crop(Some(rect(5, 6, 62, 70))));
        assert!(
            shared
                .finish_read_back(doc.revision(), &mut pending)
                .unwrap()
                .is_none()
        );
        assert!(doc.undo());
        let pixels = shared
            .finish_read_back(doc.revision(), &mut pending)
            .unwrap()
            .unwrap();
        assert_eq!(pixels.size, size);
        assert_eq!(pixels.pixel(30, 40), Some([0, 0, 0, 255]));
        assert_eq!(r.copies().1 - before, 1, "read the same edit twice");
        assert!(
            pending.1.wait().unwrap().is_none(),
            "read-back still pending"
        );
        assert!(Arc::ptr_eq(&pixels, &shared.get(doc.revision()).unwrap()));
        drop(pending);
        drop(pixels);
        assert_eq!(r.staging_textures(), 0);
        assert!(shared.get(doc.revision()).is_none());
        if size.h > 16_384 {
            let mut stuck = make(&doc);
            stuck.1.hang_for_tests();
            assert!(shared.finish_read_back(doc.revision(), &mut stuck).is_err());
            assert!(shared.get(doc.revision()).is_none());
        }
    }
}

#[test]
fn unsaved_question_exposes_only_its_choices_to_uia_and_blocks_toolbar_actions() {
    use crate::uia::{Act, Group, Key, WM_UIA_ACT};
    use snip_win::{CANCEL_LABEL, DISCARD_LABEL, SAVE_LABEL, UNSAVED_TITLE};
    use windows::Win32::UI::Accessibility::{IInvokeProvider, UIA_InvokePatternId};

    let e = plain_editor(None, false);
    e.mark_modified_for_tests();
    let mut s = e.state.borrow_mut();
    let undo = Key::Control(Group::Toolbar, ControlId::Undo);
    s.markup.refresh_toolbar();
    let before = s.sync_uia_for_test();
    assert!(before.elements[before.find(undo).unwrap()].enabled);
    let rev = s.markup.doc.revision();
    s.handle(WM_CLOSE, WPARAM(0), LPARAM(0));
    assert!(s.asking());
    // An Invoke can be queued before the provider sees the question.
    let act = |s: &mut State, action: Act, uid: i32| {
        s.handle(WM_UIA_ACT, WPARAM(action.wparam()), LPARAM(uid as isize));
        assert_eq!(s.markup.doc.revision(), rev);
        s.sync_uia_for_test()
    };
    let tree = act(&mut s, Act::Press, undo.uid());
    assert_eq!(tree.elements[tree.focus.unwrap()].name, UNSAVED_TITLE);
    assert!(tree.find(undo).is_none());
    let buttons = tree.children(Some(0), s.client_rect());
    let names: Vec<_> = buttons
        .iter()
        .map(|&i| {
            let el = &tree.elements[i];
            assert!(el.enabled);
            let _: IInvokeProvider =
                s.automation
                    .as_ref()
                    .unwrap()
                    .pattern(s.hwnd, el.uid, UIA_InvokePatternId);
            el.name.as_ref()
        })
        .collect();
    assert_eq!(names, [SAVE_LABEL, DISCARD_LABEL, CANCEL_LABEL]);
    let cancel = tree.elements[buttons[2]].uid;
    let focused = act(&mut s, Act::Focus, cancel);
    assert_eq!(focused.elements[focused.focus.unwrap()].uid, cancel);
    let discard = tree.elements[buttons[1]].uid;
    assert!(act(&mut s, Act::Press, cancel).find(undo).is_some());
    assert!(!s.asking());
    // A Discard queued for that question must not answer the next one.
    s.handle(WM_CLOSE, WPARAM(0), LPARAM(0));
    let next = act(&mut s, Act::Press, discard);
    assert!(s.asking());
    assert!(next.elements.iter().all(|e| e.uid != discard));
}
