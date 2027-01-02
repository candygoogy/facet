use super::*;

#[test]
fn a_failed_copy_still_writes_the_auto_saved_file() {
    let dir = app_test_path("copy-failed");
    let _ = std::fs::remove_dir_all(&dir);
    let folder = dir.join("shots");
    std::fs::create_dir_all(&folder).unwrap();
    let mut app = headless_app(&dir);
    let id = 1;
    app.stage = Stage::Copying(id);
    app.last = Some(LastCapture::new(
        id,
        Arc::new(Bitmap::new(snip_geometry::Size { w: 4, h: 4 })),
        false,
        true,
        true,
    ));
    let name = "Screenshot 2026-12-04 101500.png".to_owned();
    let target = SaveTarget::Auto {
        folder: folder.clone(),
        name: name.clone(),
    };
    app.queue_save(id, target, ImageFormat::Png);
    app.on_copied(
        id,
        Err(snip_output::ClipError::Busy),
        Instant::now(),
        Default::default(),
    );
    assert_eq!(app.stage, Stage::Answered(id, false));
    let last = app.last.as_ref().expect("the capture stays for its card");
    assert!(
        last.copy == CopyEnd::Failed && last.saving,
        "the save goes on"
    );
    assert!(matches!(last.note(), PreviewNote::CopyFailed));

    let file = folder.join(&name);
    let start = Instant::now();
    while !file.exists() && start.elapsed() < std::time::Duration::from_secs(5) {
        app.run_pending();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    app.run_pending();
    assert!(file.exists(), "the auto-saved file was written");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `OpenScreenshotFolderErrorTitle`: "Open screenshots folder" in an
/// editor's More menu, with no such folder, says "Couldn't open screenshots folder" in
/// that editor's toast, as the clip window says its own (one design), and opens nothing.
/// Headless, with a hidden editor.
#[test]
fn an_editor_s_screenshots_folder_that_cannot_open_says_so_in_its_toast() {
    use snip_render::ControlId;
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP};
    let dir = app_test_path("editor-folder");
    let _ = std::fs::remove_dir_all(&dir);
    let mut app = headless_app(&dir);
    app.settings.screenshots.folder = dir.join("missing").to_string_lossy().into_owned();
    let editor = hidden_editor(false);
    let click = |id: ControlId| {
        let r = editor.control_rect(id).unwrap();
        let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let lp = LPARAM((((y as u16 as u32) << 16) | (x as u16 as u32)) as isize);
        let hwnd = HWND(editor.hwnd() as *mut core::ffi::c_void);
        // SAFETY: the editor's own window, on its thread.
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(lp));
            SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(lp));
        }
    };
    click(ControlId::More);
    click(ControlId::MoreFolder);
    app.editors.push(editor);
    app.serve_editors();
    assert!(app.editors[0].toast().is_none(), "the worker replies later");
    while app.editors[0].toast().is_none() {
        let event = app.events.recv_timeout(Duration::from_secs(3)).unwrap();
        app.handle_event(event);
    }
    assert_eq!(
        app.editors[0].toast().as_deref(),
        Some("Couldn\u{2019}t open screenshots folder")
    );
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_panicking_save_fails_once_and_the_next_picture_still_saves() {
    let dir = scratch_dir("save-panic");
    let old = dir.join("old.png");
    let next = dir.join("next.png");
    std::fs::write(&old, b"before").unwrap();
    let pixels = Arc::new(filled(23, 17, [17, 81, 200, 255]));
    let make = |capture, path: &Path, pin| SaveJob {
        capture,
        picture: SavePicture::Encode(Arc::clone(&pixels), ImageFormat::Png),
        target: SaveTarget::Exact(Replacement::new(path.to_owned())),
        pin,
    };
    let (post, events) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let worker = SaveWorker::start_with(move |event| {
        if matches!(event, Event::Call(_)) {
            // Both jobs are in the queue when the pin's encoder hands over its bytes.
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            panic!("pin handoff failed");
        }
        post.send(event).unwrap();
    })
    .unwrap();
    let pending = Arc::clone(&worker.under_way);
    assert!(worker.queue(make(1, &old, Some(PinId(1)))));
    assert!(worker.queue(make(2, &next, None)));
    resume.send(()).unwrap();
    drop(worker);
    assert_eq!(pending.wait(Duration::ZERO), 0);
    assert!(matches!(
        events.try_recv(),
        Ok(Event::PinPngFailed(PinId(1)))
    ));
    assert!(matches!(
        events.try_recv(),
        Ok(Event::Saved {
            capture: 1,
            outcome: SaveOutcome::NeedsOtherFolder {
                kind: SaveFailure::Other,
                ..
            },
            ..
        })
    ));
    assert_eq!(std::fs::read(&old).unwrap(), b"before");
    let Event::Saved {
        capture: 2,
        outcome,
        ..
    } = events.try_recv().unwrap()
    else {
        panic!("missing second result");
    };
    assert_eq!(outcome, SaveOutcome::Saved(next.clone()));
    assert_eq!(
        std::fs::read(next).unwrap(),
        snip_output::encode_for_file(&pixels, ImageFormat::Png)
    );
    assert!(events.try_recv().is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_first_save_after_the_worker_ended_starts_a_new_one() {
    let dir = scratch_dir("save-ended");
    let path = dir.join("first.png");
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || drop(rx));
    let end = Instant::now() + Duration::from_secs(5);
    while !thread.is_finished() {
        assert!(Instant::now() < end);
        std::thread::yield_now();
    }
    let mut saver = Some(SaveWorker {
        under_way: SAVES.with(Arc::clone),
        jobs: Some(tx),
        thread: Some(thread),
    });
    let (post, events) = mpsc::channel();
    let pixels = Arc::new(filled(23, 17, [17, 81, 200, 255]));
    let job = SaveJob {
        capture: 3,
        picture: SavePicture::Encode(Arc::clone(&pixels), ImageFormat::Png),
        target: SaveTarget::Exact(Replacement::new(path.clone())),
        pin: None,
    };
    assert!(SaveWorker::send(&mut saver, job, || {
        SaveWorker::start_with(move |event| post.send(event).unwrap())
    }));
    drop(saver);
    assert_eq!(SAVES.with(|s| s.wait(Duration::ZERO)), 0);
    let Event::Saved {
        capture: 3,
        outcome,
        ..
    } = events.try_recv().unwrap()
    else {
        panic!("missing result");
    };
    assert_eq!(outcome, SaveOutcome::Saved(path.clone()));
    assert_eq!(
        std::fs::read(path).unwrap(),
        snip_output::encode_for_file(&pixels, ImageFormat::Png)
    );
    assert!(events.try_recv().is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn notification_save_and_open_leave_core_free_while_encoding() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-recover-{}", std::process::id()));
    let original = Arc::new(filled(23, 17, [17, 81, 200, 255]));
    let (release, gate) = mpsc::channel();
    let mut kept = Kept::new(1, Arc::clone(&original), None, true);
    kept.let_go_with(move |source, stop| {
        gate.recv().unwrap();
        snip_output::encode::encode_png_fast(source, stop)
    });
    let (post, events) = mpsc::channel();
    let worker = SaveWorker::start_with(move |event| post.send(event).unwrap()).unwrap();
    let paths = [
        (dir.join("first.png"), ImageFormat::Png),
        (dir.join("again.jpg"), ImageFormat::Jpg),
    ];
    // A windowless Core turn, with the same save worker and a channel in
    // place of posting a wake to the hidden window.
    let (ping, inbox) = mpsc::channel();
    let (reply, pong) = mpsc::channel();
    std::thread::scope(|scope| {
        let jobs = &worker;
        let targets = &paths;
        let core = scope.spawn(move || {
            for (path, format) in targets {
                let picture = SavePicture::notification(&kept, *format);
                assert!(jobs.queue(SaveJob {
                    capture: kept.id,
                    picture,
                    target: SaveTarget::Exact(Replacement::new(path.clone())),
                    pin: None,
                }));
            }
            let source = kept.picture();
            let open = std::thread::spawn(move || source.get().unwrap());
            drop(kept); // Eviction must not invalidate any of the three clicks.
            reply.send(inbox.recv().unwrap()).unwrap();
            open.join().unwrap()
        });
        ping.send(42).unwrap();
        let answered = pong.recv_timeout(Duration::from_secs(5));
        release.send(()).unwrap();
        assert!(*core.join().unwrap() == *original);
        assert_eq!(answered, Ok(42));
    });
    drop(worker);
    for (path, format) in paths {
        let Event::Saved {
            capture: 1,
            outcome,
            ..
        } = events.try_recv().unwrap()
        else {
            panic!("missing save")
        };
        assert_eq!(outcome, SaveOutcome::Saved(path.clone()));
        assert_eq!(
            std::fs::read(path).unwrap(),
            snip_output::encode_for_file(&original, format)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_missing_notification_picture_reports_failure_without_overwriting() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("snip-core-missing-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("existing.png");
    std::fs::write(&target, b"keep").unwrap();
    let mut kept = KeptCaptures::default();
    kept.keep(Kept::new(
        1,
        Arc::new(filled(3, 5, [255; 4])),
        Some(dir.join("missing.png")),
        true,
    ));
    kept.trim_idle();
    let check = |picture: SavePicture, target: &SaveTarget, stage| {
        let start = Instant::now();
        let format = picture.format();
        let out = save(picture, target, None, |_, _, _| unreachable!());
        assert!(
            matches!(&out, SaveOutcome::NeedsOtherFolder { stage: actual, .. } if *actual == stage)
        );
        let lines = crate::logging::events(|| log_save(1, target, format, &out, start));
        assert_eq!(lines.matches("save worker finished").count(), 1);
        assert!(!lines.contains("existing.png") && !lines.contains("missing.png"));
    };
    use snip_output::SaveStage;
    let file = SaveTarget::Exact(Replacement::new(target.clone()));
    check(
        SavePicture::notification(kept.get(1).unwrap(), ImageFormat::Png),
        &file,
        SaveStage::Decode,
    );
    check(
        SavePicture::Pin(Arc::new(Vec::new()), ImageFormat::Png),
        &file,
        SaveStage::Encode,
    );
    let sub = dir.join("cannot-replace-directory");
    std::fs::create_dir_all(&sub).unwrap();
    check(
        SavePicture::Pin(Arc::new(vec![1]), ImageFormat::Png),
        &SaveTarget::Exact(Replacement::new(sub)),
        SaveStage::Replace,
    );
    assert_eq!(std::fs::read(target).unwrap(), b"keep");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn recordings_in_the_same_second_reserve_distinct_names() {
    let dir = scratch_dir("same-second");
    let when = LocalTime {
        year: 2026,
        month: 10,
        day: 25,
        hour: 2,
        minute: 30,
        second: 0,
    };
    let clip = crate::record_flow::clip_path(&dir, when);
    assert_eq!(
        std::fs::metadata(&clip).unwrap().len(),
        0,
        "the name is taken"
    );
    std::fs::write(&clip, b"first clip").unwrap();
    let next = crate::record_flow::clip_path(&dir, when);
    assert_eq!(
        next.file_name().unwrap(),
        "Screen Recording 2026-10-25 023000 (2).mp4"
    );
    assert_eq!(std::fs::read(&clip).unwrap(), b"first clip");
    // A name taken and not written yet is held too: the next recording passes it by.
    let third = crate::record_flow::clip_path(&dir, when);
    assert_eq!(
        third.file_name().unwrap(),
        "Screen Recording 2026-10-25 023000 (3).mp4"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pin_saved_as_jpeg_finishes_without_another_ui_turn() {
    let dir = scratch_dir("pin-save-jpeg");
    let mut app = headless_app(&dir);
    let path = dir.join("pin.jpg");
    let picture = filled(17, 19, [10, 200, 30, 255]);
    let png = Arc::new(snip_output::encode_png(&picture));
    app.save_pin_to(
        PinId(1),
        png,
        path.clone(),
        ImageFormat::Jpg,
        Rect::default(),
    );
    assert!(app.has_unsaved_picture(), "the pin itself is already gone");
    assert!(finish_saves_for_session_end(Duration::from_secs(5)));
    assert_eq!(
        std::fs::read(path).unwrap(),
        snip_output::encode_for_file(&picture, ImageFormat::Jpg)
    );
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A pinned capture's PNG auto-save hands the pin the very bytes it writes,
/// once, so the pin encodes nothing of its own; a JPEG save hands it nothing (the pin
/// then encodes its PNG itself).
#[test]
fn a_pinned_png_save_gives_the_pin_its_bytes() {
    let dir = app_test_path("pin-png");
    let _ = std::fs::remove_dir_all(&dir);
    let picture = Arc::new(filled(5, 3, [10, 200, 30, 255]));
    let pin = PinId(4);
    let job = |format| {
        let name = file_name(Kind::Screenshot, local_now(), extension(format));
        pinned_save_job(9, Arc::clone(&picture), dir.clone(), name, format, pin)
    };
    let mut given = Vec::new();
    let png = job(ImageFormat::Png);
    let outcome = save(png.picture, &png.target, png.pin, |to, png, _| {
        given.push((to, png))
    });
    let SaveOutcome::Saved(path) = outcome else {
        panic!("not saved: {outcome:?}");
    };
    assert_eq!(given.len(), 1, "one PNG, handed over once");
    assert_eq!(given[0].0, pin);
    assert_eq!(*given[0].1, std::fs::read(&path).unwrap());
    let jpg = job(ImageFormat::Jpg);
    assert_eq!(jpg.pin, None);
    assert!(matches!(
        save(jpg.picture, &jpg.target, jpg.pin, |_, _, _| panic!(
            "a JPEG is no pin's PNG"
        )),
        SaveOutcome::Saved(_)
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn save_as_suggests_jpg_only_while_auto_saving_jpg() {
    use ImageFormat::{Jpg, Png};
    for (auto_save, format, ext) in [
        (true, Jpg, "jpg"),
        (false, Jpg, "png"),
        (true, Png, "png"),
        (false, Png, "png"),
    ] {
        let settings = Screenshots {
            auto_save,
            format,
            ..Default::default()
        };
        let preferred = saving::save_as_format(&settings);
        assert!(save_as_name(preferred, None, false).ends_with(&format!(".{ext}")));
        assert!(save_as_name(preferred, None, true).ends_with(&format!(" - framed.{ext}")));
        let file = Some(Path::new(if ext == "jpg" { "a.b.png" } else { "a.b.JPEG" }));
        assert_eq!(save_as_name(preferred, file, false), format!("a.b.{ext}"));
        assert_eq!(
            save_as_name(preferred, file, true),
            format!("a.b - framed.{ext}")
        );
    }
}

#[test]
fn save_as_callers_never_replace_a_late_arrival_at_a_free_name() {
    // 1. Quick markup Save as: refuses late arrival, enters recovery with a clear reason,
    // lets the user pick another name, and still replaces a file confirmed as existing.
    {
        let mut p = SaveProbe::new();
        let chosen = p.dir.join("quick-markup.png");
        p.app.test_save_elsewhere = Some(chosen.clone());
        p.start_copy(1, CaptureOutput::SaveAs);
        let job = p.jobs.try_recv().unwrap().0;
        std::fs::write(&chosen, b"other quick").unwrap();
        let outcome = save(job.picture, &job.target, job.pin, |_, _, _| unreachable!());
        assert!(
            matches!(
                outcome,
                SaveOutcome::NeedsOtherFolder {
                    kind: SaveFailure::AlreadyExists,
                    stage: snip_output::SaveStage::Replace,
                    ..
                }
            ),
            "quick markup Save as must not replace a late arrival: {outcome:?}"
        );
        assert_eq!(std::fs::read(&chosen).unwrap(), b"other quick");
        p.app.on_saved(job.capture, outcome);
        p.app.show_waiting();
        p.app.show_waiting();
        let notice = p.notices.try_recv().unwrap();
        assert!(matches!(
            notice.note,
            PreviewNote::SaveFailed {
                kind: SaveFailure::AlreadyExists,
                ..
            }
        ));
        assert!(p.app.has_unsaved_picture());
        let other = p.dir.join("quick-other.png");
        p.app.test_save_elsewhere = Some(other.clone());
        p.app.on_preview(1, PreviewAction::SaveElsewhere);
        let retry = p.jobs.try_recv().unwrap().0;
        let retry_out = save(
            retry.picture,
            &retry.target,
            retry.pin,
            |_, _, _| unreachable!(),
        );
        assert_eq!(retry_out, SaveOutcome::Saved(other.clone()));
        p.app.on_saved(retry.capture, retry_out);
        assert!(!p.app.has_unsaved_picture());
        assert_eq!(std::fs::read(&chosen).unwrap(), b"other quick");
        // Confirmed overwrite of an existing file still replaces.
        p.app.test_save_elsewhere = Some(chosen.clone());
        p.start_copy(2, CaptureOutput::SaveAs);
        let overwrite = p.jobs.try_recv().unwrap().0;
        let over_out = save(
            overwrite.picture,
            &overwrite.target,
            overwrite.pin,
            |_, _, _| unreachable!(),
        );
        assert_eq!(over_out, SaveOutcome::Saved(chosen.clone()));
        assert_ne!(std::fs::read(&chosen).unwrap(), b"other quick");
    }
    // 2. Preview card "Save elsewhere": refuses late arrival, keeps recovery alive, and
    // still replaces a confirmed existing file.
    {
        let mut p = SaveProbe::new();
        let _first = p.copy(1);
        p.app.on_saved(1, disk_full());
        p.app.show_waiting();
        let _ = p.notices.try_recv();
        let chosen = p.dir.join("elsewhere-free.png");
        p.app.test_save_elsewhere = Some(chosen.clone());
        p.app.save_elsewhere(1);
        let job = p.jobs.try_recv().unwrap().0;
        std::fs::write(&chosen, b"other preview").unwrap();
        let outcome = save(job.picture, &job.target, job.pin, |_, _, _| unreachable!());
        assert!(
            matches!(
                outcome,
                SaveOutcome::NeedsOtherFolder {
                    kind: SaveFailure::AlreadyExists,
                    stage: snip_output::SaveStage::Replace,
                    ..
                }
            ),
            "preview Save elsewhere must not replace a late arrival: {outcome:?}"
        );
        assert_eq!(std::fs::read(&chosen).unwrap(), b"other preview");
        p.app.on_saved(job.capture, outcome);
        assert!(p.app.has_unsaved_picture());
        assert!(matches!(
            p.app.waiting.recovery.get(1).map(|f| &f.note),
            Some(PreviewNote::SaveFailed {
                kind: SaveFailure::AlreadyExists,
                ..
            })
        ));
        // Confirmed overwrite via Save elsewhere still replaces.
        p.app.test_save_elsewhere = Some(chosen.clone());
        p.app.save_elsewhere(1);
        let overwrite = p.jobs.try_recv().unwrap().0;
        let over_out = save(
            overwrite.picture,
            &overwrite.target,
            overwrite.pin,
            |_, _, _| unreachable!(),
        );
        assert_eq!(over_out, SaveOutcome::Saved(chosen.clone()));
        assert_ne!(std::fs::read(&chosen).unwrap(), b"other preview");
    }
    // 3. Pin "Save as": refuses late arrival, recovers unsaved pin with clear reason,
    // shows SAVE_EXISTS toast for an already-saved pin, and replaces confirmed file.
    {
        let mut p = SaveProbe::new();
        let chosen = p.dir.join("pin-free.png");
        let png = Arc::new(snip_output::encode_png(&filled(8, 8, [10, 20, 30, 255])));
        p.app.save_pin_to(
            PinId(1),
            Arc::clone(&png),
            chosen.clone(),
            ImageFormat::Png,
            Rect::default(),
        );
        let job = p.jobs.try_recv().unwrap().0;
        std::fs::write(&chosen, b"other pin").unwrap();
        let outcome = save(job.picture, &job.target, job.pin, |_, _, _| unreachable!());
        assert!(
            matches!(
                outcome,
                SaveOutcome::NeedsOtherFolder {
                    kind: SaveFailure::AlreadyExists,
                    stage: snip_output::SaveStage::Replace,
                    ..
                }
            ),
            "pin Save as must not replace a late arrival: {outcome:?}"
        );
        assert_eq!(std::fs::read(&chosen).unwrap(), b"other pin");
        p.app.on_saved(job.capture, outcome);
        assert!(p.app.has_unsaved_picture());
        assert!(matches!(
            p.app.waiting.recovery.pending.last().map(|f| &f.note),
            Some(PreviewNote::SaveFailed {
                kind: SaveFailure::AlreadyExists,
                ..
            })
        ));

        // Already-saved pin gets the clear exists toast rather than generic SAVE_FAILED.
        let chosen2 = p.dir.join("pin-free-2.png");
        p.app.save_pin_to(
            PinId(2),
            Arc::clone(&png),
            chosen2.clone(),
            ImageFormat::Png,
            Rect::default(),
        );
        p.app.pin_saves.last_mut().unwrap().1.saved = Some(p.dir.join("already.png"));
        let job2 = p.jobs.try_recv().unwrap().0;
        std::fs::write(&chosen2, b"other pin 2").unwrap();
        let outcome2 = save(
            job2.picture,
            &job2.target,
            job2.pin,
            |_, _, _| unreachable!(),
        );
        p.app.on_saved(job2.capture, outcome2);
        assert_eq!(
            p.toasts.try_recv().ok(),
            Some(ToastSays::Say(
                snip_render::ToastKind::Problem,
                crate::editor_window::SAVE_EXISTS,
            ))
        );

        // Confirmed overwrite on existing file still replaces.
        p.app.save_pin_to(
            PinId(3),
            png,
            chosen.clone(),
            ImageFormat::Png,
            Rect::default(),
        );
        let job3 = p.jobs.try_recv().unwrap().0;
        let outcome3 = save(
            job3.picture,
            &job3.target,
            job3.pin,
            |_, _, _| unreachable!(),
        );
        assert_eq!(outcome3, SaveOutcome::Saved(chosen.clone()));
        assert_ne!(std::fs::read(&chosen).unwrap(), b"other pin");
    }
}

#[test]
fn a_game_save_failure_uses_windows_or_just_the_warning_toast() {
    for style in [Notification::Windows, Notification::Card] {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.notification = style;
        p.copy(1);
        p.app.last.as_mut().unwrap().corner_card = false;
        p.app.on_saved(1, disk_full());
        p.app.show_waiting();
        if style == Notification::Windows {
            let notice = p.notices.try_recv().unwrap();
            assert!(matches!(notice.note, PreviewNote::SaveFailed { .. }));
        } else {
            p.app.show_waiting();
            assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
            p.app.toasts_said.clear();
        }
        p.expect_no_more();
    }
}

#[test]
fn a_failed_save_without_error_previews_leaves_the_editor_and_copy_independent() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview_errors = false;
    // The card opens only after the clipboard has answered. This editor is
    // hidden, as in the other headless editor tests.
    p.app.settings.screenshots.notification = Notification::Card;
    p.app.settings.screenshots.preview = true;
    let picture = p.copy(1);
    assert_eq!(p.cards.try_recv().unwrap(), (1, PreviewNote::None));
    p.app.on_preview(1, PreviewAction::Open);
    assert_eq!(p.app.editors[0].capture_id(), Some(1));
    p.app.on_saved(1, disk_full());
    assert!(p.app.last.is_none());
    assert!(picture.upgrade().is_some());
    assert!(
        p.app.editors[0].blocks_update(),
        "the editor is still untitled"
    );
    p.app.show_waiting();
    assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
    p.app.toasts_said.clear();
    p.app.toast_ended();
    p.expect_no_more();

    // For another capture the save can answer before the clipboard.
    let mut next = capture(true);
    next.id = 2;
    next.saving = true;
    p.app.last = Some(next);
    p.app.stage = Stage::Copying(2);
    p.app.on_saved(2, disk_full());
    assert!(p.app.last.is_none());
    p.expect_no_more();
    p.app
        .on_copied(2, Ok(()), Instant::now(), Default::default());
    assert_eq!(p.app.stage, Stage::Answered(2, true));
    p.app.show_waiting();
    assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
    p.app.toasts_said.clear();
    p.expect_no_more();
}

#[test]
fn a_single_failed_instant_save_warns_once_with_or_without_previews() {
    for missing_folder in [false, true] {
        for (preview, errors) in [(false, true), (false, false), (true, true), (true, false)] {
            let mut p = SaveProbe::new();
            p.app.settings.screenshots.preview = preview;
            p.app.settings.screenshots.preview_errors = errors;
            p.app.settings.screenshots.notification = Notification::Card;
            if missing_folder {
                let mut last = capture(true);
                last.save_failed = Some((SaveFailure::FolderMissing, "no folder".into()));
                p.app.last = Some(last);
                p.app.show_preview();
            } else {
                let id = p.app.next_capture;
                p.copy(id);
                assert_eq!(p.cards.try_recv().is_ok(), preview);
                p.app.on_saved(id, disk_full());
            }
            p.app.show_waiting();
            if errors {
                let (id, note) = p.cards.try_recv().unwrap();
                assert!(matches!(note, PreviewNote::SaveFailed { .. }));
                p.app.on_preview(id, PreviewAction::Dismissed);
            } else {
                p.app.show_waiting();
                assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
                p.app.toasts_said.clear();
                p.app.toast_ended();
            }
            p.expect_no_more();
        }
    }
}

#[test]
fn png_file_copy_is_one_cropped_file_and_waits_for_the_clipboard() {
    use crate::record_flow::{Clipboard, TEMPORARY_KEPT, sweep_temporary};

    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let layout = Layout::new(vec![monitor(1, 0, 800, 600)]).unwrap();
    // Large enough for an ordinary copy to place a DIB ahead of the bitmap.
    let rect = Rect {
        left: 30,
        top: 20,
        right: 750,
        bottom: 560,
    };
    let mut screen = filled(800, 600, [0, 0, 0, 255]);
    for row in &mut screen.bgra.as_chunks_mut::<{ 800 * 4 }>().0[20..560] {
        row.as_chunks_mut::<4>().0[30..750].fill([17, 91, 123, 255]);
    }
    let expected = filled(720, 540, [17, 91, 123, 255]);
    for save in [false, true] {
        let dir = scratch_dir("copy-file");
        let mut app = headless_app(&dir);
        let shots = dir.join("shots");
        app.settings.screenshots.folder = shots.to_string_lossy().into_owned();
        app.settings.screenshots.auto_save = save;
        app.settings.screenshots.sound = false;
        app.settings.screenshots.copied_toast = true;
        app.copy_image = Box::new(|_, _, _| panic!("the clipboard must never get a picture"));
        let (placed, read) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        Rc::get_mut(&mut app.png_copies).unwrap().place = Arc::new(move |paths, _| {
            placed
                .send((paths.to_vec(), std::thread::current().id()))
                .unwrap();
            wait.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            Ok(())
        });
        let frozen =
            Frozen::from_pictures(&renderer.device(), &layout, std::slice::from_ref(&screen))
                .unwrap();
        app.deliver(
            Region::Rect(rect),
            None,
            CaptureOutput::PngFile,
            frozen.into(),
            true,
            true,
        );
        app.poll_reading(true);
        let (paths, worker) = read.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_ne!(worker, std::thread::current().id());
        let [path] = paths.as_slice() else {
            panic!("expected exactly one file")
        };
        let folder = snip_ipc::temporary_recordings_folder(&app.data_dir);
        assert_eq!(path.parent(), Some(folder.as_path()));
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("Screenshot ")
        );
        assert_eq!(path.extension().unwrap(), "png");
        let bytes = std::fs::read(path).unwrap();
        assert!(snip_output::encode::decode_png(&bytes).unwrap() == expected);
        assert!(app.has_unsaved_picture());
        assert!(!finish_saves_for_session_end(Duration::ZERO));
        assert_eq!(app.next_waiting(), None);
        release.send(()).unwrap();
        app.png_copies.finish();
        app.saver = None;
        app.run_pending();
        assert!(finish_saves_for_session_end(Duration::ZERO));
        assert_eq!(app.next_waiting(), Some(Show::Toast));
        assert_eq!(
            app.waiting.toast,
            Some((
                rect,
                ToastSays::Say(snip_render::ToastKind::Done, "PNG file copied to clipboard")
            ))
        );
        assert_eq!(app.last.as_ref().unwrap().copy, CopyEnd::Copied);
        if save {
            let mut files = std::fs::read_dir(&shots).unwrap();
            let saved = files.next().unwrap().unwrap().path();
            assert!(files.next().is_none());
            assert!(
                snip_output::encode::decode_png(&std::fs::read(&saved).unwrap()).unwrap()
                    == expected
            );
            std::fs::write(saved, b"a later edit").unwrap();
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        } else {
            assert!(!shots.exists());
        }
        let later = std::time::SystemTime::now() + TEMPORARY_KEPT * 2;
        let sweep = |files: Vec<PathBuf>| {
            sweep_temporary(
                &folder,
                later,
                &Clipboard {
                    number: &|| 1,
                    files: &|| Some(files.clone()),
                },
            )
        };
        assert_eq!(sweep(paths.clone()), 0);
        assert!(path.is_file());
        assert_eq!(sweep(vec![]), 1);
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn png_file_copy_uses_the_cropped_rows() {
    let crop = Rect {
        left: 7,
        top: 11,
        right: 520,
        bottom: 1166,
    };
    let strip = Rect {
        top: 154,
        bottom: 168,
        ..crop
    };
    let black = filled(strip.width(), strip.height(), [0, 0, 0, 255]);
    let base = Arc::new(filled(531, 1170, [40, 20, 10, 128]));
    let rows = snip_output::save::EditedPicture::new(base, crop, vec![(strip, black)]).unwrap();
    let expected = rows.bitmap().unwrap();
    let input = SaveInput::Rows(Arc::new(rows));
    let fresh = png_copy_bytes(&input, || false).unwrap();
    assert!(fresh == snip_output::encode::encode_png_fast(&expected, || false).unwrap());
}

#[test]
fn png_file_copy_publishes_only_the_flattened_pixels_and_the_original_ticket() {
    let dir = scratch_dir("png-flat");
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let layout = Layout::new(vec![monitor(1, 0, 80, 60)]).unwrap();
    let area = Rect {
        left: 10,
        top: 12,
        right: 70,
        bottom: 54,
    };
    let mut doc = Document::new(layout.virtual_bounds().size());
    doc.add(snip_draw::Object::Redaction(snip_draw::Redaction {
        rect: rf(12.0, 14.0, 26.0, 22.0),
    }));
    doc.add(snip_draw::Object::Stroke(snip_draw::Stroke {
        points: vec![
            snip_geometry::PointF { x: 39.0, y: 33.0 },
            snip_geometry::PointF { x: 47.0, y: 33.0 },
        ]
        .into(),
        color: snip_draw::Color {
            r: 220,
            g: 10,
            b: 62,
            a: 255,
        },
        width: 5.0,
        highlighter: false,
    }));
    // Changing only hidden pixels must leave even the encoded bytes identical.
    let mut bytes = vec![];
    for secret in [0, 41, 255] {
        let mut image = filled(80, 60, [243, 244, 245, 255]);
        image.bgra[4 * (17 * 80 + 18)] = secret;
        image.bgra[0] = secret;
        let frozen = Frozen::from_pictures(&renderer.device(), &layout, &[image]).unwrap();
        let flat = flatten_frozen(&renderer, &frozen, &doc, &Region::Rect(area))
            .unwrap()
            .bitmap;
        assert_eq!(flat.size, area.size());
        assert_eq!(flat.pixel(33, 21), Some([62, 10, 220, 255]));
        let ticket = snip_output::ClipTicket::now();
        let (placed, receive) = mpsc::channel();
        place_png(
            &dir,
            None,
            SaveInput::Ready(Arc::new(flat.clone())),
            ticket,
            &move |paths, asked| {
                assert_eq!(ticket, asked);
                placed.send(std::fs::read(&paths[0]).unwrap()).unwrap();
                Ok(())
            },
        )
        .unwrap();
        let encoded = receive.try_recv().unwrap();
        assert!(snip_output::encode::decode_png(&encoded).unwrap() == flat);
        bytes.push(encoded);
    }
    assert!(bytes.windows(2).all(|pair| pair[0] == pair[1]));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_png_copy_and_pin_drag_clean_own_file_but_keep_replacements() {
    let dir = scratch_dir("png-drag-identity");
    for replaced in [false, true] {
        let path = dir.join("Design.png");
        let moved = path.with_extension("moved");
        let failed = place_png(
            &dir,
            Some("Design.jpg"),
            SaveInput::Ready(Arc::new(filled(12, 6, [255; 4]))),
            snip_output::ClipTicket::at_sequence(43),
            &move |files, _| {
                let file = &files[0];
                assert_eq!(file.file_name().unwrap(), "Design.png");
                if replaced {
                    std::fs::rename(file, file.with_extension("moved")).unwrap();
                    std::fs::write(file, b"replacement").unwrap();
                }
                Err(snip_output::ClipError::Busy)
            },
        );
        assert!(
            matches!(failed, Err(snip_output::ClipError::Busy)),
            "replaced={replaced}"
        );
        if replaced {
            assert!(moved.exists());
            assert_eq!(std::fs::read(path).unwrap(), b"replacement");
        } else {
            assert!(!path.exists(), "unmodified copy must be deleted");
        }
    }
    // Cancelled and failed pin drags never delete a replacement file.
    for outcome in [Ok(false), Err("cancelled")] {
        let sub = dir.join(if outcome.is_ok() { "cancel" } else { "error" });
        let moved = sub.join("Pin.moved");
        let mut dragged = None;
        let result = drag_png(&sub, Some("Pin.jpg"), b"png-bytes", |path| {
            dragged = Some(path.to_path_buf());
            std::fs::rename(path, &moved).unwrap();
            std::fs::write(path, b"replacement").unwrap();
            outcome
        })
        .unwrap();
        assert_eq!(result, outcome);
        assert_eq!(std::fs::read(&moved).unwrap(), b"png-bytes");
        assert_eq!(std::fs::read(dragged.unwrap()).unwrap(), b"replacement");
    }

    // Untouched cancelled pin drag removes its own file; dropped drag keeps it.
    let mut cancelled_path = None;
    assert_eq!(
        drag_png(&dir, Some("Gone.jpg"), b"temp", |path| {
            cancelled_path = Some(path.to_path_buf());
            Ok::<bool, ()>(false)
        })
        .unwrap(),
        Ok(false)
    );
    assert!(!cancelled_path.unwrap().exists());

    let mut dropped_path = None;
    assert_eq!(
        drag_png(&dir, Some("Kept.jpg"), b"kept", |path| {
            dropped_path = Some(path.to_path_buf());
            Ok::<bool, ()>(true)
        })
        .unwrap(),
        Ok(true)
    );
    assert_eq!(std::fs::read(dropped_path.unwrap()).unwrap(), b"kept");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn png_file_copy_errors_never_fall_back_to_a_picture() {
    use snip_output::ClipError;
    let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
    let layout = Layout::new(vec![monitor(1, 0, 40, 30)]).unwrap();
    let rect = layout.virtual_bounds();
    for case in ["busy", "newer", "unknown", "write", "flatten", "read"] {
        let dir = scratch_dir("copy-file-errors");
        let mut app = headless_app(&dir);
        app.settings.screenshots.auto_save = false;
        app.settings.screenshots.sound = false;
        app.settings.screenshots.copied_toast = false;
        app.copy_image = Box::new(|_, _, _| panic!("no picture fallback"));
        let (placed, read) = mpsc::channel();
        let copies = Rc::get_mut(&mut app.png_copies).unwrap();
        copies.place = Arc::new(move |paths, _| {
            placed.send(paths[0].clone()).unwrap();
            Err(match case {
                "busy" => ClipError::Busy,
                "newer" => ClipError::Newer,
                "unknown" => ClipError::Unknown,
                _ => panic!("no clipboard call expected"),
            })
        });
        if case == "write" {
            copies.folder = dir.join("blocked");
            std::fs::write(&copies.folder, b"not a directory").unwrap();
        }
        // No renderer on a headless overlay. Even a partially drawn picture must stay put.
        app.fail_read = case == "read";
        let drawing = (case == "flatten").then(|| blur_doc(rf(0.0, 0.0, 5.0, 5.0)));
        let frozen =
            Frozen::from_pictures(&renderer.device(), &layout, &[filled(40, 30, [100; 4])])
                .unwrap();
        app.deliver(
            Region::Rect(rect),
            drawing,
            CaptureOutput::PngFile,
            frozen.into(),
            true,
            true,
        );
        app.poll_reading(true);
        app.png_copies.finish();
        app.run_pending();
        if matches!(case, "write" | "flatten" | "read") {
            assert!(read.try_recv().is_err());
        } else {
            assert_eq!(read.try_recv().unwrap().exists(), case == "unknown");
        }
        if case == "newer" {
            assert!(app.waiting.toast.is_none());
        } else {
            assert_eq!(
                app.waiting.toast,
                Some((rect, copy_failed_toast())),
                "{case}"
            );
        }
        drop(app);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Automatic saves in one second take `(2)`, `(3)` and so on; none is numbered twice.
#[test]
fn concurrent_auto_saves_in_same_second_do_not_double_number() {
    let dir = app_test_path("same-second-race");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let when = LocalTime {
        year: 2026,
        month: 10,
        day: 25,
        hour: 2,
        minute: 30,
        second: 0,
    };
    let base_name = file_name(Kind::Screenshot, when, "png");
    // Pre-occupy the unnumbered file so every concurrent save races for `(2)`.
    std::fs::write(dir.join(&base_name), b"first").unwrap();

    let barrier = Arc::new(std::sync::Barrier::new(4));
    let mut handles = Vec::new();
    for i in 0..4u8 {
        let dir = dir.clone();
        let base_name = base_name.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let job = SaveJob {
                capture: u64::from(i) + 1,
                picture: SavePicture::Encode(
                    Arc::new(filled(4, 4, [i, 10, 20, 255])),
                    ImageFormat::Png,
                ),
                target: SaveTarget::Auto {
                    folder: dir,
                    name: base_name,
                },
                pin: Some(PinId(u64::from(i) + 1)),
            };
            save(job.picture, &job.target, job.pin, |_, _, _| {
                barrier.wait();
            })
        }));
    }

    let mut names: Vec<String> = handles
        .into_iter()
        .map(|h| match h.join().unwrap() {
            SaveOutcome::Saved(p) => p.file_name().unwrap().to_string_lossy().into_owned(),
            other => panic!("not saved: {other:?}"),
        })
        .collect();
    names.sort();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        names,
        vec![
            "Screenshot 2026-10-25 023000 (2).png",
            "Screenshot 2026-10-25 023000 (3).png",
            "Screenshot 2026-10-25 023000 (4).png",
            "Screenshot 2026-10-25 023000 (5).png",
        ]
    );
}
