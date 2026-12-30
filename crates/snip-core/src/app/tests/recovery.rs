use super::*;

fn saved(id: u64) -> SaveOutcome {
    SaveOutcome::Saved(PathBuf::from(format!("ok{id}.png")))
}

impl SaveProbe {
    fn fail_to_windows(&mut self, id: u64) -> Notice {
        self.app.on_saved(id, disk_full());
        self.app.show_waiting();
        let notice = self.notices.try_recv().unwrap();
        assert_eq!(notice.capture, id);
        assert!(matches!(notice.note, PreviewNote::SaveFailed { .. }));
        notice
    }

    fn click(&mut self, id: u64, click: Click) {
        self.app
            .on_notification(&crate::notify::launch_args(&self.app.session, id, click));
    }

    fn retry(&mut self, id: u64) {
        let (job, _pending) = self
            .jobs
            .try_recv()
            .expect("Save elsewhere must queue a write");
        assert_eq!(job.capture, id);
        assert!(matches!(job.target, SaveTarget::Exact(_)));
        let picture = match job.picture {
            SavePicture::Encode(b, _) => b,
            SavePicture::Notification(b, _) => b.get().unwrap(),
            _ => panic!("unexpected pin"),
        };
        assert!(*picture == filled(32, 24, [id as u8, 20, 30, 255]));
    }

    fn prepare_update(&mut self) -> snip_ipc::Reply {
        self.poll_install(true)
    }

    fn poll_install(&mut self, quit: bool) -> snip_ipc::Reply {
        // Run any previously refused request's delivery before waiting for
        // the IPC reply. It posts work only after answering the client.
        self.app.run_pending();
        let handle = self.app.handle();
        let pipe = snip_ipc::session_pipe_name(Some(&self.dir)).unwrap();
        let _server = snip_ipc::Server::listen_with_client::<snip_ipc::CoreProtocol>(
            &pipe,
            move |r, peer| crate::ipc_server::answer_client(&handle, r, peer),
        )
        .unwrap();
        let answer = std::thread::spawn(move || {
            snip_ipc::send(
                &pipe,
                &snip_ipc::Request::PrepareUpdate {
                    quit,
                    sent: snip_ipc::update::counter(),
                },
                2000,
            )
            .unwrap()
        });
        loop {
            let event = self
                .app
                .events
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            if let Event::Call(f) = event {
                f(&mut self.app);
                break;
            }
        }
        answer.join().unwrap()
    }
}

#[test]
fn successive_failures_preserve_the_first_card_until_a_real_dismissal() {
    for style in [Notification::Card, Notification::Windows] {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.notification = style;
        let first = p.copy(1);
        p.copy(2);
        p.app.on_saved(1, disk_full());
        p.expect_first_error();
        p.app.on_saved(2, disk_full());
        p.app.show_waiting();
        assert!(
            first.upgrade().is_some(),
            "replacing card 1 discarded its picture"
        );
        if style == Notification::Windows {
            assert_eq!(p.notices.try_recv().unwrap().capture, 2);
        }
        p.app.on_preview(1, PreviewAction::SaveElsewhere);
        p.retry(1);
        p.app.on_saved(1, saved(1));
        assert!(first.upgrade().is_none());
    }
}

#[test]
fn windows_save_elsewhere_reports_a_second_failure_and_retries_the_same_picture() {
    let mut p = SaveProbe::new();
    let first = p.copy(1);
    drop(p.fail_to_windows(1));
    p.click(1, Click::SaveElsewhere);
    p.retry(1);
    p.app.on_saved(1, disk_full());
    p.expect_first_error();
    p.app.on_preview(1, PreviewAction::SaveElsewhere);
    p.retry(1);
    p.app.on_saved(1, saved(1));
    assert!(first.upgrade().is_none());
    p.expect_no_more();
}

impl SaveProbe {
    fn blocked_folder(&self) -> PathBuf {
        let path = self.dir.join("blocked");
        std::fs::write(&path, b"file").unwrap();
        path
    }

    fn ordinary_editor_before_failure(&mut self) {
        self.app.settings.screenshots.auto_copy_edits = false;
        self.app.settings.screenshots.preview = true;
        self.app.settings.screenshots.folder = self.blocked_folder().to_string_lossy().into_owned();
        self.app.instant_delivery = Some(InstantRequest::new(Some(23), 1));
        self.start_copy(1, CaptureOutput::Image);
        self.app.show_waiting();
        self.app.show_waiting();
        drop(self.notices.try_recv().unwrap());
        self.click(1, Click::Open);
    }

    /// Edit from the ordinary banner while the automatic writer is pending.
    fn ordinary_editor_at_failure(&mut self, save_edit: bool) {
        self.ordinary_editor_before_failure();
        self.app.editors[0].mark_modified_for_tests();
        if save_edit {
            self.write_edit(1);
        }
        self.write_job(false);
        self.app.show_waiting();
        self.notices
            .try_recv()
            .unwrap()
            .receipt
            .take()
            .unwrap()
            .submitted();
        assert!(self.app.waiting.recovery.get(1).is_some());
    }

    fn write_job(&mut self, success: bool) {
        let (job, pending) = self.jobs.try_recv().unwrap();
        let answer = save(job.picture, &job.target, job.pin, |id, png, thumb| {
            self.app.pin_png_made(id, png, thumb);
        });
        drop(pending);
        assert_eq!(matches!(answer, SaveOutcome::Saved(_)), success);
        self.app.on_saved(job.capture, answer);
    }

    fn enable_hidden_pins(&mut self) {
        self.app.settings.screenshots.auto_copy_edits = false;
        self.app.settings.screenshots.pins = true;
        self.app.settings.screenshots.copied_toast = false;
        self.app.pins = PinManager::new(PinOptions {
            show: false,
            animate: Some(false),
        });
    }

    fn hidden_pin(&mut self) -> PinId {
        self.enable_hidden_pins();
        self.app.settings.screenshots.notification = Notification::Card;
        self.app
            .pins
            .pin_bitmap(
                &self.renderer,
                &filled(32, 24, [1, 20, 30, 255]),
                Point { x: 0, y: 0 },
            )
            .unwrap()
    }

    fn pin_snapshot(&mut self) -> PinId {
        let before = self.app.pins.ids();
        self.app.pin_from_editor(0);
        let pin = self
            .app
            .pins
            .ids()
            .into_iter()
            .find(|id| !before.contains(id))
            .unwrap();
        let limit = Instant::now() + Duration::from_secs(5);
        while self.app.pins.png(pin).is_none() {
            assert!(Instant::now() < limit);
            self.app.run_pending();
            self.app.wait_messages(5);
        }
        pin
    }

    fn use_software_renderer(&mut self) {
        let renderer = Rc::new(Renderer::new(snip_render::Backend::Software).unwrap());
        self.app.device_generation = renderer.generation();
        self.app.renderer = Some(renderer);
    }

    fn queue_pin_write(&mut self, pin: PinId, path: PathBuf) {
        let png = self.app.pins.png(pin).unwrap();
        self.app
            .save_pin_to(pin, png, path, ImageFormat::Png, Rect::default());
    }
}

#[test]
fn quit_counts_the_open_pin_when_its_only_write_fails() {
    for reply_first in [true, false] {
        let mut p = SaveProbe::new();
        let pin = p.hidden_pin();
        p.app.settings.screenshots.auto_save = false;
        p.app.pin_delivery = Some(pin);
        p.start_copy(1, CaptureOutput::Image);
        while p.app.pins.png(pin).is_none() {
            let event = p.app.events.recv_timeout(Duration::from_secs(5)).unwrap();
            p.app.handle_event(event);
        }
        p.app.saver = None; // Use the real worker and process its reply on either side of Quit.
        let path = p.blocked_folder().join("pin.png");
        p.queue_pin_write(pin, path.clone());
        if !reply_first {
            p.app.on_command(Command::Quit);
            assert!(p.app.unsaved_round.is_some() && !p.app.quit);
        }
        while !p.app.pin_saves.is_empty() {
            let event = p.app.events.recv_timeout(Duration::from_secs(5)).unwrap();
            p.app.handle_event(event);
        }
        if reply_first {
            p.app.on_command(Command::Quit);
        }
        p.app.serve_editors();
        assert!(!path.exists() && p.app.pins.ids() == [pin]);
        assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
        assert!(!p.app.quit && p.app.unsaved_round.is_none());
        assert_eq!(p.cards.try_recv().unwrap().0, 1);
        p.expect_no_more();
    }
}

#[test]
fn saving_the_plain_pin_cannot_release_a_failed_redacted_pin() {
    for failed_first in [false, true] {
        let mut p = SaveProbe::new();
        p.enable_hidden_pins();
        p.use_software_renderer();
        p.ordinary_editor_before_failure();
        if failed_first {
            p.write_job(false);
        }
        let plain = p.pin_snapshot();
        p.app.editors[0].mark_modified_for_tests();
        let edited = p.pin_snapshot();
        if !failed_first {
            p.write_job(false);
        }
        assert!(p.app.waiting.recovery.get(1).is_some());
        assert!(!p.app.editors[0].ask_close());
        p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Discard);
        p.app.run_pending();
        assert!(p.app.editors.is_empty() && p.app.waiting.recovery.pending.is_empty());

        let id = p.app.pins.picture_id(edited);
        let png = p.app.pins.png(edited).unwrap();
        let expected = snip_output::encode::decode_png(&png).unwrap();
        let weak = Arc::downgrade(&png);
        drop(png);
        p.queue_pin_write(edited, p.blocked_folder().join("edited.png"));
        p.app.pins.close(edited);
        p.app.run_pending();
        p.write_job(false);
        assert!(p.app.waiting.recovery.get(id).is_some());
        let dest = p.dir.join("plain.png");
        p.queue_pin_write(plain, dest.clone());
        p.write_job(true);
        p.app.pins.close(plain); // Replace the one-slot closed-pin backup.
        p.app.run_pending();
        let saved = snip_output::encode::decode_png(&std::fs::read(dest).unwrap()).unwrap();
        assert!(saved == filled(32, 24, [1, 20, 30, 255]) && saved != expected);
        assert!(weak.upgrade().is_some());
        let kept = &p.app.waiting.recovery.get(id).unwrap().source;
        assert!(*kept.picture().get().unwrap() == expected);
        assert!(matches!(
            p.poll_install(false),
            snip_ipc::Reply::Refused { .. }
        ));
        p.app.on_command(Command::Quit);
        assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
        assert!(!p.app.quit);
    }
}

#[test]
fn quit_leaves_a_closed_editors_png_copy_to_shutdown() {
    let mut p = SaveProbe::new();
    let (ready, entered) = mpsc::channel();
    let (go, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    Rc::get_mut(&mut p.app.png_copies).unwrap().place = Arc::new(move |paths, _| {
        let bytes = std::fs::read(&paths[0]).unwrap();
        assert!(
            snip_output::encode::decode_png(&bytes).unwrap() == filled(32, 24, [1, 20, 30, 255])
        );
        ready.send(()).unwrap();
        gate.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Ok(())
    });
    p.app.settings.screenshots.auto_copy_edits = false;
    p.app.settings.screenshots.preview = true;
    for id in 1..=2 {
        p.copy(id);
        drop(p.notices.try_recv().unwrap());
        p.app.on_saved(id, saved(id));
        p.click(id, Click::Open);
    }
    p.app.editors[0].copy_file_for_tests();
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(p.app.editors[0].ask_close());
    p.app.run_pending();
    assert_eq!(p.app.editors.len(), 1);
    assert!(
        p.app.has_unsaved_picture(),
        "Install still waits for the copy"
    );
    p.app.on_command(Command::Quit);
    go.send(()).unwrap();
    assert!(p.app.quit && p.app.unsaved_round.is_none());
    drop(p);
    assert!(finish_saves_for_session_end(Duration::ZERO));
}

#[test]
fn cancel_or_install_retries_a_card_after_a_transient_failure() {
    for install in [false, true] {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.notification = Notification::Card;
        p.copy(1);
        p.app.on_saved(1, disk_full());
        let working = p.app.test_cards.take();
        p.app.show_waiting();
        p.app.show_waiting();
        p.app.toast_ended();
        assert_eq!(
            p.app.toasts_said.pop(),
            Some(crate::editor_window::SAVE_FAILED)
        );
        assert_eq!(
            p.app.waiting.recovery.get(1).unwrap().offer,
            Offer::Deferred
        );
        p.app.test_cards = working;
        if install {
            assert!(matches!(
                p.poll_install(false),
                snip_ipc::Reply::Refused { .. }
            ));
            p.app.run_pending();
            assert!(p.app.waiting.recovery.questions.is_empty());
        } else {
            p.app.on_command(Command::Quit);
            assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
        }
        assert!(!p.app.quit && p.app.unsaved_round.is_none());
        p.expect_first_error();
        p.app.waiting.recovery.card_action.take().unwrap()(PreviewAction::Dismissed);
        p.app.run_pending();
        assert_eq!(p.poll_install(false), snip_ipc::Reply::Ok);
    }
}

#[test]
fn erase_all_and_undo_both_save_the_original_before_failure() {
    for undo in [true, false] {
        let mut p = SaveProbe::new();
        p.ordinary_editor_before_failure();
        let editor = &p.app.editors[0];
        editor.mark_modified_for_tests();
        editor.remove_mark_for_tests(undo);
        let path = p.dir.join("original.png");
        let (go, gate) = mpsc::channel();
        editor.save_slowly_for_tests(&path, gate);
        editor.mark_modified_for_tests(); // The document has changed by the time the reply arrives.
        go.send(()).unwrap();
        assert!(editor.settle_saves());
        let bytes = std::fs::read(path).unwrap();
        assert!(
            snip_output::encode::decode_png(&bytes).unwrap() == filled(32, 24, [1, 20, 30, 255])
        );
        editor.remove_mark_for_tests(true);
        assert!(editor.ask_close());
        p.app.serve_editors();
        p.write_job(false);
        assert!(p.app.waiting.recovery.pending.is_empty());
        assert_eq!(p.poll_install(false), snip_ipc::Reply::Ok);
        p.app.on_command(Command::Quit);
        assert!(p.app.quit && p.app.waiting.recovery.questions.is_empty());
    }
}

#[test]
fn one_question_with_crop_open_on_an_early_edit() {
    let mut p = SaveProbe::new();
    p.ordinary_editor_at_failure(true);
    p.app.editors[0].start_crop_for_tests();
    assert!(p.app.editors[0].blocks_update());
    assert!(!p.app.editors[0].needs_save_on_exit());
    let hwnd = p.app.hwnd;
    let pop = |msg: &mut MSG| {
        // SAFETY: only this test's own Core window's mailbox wake.
        unsafe { PeekMessageW(msg, Some(hwnd), WM_SNIP_WAKE, WM_SNIP_WAKE, PM_REMOVE) }.as_bool()
    };
    let mut msg = MSG::default();
    for _ in 0..64 {
        if !pop(&mut msg) {
            break;
        }
    }
    assert!(!pop(&mut msg));
    p.app.on_command(Command::Quit);
    for _ in 0..32 {
        if !pop(&mut msg) {
            break;
        }
        p.app.handle_message(&msg);
    }
    assert!(!pop(&mut msg), "Quit rescheduled itself without progress");
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
    assert!(!p.app.quit && p.app.unsaved_round.is_none());
    assert_eq!(p.app.editors.len(), 1);
    assert!(p.app.waiting.recovery.get(1).is_some());
}

#[test]
fn one_question_when_discarding_an_editor_opened_before_failure() {
    for click in [true, false] {
        let mut p = SaveProbe::new();
        p.ordinary_editor_at_failure(false);
        if click {
            p.click(1, Click::Open);
        }
        assert_eq!(p.app.editors.len(), 1);
        p.app.on_command(Command::Quit);
        p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Discard);
        p.app.serve_editors();
        assert!(p.app.quit && p.app.editors.is_empty());
        assert!(p.app.waiting.recovery.questions.is_empty());
        assert!(p.app.waiting.recovery.pending.is_empty());
    }
}

#[test]
fn one_question_cancel_then_save_has_no_sibling_blocking_install() {
    let mut p = SaveProbe::new();
    p.ordinary_editor_at_failure(true);
    p.app.on_command(Command::Quit);
    assert_eq!(p.app.editors.len(), 1);
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
    assert!(!p.app.quit && p.app.unsaved_round.is_none());
    p.click(1, Click::Open);
    p.expect_no_more();
    p.write_edit(1);
    assert!(p.app.waiting.recovery.pending.is_empty());
    assert_eq!(p.poll_install(false), snip_ipc::Reply::Ok);
    p.app.on_command(Command::Quit);
    assert!(p.app.quit);
}

#[test]
fn one_question_pin_or_its_editor_can_save_the_same_picture() {
    for auto in [true, false] {
        for from_editor in [true, false] {
            let mut p = SaveProbe::new();
            let pin = p.hidden_pin();
            let expected = filled(32, 24, [1, 20, 30, 255]);
            let blocked = p.blocked_folder();
            if auto {
                p.app.settings.screenshots.folder = blocked.to_string_lossy().into_owned();
                p.app.pin_delivery = Some(pin);
                p.start_copy(1, CaptureOutput::Image);
            } else {
                let png = Arc::new(snip_output::encode_png(&expected));
                p.app.pins.set_png(pin, png);
                p.queue_pin_write(pin, blocked.join("file.png"));
            }
            p.write_job(false);
            p.app.show_waiting();
            assert_eq!(p.cards.try_recv().unwrap().0, p.app.pins.picture_id(pin));
            assert!(p.toasts.try_recv().is_err());
            let file = if from_editor {
                p.app.pin_request(pin, PinRequest::Edit);
                while p.app.editors.is_empty() {
                    let event = p.app.events.recv_timeout(Duration::from_secs(5)).unwrap();
                    p.app.handle_event(event);
                }
                assert!(!p.app.waiting.recovery.card_open());
                p.write_from_editor(0, 1);
                assert!(p.app.editors[0].ask_close());
                p.app.serve_editors();
                p.dir.join("editor-1.png")
            } else {
                let file = p.dir.join("file.png");
                p.queue_pin_write(pin, file.clone());
                p.write_job(true);
                file
            };
            let disk = snip_output::encode::decode_png(&std::fs::read(file).unwrap()).unwrap();
            assert!(disk == expected);
            p.app.close_all_pins();
            p.app.run_pending();
            assert_eq!(p.app.pins.count(), 0);
            assert!(p.app.editors.is_empty());
            assert!(p.app.waiting.recovery.pending.is_empty());
            assert_eq!(p.poll_install(false), snip_ipc::Reply::Ok);
            p.app.on_command(Command::Quit);
            assert!(p.app.quit);
        }
    }
}

#[test]
fn closing_an_unchanged_editor_returns_the_card_without_a_question() {
    let mut p = SaveProbe::new();
    let first = p.open_failed_capture();
    p.app.settings.screenshots.preview_errors = false;
    p.expect_no_more();
    assert!(p.app.editors[0].ask_close());
    p.app.serve_editors();
    p.expect_first_error();
    assert!(first.upgrade().is_some() && p.app.editors.is_empty());
    p.app.on_preview(1, PreviewAction::Dismissed);
    assert!(first.upgrade().is_none());
}

#[test]
fn a_manual_dismissal_cannot_discard_a_later_attempt() {
    for editor in [false, true] {
        let mut p = SaveProbe::new();
        let picture = p.copy(1);
        let dismissed = p.fail_to_windows(1).receipt.take().unwrap().callback();
        if editor {
            p.click(1, Click::Open);
            let (send, gate) = mpsc::channel();
            let path = p.blocked_folder().join("retry.png");
            p.app.editors[0].save_slowly_for_tests(&path, gate);
            dismissed(true);
            p.app.run_pending();
            send.send(()).unwrap();
            assert!(!p.app.editors[0].settle_saves());
        } else {
            p.click(1, Click::SaveElsewhere);
            p.retry(1);
            p.app.on_saved(1, disk_full());
            dismissed(true);
            p.app.run_pending();
            p.expect_first_error();
        }
        assert!(p.app.waiting.recovery.get(1).is_some() && picture.upgrade().is_some());
    }
}

#[test]
fn one_question_install_honours_a_manual_windows_dismissal_in_flight() {
    for delayed in [false, true] {
        let mut p = SaveProbe::new();
        let picture = p.copy(1);
        let dismissed = p.fail_to_windows(1).receipt.take().unwrap().callback();
        if delayed {
            assert!(matches!(
                p.poll_install(false),
                snip_ipc::Reply::Refused { .. }
            ));
        }
        assert_eq!(p.app.waiting.recovery.get(1).unwrap().offer, Offer::Windows);
        assert!(p.withdrawn.try_recv().is_err());
        dismissed(true);
        p.app.run_pending();
        assert_eq!(p.withdrawn.try_recv().unwrap(), 1);
        assert!(picture.upgrade().is_none() && !p.app.waiting.recovery.card_open());
        assert_eq!(p.prepare_update(), snip_ipc::Reply::Ok);
    }
}

#[test]
fn prepare_update_cannot_cancel_a_queued_failure() {
    let mut p = SaveProbe::new();
    let (queue, drain) = crate::notify::held_queue();
    p.app.notifier = Some(queue);
    p.copy(1);
    p.app.on_saved(1, disk_full());
    assert!(p.app.has_unsaved_picture());
    p.app.show_waiting();
    assert_eq!(
        p.prepare_update(),
        snip_ipc::Reply::Refused {
            reason: snip_ipc::update::UNSAVED.into()
        }
    );
    assert!(!p.app.quit_requested());
    assert_eq!(drain().len(), 1);
}

#[test]
fn quit_asks_about_the_failure_waiting_behind_a_newer_card() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    p.app.settings.screenshots.preview = true;
    let first = p.copy(1);
    p.cards.try_recv().unwrap();
    p.copy(2);
    p.cards.try_recv().unwrap();
    p.app.on_saved(1, disk_full());
    p.app.on_saved(2, saved(2));
    p.expect_no_more();
    p.app.on_command(Command::Quit);
    assert!(!p.app.quit_requested());
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
    assert!(p.app.editors.is_empty() && p.app.unsaved_round.is_none());
    assert!(first.upgrade().is_some() && p.app.has_unsaved_picture());
}

#[test]
fn ordinary_history_cannot_withdraw_a_queued_failure() {
    let mut p = SaveProbe::new();
    let (queue, drain) = crate::notify::held_queue();
    p.app.notifier = Some(queue);
    p.app.settings.screenshots.preview = true;
    p.copy(1);
    p.app.on_saved(1, disk_full());
    p.app.show_waiting();
    for id in 2..=4 {
        p.copy(id);
        p.app.on_saved(id, saved(id));
    }
    let failures = drain()
        .into_iter()
        .filter(|n| matches!(n.note, PreviewNote::SaveFailed { .. }))
        .collect::<Vec<_>>();
    assert_eq!(
        failures.len(),
        1,
        "Windows must still have the pending error"
    );
    p.app
        .on_notification_returned(failures.into_iter().next().unwrap());
    p.expect_first_error();
}

/// Independent ledger of writes requested, pictures owed and offers actually
/// observed at the two UI sinks. Replaying a seed needs no clock or desktop.
#[test]
fn failed_save_model() {
    use std::collections::{BTreeMap, BTreeSet};

    let mut edited = false;
    let mut edited_on_close = false;
    for seed in 1..=16u64 {
        eprintln!("recovery seed {seed}");
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.auto_copy_edits = false;
        let mut rng = seed;
        let mut next = || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            (rng >> 32) as usize
        };
        let mut writes = Vec::new();
        let mut owed = BTreeSet::new();
        let mut pictures = BTreeMap::new();
        let mut notices: BTreeMap<u64, Notice> = BTreeMap::new();
        let mut former_notices = BTreeSet::new();
        let mut card = None;
        let mut checked_update = false;
        // Start two traces in an editor opened from a card. Its first
        // action saves the edit directly or through the close question.
        let from_card = seed <= 2;
        let with_pin = matches!(seed, 3 | 6);
        let mut edited_pin = None;
        let mut questions = 0;
        if from_card {
            pictures.insert(1, p.open_failed_capture());
            owed.insert(1);
        } else if with_pin {
            p.use_software_renderer();
            let pin = p.hidden_pin();
            assert_eq!(pin, PinId(1));
            pictures.insert(1, p.deliver(1, CaptureOutput::Image, true));
            p.app.pins.set_png(
                pin,
                Arc::new(snip_output::encode_png(&filled(32, 24, [1, 20, 30, 255]))),
            );
            if seed == 3 {
                p.app.on_saved(1, disk_full());
            } else {
                p.app.on_saved(1, saved(1));
                p.queue_pin_write(pin, p.blocked_folder().join("pin.png"));
                p.write_job(false);
            }
            owed.insert(1);
        } else if seed % 4 < 2 {
            // Both answers are read late. Only an edit already on disk
            // leaves the original in the ledger.
            let before = seed % 4 == 0;
            pictures.insert(1, p.edit_around_failure(before));
            if before {
                owed.insert(1);
            }
        }
        for step in 0..96 {
            let action = if from_card && step == 0 {
                25
            } else if with_pin && step < 7 {
                [28, 31, 27, 15, 32, 29, 30][step]
            } else {
                next() % 28
            };
            match action {
                0..=2 | 16 | 17 => {
                    let id = p.app.next_capture;
                    let output = if action == 17 {
                        card = None;
                        CaptureOutput::SaveAs
                    } else {
                        CaptureOutput::Image
                    };
                    pictures.insert(id, p.deliver(id, output, action == 16));
                    writes.push(id);
                }
                3..=7 | 22 if !writes.is_empty() => {
                    let id = writes.swap_remove(next() % writes.len());
                    if action == 4 || action == 22 {
                        p.app.on_saved(id, saved(id));
                        owed.remove(&id);
                    } else {
                        owed.insert(id);
                        p.app.on_saved(id, disk_full());
                    }
                }
                8 if !notices.is_empty() => {
                    let id = *notices.keys().nth(next() % notices.len()).unwrap();
                    let mut n = notices.remove(&id).unwrap();
                    former_notices.insert(id);
                    match next() % 5 {
                        0 => p.app.on_notification_returned(n),
                        1 if n.receipt.is_some() => drop(n), // withdrawn before submission
                        1 => p.app.windows_failure_ended(id, false), // hidden after submission
                        2 => {
                            if let Some(mut receipt) = n.receipt.take() {
                                receipt.submitted();
                            }
                            notices.insert(id, n);
                        }
                        3 => {
                            if let Some(mut receipt) = n.receipt.take() {
                                receipt.submitted();
                            }
                            p.app.windows_failure_ended(id, true);
                            owed.remove(&id);
                            p.click(id, Click::SaveElsewhere);
                            assert!(p.jobs.try_recv().is_err());
                        }
                        _ => {
                            p.click(id, Click::SaveElsewhere);
                            p.retry(id);
                            p.click(id, Click::SaveElsewhere);
                            assert!(p.jobs.try_recv().is_err());
                            writes.push(id);
                        }
                    }
                    p.app.run_pending();
                }
                9..=10 if card.is_some() => {
                    let id = card.take().unwrap();
                    if action == 9 {
                        p.app.on_preview(id, PreviewAction::SaveElsewhere);
                        p.retry(id);
                        writes.push(id);
                    } else {
                        // Only the cross dismisses the card.
                        p.app.on_preview(id, PreviewAction::Dismissed);
                        owed.remove(&id);
                    }
                }
                11 if card.is_some() => {
                    let f = p.app.waiting.recovery.get(card.unwrap()).unwrap();
                    let _card = Preview::paint_for_tests(
                        &p.renderer,
                        f.source.picture(),
                        f.note.clone(),
                        Box::new(|_| panic!("the stay expired")),
                    );
                }
                12 => {
                    let lock = p.app.locked != Some(true);
                    if lock {
                        card = None;
                    }
                    p.app.session_locked = if lock { || Some(true) } else { || Some(false) };
                    p.app.set_locked(lock);
                }
                13 => {
                    p.app.settings.screenshots.notification = if next() % 2 == 0 {
                        Notification::Windows
                    } else {
                        Notification::Card
                    };
                    p.app.settings.screenshots.preview_errors = next() % 3 != 0;
                }
                14 if card.is_some() => {
                    // A recording takes the window without a click or timeout.
                    p.app.show_clip_card(
                        CLIP_IDS,
                        ClipNotice::Message {
                            title: "Recording stopped",
                            line: "Disk full",
                        },
                        false,
                    );
                    card = None;
                    p.app.on_clip_card(CLIP_IDS, PreviewAction::Dismissed);
                }
                15 if !checked_update && !owed.is_empty() => {
                    assert_eq!(
                        p.prepare_update(),
                        snip_ipc::Reply::Refused {
                            reason: snip_ipc::update::UNSAVED.into()
                        }
                    );
                    checked_update = true;
                }
                18 if card.is_some() => {
                    for reason in [
                        CloseReason::DisplayOff,
                        CloseReason::SessionDisconnected,
                        CloseReason::Suspending,
                    ] {
                        p.app.handle_event(Event::CloseOverlay(reason));
                    }
                    p.app.handle_event(Event::Back(CloseReason::Suspending));
                    p.app
                        .handle_event(Event::Back(CloseReason::SessionDisconnected));
                    p.app.show_waiting();
                    assert!(
                        !p.app.waiting.recovery.card_open(),
                        "a hidden timeout could lose the card"
                    );
                    card = None;
                    p.app.handle_event(Event::DisplayOn);
                }
                19 if card.is_some() => {
                    let path = p.app.test_save_elsewhere.take();
                    p.app
                        .on_preview(card.take().unwrap(), PreviewAction::SaveElsewhere);
                    assert!(p.jobs.try_recv().is_err());
                    p.app.test_save_elsewhere = path;
                }
                20 if card.is_some() => {
                    let id = p.app.next_capture;
                    p.app.settings.screenshots.preview = true;
                    p.app.settings.screenshots.notification = Notification::Card;
                    pictures.insert(id, p.copy(id));
                    writes.push(id);
                    assert_eq!(p.cards.try_recv().unwrap(), (id, PreviewNote::None));
                    p.app.on_preview(id, PreviewAction::Dismissed);
                    p.app.settings.screenshots.preview = false;
                    card = None;
                }
                21 if card.is_some() => {
                    card = None;
                    let old = p.app.waiting.recovery.card_action.take().unwrap();
                    p.app.waiting.recovery.interrupt();
                    if next() % 2 == 0 {
                        p.app.waiting.retry_delivery();
                    }
                    // A close already posted by the old window arrives after reissue.
                    p.app.show_waiting();
                    old(PreviewAction::Dismissed);
                    p.app.run_pending();
                }
                23 if card.is_some() => {
                    let id = card.unwrap();
                    if matches!(
                        p.app.waiting.recovery.get(id).unwrap().source.picture(),
                        crate::notify::Picture::Whole(_)
                    ) {
                        // An open during shutdown is refused by open_editor_while.
                        p.app.quit = true;
                        p.app.on_preview(id, PreviewAction::Open);
                        p.app.quit = false;
                        card = None;
                    }
                }
                24 if card.is_some() => {
                    // The Windows Open was already on its way when the card appeared.
                    let id = card.take().unwrap();
                    p.click(id, Click::Open);
                    p.finish_open(id);
                    assert!(p.app.editors.iter().any(|e| e.capture_id() == Some(id)));
                }
                25 | 26 if !p.app.editors.is_empty() && p.app.locked != Some(true) => {
                    let id = p.app.editors[0].capture_id().unwrap();
                    match (action, seed % 3) {
                        (25, 0) => {
                            p.write_from_editor(0, id);
                            assert!(p.app.editors[0].ask_close());
                        }
                        (25, 1) => {
                            p.app.editors[0].mark_modified_for_tests();
                            p.write_edit(id);
                            assert!(p.app.editors[0].ask_close());
                            edited = true;
                        }
                        (25, _) => {
                            p.app.editors[0].mark_modified_for_tests();
                            assert!(!p.app.editors[0].ask_close());
                            p.app.editors[0].save_on_close_for_tests(&p.dir.join("edited.png"));
                            p.check_edit(id);
                            edited_on_close = true;
                        }
                        _ => {
                            p.app.editors[0].mark_modified_for_tests();
                            assert!(!p.app.editors[0].ask_close());
                            p.app.editors[0]
                                .answer_question_for_tests(snip_win::CloseChoice::Discard);
                        }
                    }
                    p.app.serve_editors();
                    owed.remove(&id);
                }
                27 if !owed.is_empty() && writes.is_empty() && p.app.locked != Some(true) => {
                    // Cancel the one question. The set owed cannot change.
                    p.app.on_command(Command::Quit);
                    questions += 1;
                    assert_eq!(
                        p.app.waiting.recovery.questions.last(),
                        Some(&(owed.len(), LossAction::Quit))
                    );
                    assert!(p.app.unsaved_round.is_none());
                }
                28 => {
                    for count in 1..=2 {
                        p.app.pin_request(PinId(1), PinRequest::Edit);
                        while p.app.editors.len() < count {
                            let event = p.app.events.recv_timeout(Duration::from_secs(5)).unwrap();
                            p.app.handle_event(event);
                        }
                    }
                    assert!(p.app.editors.iter().all(|e| e.capture_id() == Some(1)));
                }
                29 => {
                    p.app.run_pending();
                    assert!(p.app.editors[0].ask_close());
                    p.app.serve_editors();
                    assert_eq!(p.app.editors.len(), 1);
                    assert!(p.cards.try_recv().is_err());
                    if seed == 3 {
                        p.write_from_editor(0, 1);
                        owed.remove(&1);
                    } else {
                        p.queue_pin_write(PinId(1), p.dir.join("pin.png"));
                        let job = p.jobs.try_recv().unwrap().0;
                        p.app.on_saved(job.capture, disk_full());
                        assert_eq!(p.app.waiting.recovery.pending.len(), 1);
                    }
                }
                30 => {
                    p.app.close_all_pins();
                    assert!(p.app.editors[0].ask_close());
                    p.app.run_pending();
                }
                31 => {
                    p.app.editors[0].mark_modified_for_tests();
                    let pin = p.pin_snapshot();
                    p.app.editors[0].remove_mark_for_tests(true);
                    let id = p.app.pins.picture_id(pin);
                    let png = p.app.pins.png(pin).unwrap();
                    let pixels = snip_output::encode::decode_png(&png).unwrap();
                    assert!(pixels != filled(32, 24, [1, 20, 30, 255]));
                    p.queue_pin_write(pin, p.blocked_folder().join("edited.png"));
                    p.write_job(false);
                    assert!(owed.insert(id), "different pinned pixels shared an id");
                    edited_pin = Some((pin, id, pixels));
                }
                32 => {
                    let (pin, id, _) = edited_pin.take().unwrap();
                    assert_eq!(card.take(), Some(id));
                    p.queue_pin_write(pin, p.dir.join("edited-pin.png"));
                    p.write_job(true);
                    owed.remove(&id);
                }
                _ => {}
            }
            p.app.show_waiting();
            // Install can withdraw a Windows offer on a later mailbox turn.
            // Observe that before checking the local replacement.
            for id in p.withdrawn.try_iter() {
                if notices.remove(&id).is_some() {
                    former_notices.insert(id);
                }
            }
            for n in p.notices.try_iter() {
                assert_ne!(p.app.locked, Some(true));
                let id = n.capture;
                assert!(owed.contains(&id) && card != Some(id));
                assert!(notices.insert(id, n).is_none(), "duplicated Windows offer");
            }
            for (id, note) in p.cards.try_iter() {
                assert_ne!(p.app.locked, Some(true));
                assert!(matches!(note, PreviewNote::SaveFailed { .. }));
                assert!(
                    owed.contains(&id) && !notices.contains_key(&id),
                    "seed {seed}, step {step}, action {action}, card {id}"
                );
                assert!(card.replace(id).is_none(), "duplicated card");
            }
            if let Some(id) = card
                && former_notices.remove(&id)
            {
                p.click(id, Click::SaveElsewhere);
                assert!(
                    p.jobs.try_recv().is_err(),
                    "Windows took a local card's place"
                );
            }
            let recovery = &p.app.waiting.recovery;
            let ids: BTreeSet<_> = recovery.pending.iter().map(|f| f.source.id).collect();
            assert_eq!(ids, owed, "seed {seed}, step {step}, action {action}");
            assert_eq!(
                recovery.questions.len(),
                questions,
                "a second question on one Quit"
            );
            assert_eq!(recovery.pending.len(), owed.len());
            assert!(!p.app.quit_requested());
            if !owed.is_empty() {
                assert!(p.app.has_unsaved_picture());
            }
            for (i, f) in recovery.pending.iter().enumerate() {
                let id = f.source.id;
                if i + crate::notify::KEPT < recovery.pending.len() {
                    assert!(matches!(
                        f.source.picture(),
                        crate::notify::Picture::Decode(_)
                    ));
                }
                assert_eq!(matches!(f.offer, Offer::Card(_)), card == Some(id));
                assert_eq!(f.offer == Offer::Windows, notices.contains_key(&id));
                assert_eq!(f.saving, writes.contains(&id));
                let picture = f.source.picture().get().unwrap();
                if let Some((_, edited_id, pixels)) = &edited_pin
                    && id == *edited_id
                {
                    assert!(*picture == *pixels);
                } else {
                    assert!(*picture == filled(32, 24, [id as u8, 20, 30, 255]));
                }
            }
            pictures.retain(|id, picture| {
                let needed = writes.contains(id) || owed.contains(id);
                assert!(
                    needed || picture.upgrade().is_none(),
                    "retained finished capture {id} at step {step}, action {action}, last {:?}, card {}, locked {:?}",
                    p.app.last.as_ref().map(|l| l.id), p.app.waiting.card, p.app.locked
                );
                needed
            });
            let presented = p
                .toasts
                .try_iter()
                .any(|t| matches!(t, ToastSays::Say(_, crate::editor_window::SAVE_FAILED)));
            if p.app.waiting.recovery.showing_warning().is_some() {
                assert!(presented, "a warning was counted without presentation");
                p.app.toast_ended();
            }
        }
        // Quit at a different outstanding set in each trace. Even a write
        // still in flight must settle before Quit can decide.
        if !owed.is_empty() || !writes.is_empty() {
            p.app.on_command(Command::Quit);
            assert!(!p.app.quit_requested());
            for id in writes {
                p.app.on_saved(id, saved(id));
                owed.remove(&id);
            }
            p.app.set_locked(false);
            p.app.serve_editors();
            if !owed.is_empty() {
                questions += 1;
                assert_eq!(
                    p.app.waiting.recovery.questions.last(),
                    Some(&(owed.len(), LossAction::Quit))
                );
                assert!(!p.app.quit_requested() && p.app.has_unsaved_picture());
            }
            assert_eq!(p.app.waiting.recovery.questions.len(), questions);
            assert_eq!(
                p.app
                    .waiting
                    .recovery
                    .pending
                    .iter()
                    .map(|f| f.source.id)
                    .collect::<BTreeSet<_>>(),
                owed
            );
        }
    }
    assert!(
        edited && edited_on_close,
        "seeds must cover both editor save paths"
    );
}

#[test]
fn quit_waits_for_writes_then_cancel_shows_all_cards_even_with_previews_off() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview_errors = false;
    p.copy(1);
    p.copy(2);
    p.app.on_command(Command::Quit);
    for id in [2, 1] {
        p.app.serve_editors();
        assert!(p.app.waiting.recovery.questions.is_empty() && !p.app.quit);
        p.app.on_saved(id, disk_full());
    }
    p.app.serve_editors();
    assert_eq!(p.app.waiting.recovery.questions, [(2, LossAction::Quit)]);
    assert!(!p.app.quit && p.app.editors.is_empty());
    for id in [2, 1] {
        p.app.show_waiting();
        assert_eq!(p.cards.try_recv().unwrap().0, id);
        p.app.on_preview(id, PreviewAction::Dismissed);
    }
    p.expect_no_more();
    assert!(!p.app.has_unsaved_picture());
}

#[test]
fn displaced_notification_editor_learns_the_file_name() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview = true;
    p.copy(1);
    p.copy(2);
    p.click(1, Click::Open);
    // Older entries may have moved to compressed storage.
    while p.app.editors.is_empty() {
        let event = p.app.events.recv_timeout(Duration::from_secs(3)).unwrap();
        p.app.handle_event(event);
    }
    assert!(p.app.editors[0].blocks_update());
    p.app.on_saved(1, saved(1));
    assert!(!p.app.editors[0].blocks_update());
}

#[test]
fn pin_editor_writes_the_original_before_the_closed_pins_failure() {
    let mut p = SaveProbe::new();
    let pin = p.hidden_pin();
    let png = Arc::new(snip_output::encode_png(&filled(32, 24, [1, 20, 30, 255])));
    p.app.pins.set_png(pin, Arc::clone(&png));
    p.app.save_pin_to(
        pin,
        png,
        p.blocked_folder().join("pin.png"),
        ImageFormat::Png,
        Rect::default(),
    );
    p.app.pin_request(pin, PinRequest::Edit);
    while p.app.editors.is_empty() {
        let event = p.app.events.recv_timeout(Duration::from_secs(5)).unwrap();
        p.app.handle_event(event);
    }
    p.write_from_editor(0, 1);
    p.app.close_all_pins();
    p.app.run_pending();
    assert_eq!(p.app.pins.count(), 0);
    p.write_job(false);
    assert!(p.app.waiting.recovery.pending.is_empty());
    assert_eq!(p.poll_install(false), snip_ipc::Reply::Ok);
}

#[test]
fn pin_save_as_stays_recoverable_after_the_pin_is_gone() {
    let mut p = SaveProbe::new();
    let pin = p.hidden_pin();
    let picture = filled(32, 24, [1, 20, 30, 255]);
    let png = Arc::new(snip_output::encode_png(&picture));
    let bytes = Arc::downgrade(&png);
    p.app.pins.set_png(pin, Arc::clone(&png));
    p.app.save_pin_to(
        pin,
        png,
        p.dir.join("pin.png"),
        ImageFormat::Png,
        Rect::default(),
    );
    let job = p.jobs.try_recv().unwrap().0.capture;
    let id = p.app.pins.picture_id(pin);
    p.app.close_all_pins();
    p.app.run_pending();
    assert_eq!(p.app.pins.count(), 0);
    // Restore closed pin has its own reference, independent of recovery.
    let closed = p.app.pins.take_closed().unwrap();
    let restored = p.app.pins.restore(&p.renderer, &picture, closed).unwrap();
    assert_eq!(p.app.pins.picture_id(restored), id);
    p.app.close_all_pins();
    p.app.run_pending();
    drop(p.app.pins.take_closed().unwrap());
    p.app.on_saved(job, disk_full());
    p.app.show_waiting();
    let (shown, note) = p.cards.try_recv().unwrap();
    assert_eq!(shown, id);
    assert_eq!(
        snip_render::preview_lines(&note, false).0,
        "Couldn\u{2019}t save that image"
    );
    p.app.on_preview(id, PreviewAction::SaveElsewhere);
    let job = p.jobs.try_recv().unwrap().0;
    assert_eq!(job.capture, id);
    let SavePicture::Notification(b, _) = job.picture else {
        panic!("expected retained PNG")
    };
    assert!(*b.get().unwrap() == picture);
    drop(b);
    p.app.on_saved(id, disk_full());
    p.app.show_waiting();
    assert_eq!(p.cards.try_recv().unwrap().0, id);
    p.app.on_preview(id, PreviewAction::Dismissed);
    assert!(bytes.upgrade().is_none());
    p.expect_no_more();
}

#[test]
fn notifier_disconnect_reoffers_an_unsubmitted_failure_once() {
    for queued in [true, false] {
        let mut p = SaveProbe::new();
        let (queue, drain) = crate::notify::held_queue();
        let mut inbox = Some(drain);
        p.app.notifier = Some(queue);
        p.copy(1);
        p.app.on_saved(1, disk_full());
        if !queued {
            drop(inbox.take());
        }
        p.app.show_waiting();
        drop(inbox);
        p.app.run_pending();
        p.expect_first_error();
    }
}

#[test]
fn copy_toast_reports_an_accepted_auto_save_without_waiting() {
    for (instant, expected, plain) in [
        (
            None,
            "Screenshot copied and saved",
            "Screenshot copied to clipboard",
        ),
        (
            Some(None),
            "Screenshot copied and saved",
            "Screenshot copied to clipboard",
        ),
        (
            Some(Some(23)),
            "Window copied and saved",
            "Window copied to clipboard",
        ),
    ] {
        for (refused, failed) in [(false, false), (true, false), (false, true)] {
            let mut p = SaveProbe::new();
            p.app.settings.screenshots.copied_toast = true;
            p.app.instant_delivery = instant.map(|window| InstantRequest::new(window, 1));
            if refused {
                p.app.saver.as_mut().unwrap().jobs = None;
            }
            p.start_copy(1, CaptureOutput::Image);
            assert_eq!(p.jobs.try_recv().is_err(), refused);
            if failed {
                p.app.on_saved(1, disk_full());
            }
            p.app.show_waiting();
            assert_eq!(
                p.toasts.try_recv().unwrap().text(),
                if failed || refused { plain } else { expected }
            );
        }
    }
}

#[test]
fn save_as_shows_one_final_result_on_either_surface() {
    for style in [Notification::Card, Notification::Windows] {
        for success in [true, false] {
            let mut p = SaveProbe::new();
            p.app.settings.screenshots.notification = style;
            p.app.settings.screenshots.preview = true;
            p.app.settings.screenshots.copied_toast = true;
            p.deliver(1, CaptureOutput::SaveAs, false);
            assert_eq!(p.toasts.try_recv().unwrap(), ToastSays::Copied);
            p.expect_no_more();
            p.app
                .on_saved(1, if success { saved(1) } else { disk_full() });
            p.app.show_waiting();
            let note = if style == Notification::Windows {
                p.notices.try_recv().unwrap().note
            } else {
                p.cards.try_recv().unwrap().1
            };
            let (title, line) = snip_render::preview_lines(&note, false);
            if success {
                assert_eq!(line, "Saved where you chose.");
            } else {
                assert_eq!(title, "Couldn’t save that image");
            }
            p.expect_no_more();
            assert!(p.toasts.try_recv().is_err());
        }
    }
}

#[test]
fn automatic_saves_keep_the_standard_line_in_a_notice_or_card() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview = true;
    p.copy(1);
    let n = p.notices.try_recv().unwrap();
    let standard = "Automatically saved to screenshots folder.";
    assert_eq!(snip_render::preview_lines(&n.note, n.auto_save).1, standard);
    p.app.on_saved(1, saved(1));
    p.app.settings.screenshots.notification = Notification::Card;
    p.copy(2);
    let (_, note) = p.cards.try_recv().unwrap();
    assert_eq!(snip_render::preview_lines(&note, true).1, standard);
    p.app.on_saved(2, saved(2));
    assert_eq!(
        snip_render::preview_lines(&p.app.last.as_ref().unwrap().note(), true).1,
        standard
    );
    // A slow Save as must not displace a newer preview when it succeeds.
    p.deliver(3, CaptureOutput::SaveAs, false);
    p.copy(4);
    assert_eq!(p.cards.try_recv().unwrap().0, 4);
    p.app.on_saved(3, saved(3));
    p.expect_no_more();
}

#[test]
fn retry_tells_an_editor_that_was_waiting_for_the_file() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview = true;
    p.copy(1);
    p.notices.try_recv().unwrap();
    p.click(1, Click::Open);
    let mut n = p.fail_to_windows(1);
    n.receipt.take().unwrap().submitted();
    p.click(1, Click::SaveElsewhere);
    p.retry(1);
    p.app.on_saved(1, saved(1));
    assert!(!p.app.editors[0].blocks_update());
}

#[test]
fn sign_out_checks_a_pin_write_before_the_worker_answers() {
    let mut p = SaveProbe::new();
    p.app
        .pin_saves
        .push((PIN_SAVE, Kept::pin(1, Arc::default(), Rect::default())));
    p.app.serve_editors();
    let mut block = EndBlock::default();
    assert_eq!(
        block.query(UNSAVED_EDITORS.get(), 0),
        EndAnswer::Block { set_reason: true }
    );
    assert_eq!(
        block.query(UNSAVED_EDITORS.get(), ENDSESSION_CRITICAL),
        EndAnswer::Allow
    );
    p.app.ask_unsaved_editors(false);
    assert!(p.app.waiting.recovery.questions.is_empty());
    p.app.on_saved(PIN_SAVE, disk_full());
    p.app.serve_editors();
    assert!(!block.settle(UNSAVED_EDITORS.get()));
    assert_eq!(p.app.waiting.recovery.questions.len(), 1);
}

#[test]
fn sign_out_revokes_consent_for_a_stalled_pin_when_its_save_fails() {
    let mut p = SaveProbe::new();
    p.app
        .pin_saves
        .push((PIN_SAVE, Kept::pin(1, Arc::default(), Rect::default())));
    p.app.ask_unsaved_editors(false);
    p.app.unsaved_round.as_mut().unwrap().save_deadline = Some(Instant::now());
    p.app.waiting.recovery.confirm = true;
    p.app.serve_editors();
    assert_eq!(
        p.app.waiting.recovery.questions,
        [(0, LossAction::StillSaving)]
    );
    assert!(p.app.unsaved_round.is_none() && !p.app.quit);
    assert!(END_BLOCK.get().retry_until.is_some());
    p.app.on_saved(PIN_SAVE, disk_full());
    assert!(matches!(
        END_BLOCK.get().query(UNSAVED_EDITORS.get(), 0),
        EndAnswer::Block { .. }
    ));
    assert!(p.app.waiting.recovery.get(1).is_some());
}

#[test]
fn sign_out_consent_for_a_stalled_save_ends_on_a_new_edit() {
    let mut p = SaveProbe::new();
    let _stalled = CountedWork::save();
    p.app
        .pin_saves
        .push((PIN_SAVE, Kept::pin(1, Arc::default(), Rect::default())));
    p.app
        .open_editor(Arc::new(filled(32, 24, [1, 20, 30, 255])), None, None)
        .unwrap();
    let consent = |p: &mut SaveProbe| {
        p.app.ask_unsaved_editors(false);
        p.app.unsaved_round.as_mut().unwrap().save_deadline = Some(Instant::now());
        p.app.waiting.recovery.confirm = true;
        p.app.serve_editors();
    };
    let query = || {
        let mut block = END_BLOCK.get();
        let answer = block.query(UNSAVED_EDITORS.get(), 0);
        END_BLOCK.set(block);
        answer
    };

    // Unchanged stalled save still lets one sign-out retry through.
    consent(&mut p);
    assert_eq!(query(), EndAnswer::Allow);

    // Editing a clean picture while the save is still stuck ends consent.
    consent(&mut p);
    p.app.editors[0].mark_modified_for_tests();
    p.app.serve_editors();
    assert!(matches!(query(), EndAnswer::Block { .. }));

    // Unchanged already-edited picture + stalled save still lets one retry through.
    consent(&mut p);
    assert_eq!(query(), EndAnswer::Allow);

    // A later edit to that same picture while the save is still stuck ends consent.
    consent(&mut p);
    p.app.editors[0].mark_modified_for_tests();
    p.app.serve_editors();
    assert!(matches!(query(), EndAnswer::Block { .. }));

    // A new unsaved picture while the save is still stuck also ends consent.
    consent(&mut p);
    p.app
        .open_picture_while(
            (
                Arc::new(filled(32, 24, [2, 20, 30, 255])),
                EditorSource::Paste,
                None,
            ),
            &|| true,
        )
        .unwrap();
    p.app.serve_editors();
    assert!(matches!(query(), EndAnswer::Block { .. }));
}

#[test]
fn sign_out_consent_is_only_for_one_immediate_retry() {
    let mut block = EndBlock::default();
    block.allow_retry(Instant::now(), 0);
    assert_eq!(block.query(1, 0), EndAnswer::Allow);
    assert!(matches!(block.query(1, 0), EndAnswer::Block { .. }));
    block.allow_retry(Instant::now() - Duration::from_secs(31), 0);
    assert!(matches!(block.query(1, 0), EndAnswer::Block { .. }));
}

#[test]
fn sign_out_never_waits_forever_for_a_stalled_write() {
    let mut block = EndBlock::default();
    let pending = CountedWork::save();
    assert_eq!(block.query(0, 0), EndAnswer::Block { set_reason: true });
    assert_eq!(block.query(0, ENDSESSION_CRITICAL), EndAnswer::Allow);
    assert!(!block.settle(0));
    let mut round = UnsavedRound {
        quit: false,
        asked: Vec::new(),
        save_deadline: None,
    };
    let now = Instant::now();
    assert!(round.wait_for_save(now, || true));
    assert!(round.wait_for_save(now + Duration::from_secs(1), || panic!("timer reset")));
    assert!(!round.wait_for_save(now + SESSION_END_LIMIT, || panic!("timer reset")));
    round.save_deadline = None;
    assert!(!round.wait_for_save(now, || false), "could not arm a timer");
    // The deadline offers a choice. Only explicit consent permits a retry.
    assert_eq!(block.query(0, 0), EndAnswer::Block { set_reason: false });
    block.allow_retry(Instant::now(), 0);
    assert!(block.settle(0));
    assert_eq!(block.query(0, 0), EndAnswer::Allow);
    assert_eq!(block.query(0, 0), EndAnswer::Block { set_reason: true });
    drop(pending);
    assert!(block.settle(0));
}

#[test]
fn sign_out_protects_a_fast_editor_save_before_the_first_editor_check() {
    UNSAVED_EDITORS.set(0);
    // The writer posted its answer, but Core has not yet counted the
    // editor's pending reply in serve_editors. A nested loop can query now.
    drop(CountedWork::save());
    let mut block = EndBlock::default();
    assert_eq!(
        block.query(UNSAVED_EDITORS.get(), 0),
        EndAnswer::Block { set_reason: true }
    );
    assert!(block.settle(0));
}

#[test]
fn sign_out_protects_a_save_through_posting_and_processing_its_answer() {
    let busy = SAVES.with(Arc::clone);
    let (post, events) = mpsc::channel();
    let worker = SaveWorker::start_with(move |event| {
        post.send((busy.busy(), event)).unwrap();
    })
    .unwrap();
    // Invalid pin bytes fail to decode before any file is written.
    assert!(worker.queue(SaveJob {
        capture: PIN_SAVE,
        picture: SavePicture::Pin(Arc::default(), ImageFormat::Jpg),
        target: SaveTarget::Exact(Replacement::new(PathBuf::new())),
        pin: None,
    }));
    drop(worker);
    let (posting, event) = events.try_recv().unwrap();
    assert!(matches!(
        event,
        Event::Saved {
            outcome: SaveOutcome::NeedsOtherFolder { .. },
            ..
        }
    ));
    assert!(posting, "the worker released its count before posting");
    let mut block = EndBlock::default();
    assert_eq!(block.query(0, ENDSESSION_CRITICAL), EndAnswer::Allow);
    block.allow_retry(Instant::now(), 0);
    assert_eq!(block.query(0, 0), EndAnswer::Block { set_reason: true });
    assert!(!block.settle(0));
    drop(event);
    assert!(block.settle(0));
}

#[test]
fn sign_out_keeps_the_picture_if_windows_cancels_after_consent() {
    let mut p = SaveProbe::new();
    p.app
        .pin_saves
        .push((PIN_SAVE, Kept::pin(1, Arc::default(), Rect::default())));
    p.app.on_saved(PIN_SAVE, disk_full());
    p.app.waiting.recovery.confirm = true;
    p.app.ask_unsaved_editors(false);
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::SignOut)]);
    let mut block = END_BLOCK.get();
    assert_eq!(block.query(UNSAVED_EDITORS.get(), 0), EndAnswer::Allow);
    EndBlock::cancel_retry();
    assert!(!p.app.quit);
    assert!(p.app.waiting.recovery.get(1).is_some());
    assert!(matches!(
        END_BLOCK.get().query(UNSAVED_EDITORS.get(), 0),
        EndAnswer::Block { .. }
    ));
    p.app
        .resolve_capture(1, Instant::now(), Some("saved.png".into()));
    assert!(p.app.waiting.recovery.pending.is_empty());
}

#[test]
fn session_end_protects_a_failed_picture_until_resolved() {
    for pin in [false, true] {
        let mut p = SaveProbe::new();
        let picture = Arc::new(filled(32, 24, [1, 20, 30, 255]));
        if pin {
            p.app
                .pin_saves
                .push((PIN_SAVE, Kept::new(1, picture, None, true)));
            p.app.on_saved(PIN_SAVE, disk_full());
        } else {
            let mut last = LastCapture::new(1, picture, false, true, true);
            last.saving = true;
            last.copy = CopyEnd::Failed;
            p.app.last = Some(last);
            p.app.on_saved(1, disk_full());
        }
        p.app.serve_editors();
        assert!(p.app.editors.is_empty());
        assert_eq!(p.app.waiting.recovery.pending.len(), 1);
        let mut block = EndBlock::default();
        assert_eq!(
            block.query(UNSAVED_EDITORS.get(), ENDSESSION_CRITICAL),
            EndAnswer::Allow
        );
        assert_eq!(
            block.query(UNSAVED_EDITORS.get(), 0),
            EndAnswer::Block { set_reason: true }
        );
        p.app.ask_unsaved_editors(false);
        assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::SignOut)]);
        assert!(!p.app.quit && !block.settle(UNSAVED_EDITORS.get()));
        if pin {
            p.app.waiting.recovery.confirm = true;
            p.app.ask_unsaved_editors(false);
            block.retry_until = END_BLOCK.get().retry_until;
        } else {
            p.app
                .resolve_capture(1, Instant::now(), Some("saved.png".into()));
            p.app.serve_editors();
        }
        assert!(block.settle(UNSAVED_EDITORS.get()));
        assert_eq!(block.query(UNSAVED_EDITORS.get(), 0), EndAnswer::Allow);
        assert!(!p.app.quit);
        assert_eq!(p.app.waiting.recovery.pending.len(), usize::from(pin));
    }
}

#[test]
fn session_end_does_not_repeat_an_accepted_update_question() {
    let mut p = SaveProbe::new();
    p.app
        .pin_saves
        .push((PIN_SAVE, Kept::pin(1, Arc::default(), Rect::default())));
    p.app.on_saved(PIN_SAVE, disk_full());
    p.app.waiting.recovery.confirm = true;
    assert!(p.app.confirm_loss(LossAction::Install));
    p.app.serve_editors();
    assert_eq!(
        EndBlock::default().query(UNSAVED_EDITORS.get(), 0),
        EndAnswer::Allow
    );
    p.app.ask_unsaved_editors(false);
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Install)]);
}

#[test]
fn session_end_counts_a_failed_capture_once_even_with_an_editor() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    p.copy(1);
    p.app.on_saved(1, disk_full());
    p.expect_first_error();
    p.app.on_preview(1, PreviewAction::Open);
    p.app.serve_editors();
    assert!(!p.app.editors[0].needs_save_on_exit());
    assert_eq!(p.app.unsaved_editors(), 0);
    assert_eq!(UNSAVED_EDITORS.get(), 1);
    p.app.ask_unsaved_editors(false);
    assert_eq!(
        std::mem::take(&mut p.app.waiting.recovery.questions),
        [(1, LossAction::SignOut)]
    );
    assert!(!p.app.editors[0].asking());
    p.app.on_command(Command::Quit);
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
    assert!(!p.app.editors[0].asking());
    p.app.editors[0].mark_modified_for_tests();
    p.app.serve_editors();
    assert_eq!(p.app.unsaved_editors(), 1);
    assert_eq!(UNSAVED_EDITORS.get(), 1);
}

#[test]
fn a_warning_needs_a_successful_presentation() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview_errors = false;
    p.app.settings.screenshots.copied_toast = false;
    let first = p.copy(1);
    let sink = p.app.test_toast.take();
    p.app.on_saved(1, disk_full());
    assert!(first.upgrade().is_some());
    p.app.show_waiting();
    assert!(p.app.waiting.recovery.get(1).unwrap().warning.is_some());
    assert!(p.app.toasts_said.is_empty());
    assert!(p.app.next_waiting().is_none());
    assert!(p.toasts.try_recv().is_err());
    p.app.test_toast = sink;
    p.app.set_locked(true);
    p.app.set_locked(false);
    p.app.show_waiting();
    assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
    assert!(matches!(
        p.toasts.try_recv(),
        Ok(ToastSays::Say(_, crate::editor_window::SAVE_FAILED))
    ));
    p.app.waiting.finish_warning(true);
    assert!(
        p.app.waiting.recovery.get(1).unwrap().warning.is_some() && p.app.next_waiting().is_none()
    );
    p.copy(2);
    p.app.on_saved(2, saved(2));
    p.app.show_waiting();
    assert!(matches!(
        p.toasts.try_recv(),
        Ok(ToastSays::Say(_, crate::editor_window::SAVE_FAILED))
    ));
    p.app.toast_ended();
    assert!(p.app.waiting.recovery.get(1).unwrap().warning.is_none());
}

#[test]
fn refusing_an_install_makes_an_unrenderable_failure_actionable() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    let first = p.copy(1);
    p.app.test_cards = None;
    p.app.test_toast = None;
    p.app.on_saved(1, disk_full());
    p.app.show_waiting();
    p.app.show_waiting();
    p.app.toast_ended();
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.run_pending();
    assert!(p.app.editors.is_empty());
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Install)]);
    assert!(first.upgrade().is_some());
    p.app.waiting.recovery.confirm = true;
    p.app.on_command(Command::Quit);
    assert!(p.app.quit && first.upgrade().is_none());
}

#[test]
fn a_late_windows_activation_cannot_act_for_the_current_card() {
    let mut p = SaveProbe::new();
    p.copy(1);
    p.fail_to_windows(1).receipt.take().unwrap().submitted();
    p.app.windows_failure_ended(1, false);
    p.expect_first_error();
    p.click(1, Click::SaveElsewhere);
    assert!(p.jobs.try_recv().is_err());
    p.app.on_preview(1, PreviewAction::Dismissed);
    p.click(1, Click::SaveElsewhere);
    assert!(p.jobs.try_recv().is_err());
    assert!(!p.app.has_unsaved_picture());
}

#[test]
fn quit_does_not_ask_a_locked_editor() {
    let mut p = SaveProbe::new();
    p.copy(1);
    p.fail_to_windows(1).receipt.take().unwrap().submitted();
    p.click(1, Click::Open);
    p.app.editors[0].mark_modified_for_tests();
    p.app.set_locked(true);
    p.app.on_command(Command::Quit);
    assert!(!p.app.quit && !p.app.editors[0].asking());
    p.app.set_locked(false);
    p.app.serve_editors();
    assert!(p.app.editors[0].asking());
}

#[test]
fn explicit_windows_dismissal_releases_the_banner_and_picture() {
    let mut p = SaveProbe::new();
    let picture = p.copy(1);
    p.fail_to_windows(1).receipt.take().unwrap().submitted();
    p.app.windows_failure_ended(1, true);
    assert!(picture.upgrade().is_none());
    assert_eq!(p.withdrawn.try_recv().unwrap(), 1);
    p.click(1, Click::SaveElsewhere);
    assert!(p.jobs.try_recv().is_err());
}

#[test]
fn mark_up_clicked_just_before_failure_opens_the_same_picture() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    p.app.settings.screenshots.preview = true;
    p.copy(1);
    assert_eq!(p.cards.try_recv().unwrap(), (1, PreviewNote::None));
    p.app.on_saved(1, disk_full());
    p.app.handle_event(Event::Preview {
        capture: 1,
        ticket: None,
        action: PreviewAction::Open,
    });
    assert_eq!(p.app.editors.len(), 1);
    assert!(!p.app.editors[0].needs_save_on_exit());
    p.expect_no_more();
}

#[test]
fn unlock_retries_a_failed_card_without_waiting_for_a_device_reset() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    p.copy(1);
    let cards = p.app.test_cards.take();
    p.app.test_toast = None;
    p.app.on_saved(1, disk_full());
    p.app.show_waiting();
    p.app.show_waiting();
    assert!(p.app.next_waiting().is_none());
    p.app.test_cards = cards;
    p.app.set_locked(true);
    p.app.set_locked(false);
    p.expect_first_error();
}

impl SaveProbe {
    fn finish_open(&mut self, id: u64) {
        while self
            .app
            .waiting
            .recovery
            .get(id)
            .is_some_and(|f| f.offer == Offer::Opening)
        {
            let event = self
                .app
                .events
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            self.app.handle_event(event);
        }
        self.app.serve_editors();
    }
}

/// Waits until nothing holds `picture`: a worker that has given its answer may still be on
/// its way out with a reference.
fn wait_until_released(picture: &std::sync::Weak<Bitmap>) {
    let end = Instant::now() + Duration::from_secs(10);
    while picture.strong_count() != 0 {
        assert!(Instant::now() < end, "the picture is still held");
        std::thread::yield_now();
    }
}

#[test]
fn decoding_during_a_lock_resumes_the_quit_question_only_on_return() {
    let mut p = SaveProbe::new();
    let picture = p.copy(1);
    p.app.on_saved(1, disk_full());
    let (release, wait) = mpsc::channel();
    p.app
        .waiting
        .recovery
        .get_mut(1)
        .unwrap()
        .source
        .let_go_with(move |_, _| {
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            None // Keep the original in the decoder.
        });
    p.click(1, Click::Open);
    assert_eq!(p.app.waiting.recovery.get(1).unwrap().offer, Offer::Opening);
    p.app.set_locked(true);
    p.app.on_command(Command::Quit);
    p.app
        .handle_event(Event::CloseOverlay(CloseReason::Suspending));
    release.send(()).unwrap();
    p.finish_open(1);
    assert!(p.app.editors.is_empty() && !p.app.quit);
    p.app.set_locked(false);
    p.app.serve_editors();
    assert!(p.app.editors.is_empty() && !p.app.quit);
    p.app.handle_event(Event::Back(CloseReason::Suspending));
    p.app.serve_editors();
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
    assert!(!p.app.quit && picture.upgrade().is_some());
    p.app.waiting.recovery.confirm = true;
    p.app.on_command(Command::Quit);
    assert!(p.app.quit);
    wait_until_released(&picture);
}

#[test]
fn only_the_newest_failed_pictures_stay_whole() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    let images: Vec<_> = (1..=120).map(|id| p.copy(id)).collect();
    p.app.set_locked(true);
    for id in 1..=120 {
        p.app.on_saved(id, disk_full());
    }
    for f in &p.app.waiting.recovery.pending {
        let id = f.source.id;
        let picture = f.source.picture();
        assert_eq!(
            matches!(picture, crate::notify::Picture::Whole(_)),
            id > 117
        );
        assert!(*picture.get().unwrap() == filled(32, 24, [id as u8, 20, 30, 255]));
    }
    assert_eq!(images.iter().filter(|w| w.upgrade().is_some()).count(), 3);
    p.app.set_locked(false);
    for id in (1..=120).rev() {
        p.app.show_waiting();
        assert_eq!(p.cards.try_recv().unwrap().0, id);
        if id % 2 == 0 {
            p.app.on_preview(id, PreviewAction::SaveElsewhere);
            p.retry(id);
            p.app.on_saved(id, saved(id));
        } else {
            p.app.on_preview(id, PreviewAction::Dismissed);
        }
    }
    assert!(images.iter().all(|w| w.upgrade().is_none()));
    assert!(!p.app.has_unsaved_picture());
    p.expect_no_more();
}

#[test]
fn repeated_card_paint_failure_never_spins_or_stalls_install() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    p.copy(1);
    p.app.on_saved(1, disk_full());
    p.expect_first_error();
    p.app.defer_failure_card();
    p.app.waiting.recovery.card_action.take().unwrap()(PreviewAction::Dismissed);
    p.app.run_pending();
    p.app.show_waiting();
    p.app.toast_ended();
    assert_eq!(
        p.app.toasts_said.pop(),
        Some(crate::editor_window::SAVE_FAILED)
    );
    assert!(p.app.next_waiting().is_none());
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.run_pending();
    p.expect_first_error();
    assert!(p.app.waiting.recovery.questions.is_empty());
    // The first poll retried it. After another failure the next poll must
    // use the native fallback even if the card sink is available again.
    p.app.defer_failure_card();
    assert!(p.app.next_waiting().is_none());
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.run_pending();
    p.expect_no_more();
    assert!(p.app.editors.is_empty());
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Install)]);
    assert!(p.app.has_unsaved_picture());
}

#[test]
fn install_reaches_a_windows_failure_without_any_further_callback() {
    let mut p = SaveProbe::new();
    let picture = p.copy(1);
    p.fail_to_windows(1).receipt.take().unwrap().submitted();
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.run_pending();
    assert_eq!(p.withdrawn.try_recv().unwrap(), 1);
    p.expect_first_error();
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.waiting.recovery.card_action.take().unwrap()(PreviewAction::Dismissed);
    p.app.run_pending();
    assert!(picture.upgrade().is_none());
    assert_eq!(p.prepare_update(), snip_ipc::Reply::Ok);
}

#[test]
fn quit_and_install_ask_once_for_all_failures_without_a_renderer() {
    for install in [false, true] {
        for confirm in [false, true] {
            let mut p = SaveProbe::failed_cards(3);
            p.app.waiting.recovery.confirm = confirm;
            if install {
                assert!(matches!(
                    p.prepare_update(),
                    snip_ipc::Reply::Refused { .. }
                ));
                p.app.run_pending();
            } else {
                p.app.on_command(Command::Quit);
            }
            assert_eq!(
                p.app.waiting.recovery.questions,
                [(
                    3,
                    if install {
                        LossAction::Install
                    } else {
                        LossAction::Quit
                    }
                )]
            );
            assert!(p.app.editors.is_empty());
            assert_eq!(
                p.app.waiting.recovery.pending.len(),
                if confirm { 0 } else { 3 }
            );
            if install {
                if confirm {
                    assert_eq!(p.prepare_update(), snip_ipc::Reply::Ok);
                } else {
                    assert!(
                        matches!(p.prepare_update(), snip_ipc::Reply::Refused {reason} if reason != snip_ipc::update::UNSAVED)
                    );
                }
            }
            assert_eq!(p.app.quit, confirm);
        }
    }
}

#[test]
fn install_cannot_loop_on_a_toast_that_fails_after_creation() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview_errors = false;
    p.copy(1);
    p.app.on_saved(1, disk_full());
    p.app.show_waiting();
    p.app.waiting.finish_warning(true);
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.run_pending();
    assert_eq!(p.cards.try_recv().unwrap().0, 1);
    assert!(p.app.editors.is_empty() && p.app.waiting.recovery.get(1).unwrap().warning.is_none());
    p.app.on_preview(1, PreviewAction::Dismissed);
    assert_eq!(p.prepare_update(), snip_ipc::Reply::Ok);
}

#[test]
fn idle_quit_finishes_in_every_away_state() {
    let ended = [
        CloseReason::SessionLocked,
        CloseReason::DisplayOff,
        CloseReason::Suspending,
        CloseReason::SessionDisconnected,
    ]
    .map(|reason| {
        let mut p = SaveProbe::new();
        p.copy(1);
        p.app.on_saved(1, saved(1));
        p.app.handle_event(Event::CloseOverlay(reason));
        assert!(p.app.locked == Some(true) || p.app.waiting.recovery.paused());
        p.app.on_command(Command::Quit);
        p.app.quit && p.app.unsaved_round.is_none()
    });
    assert_eq!(ended, [true; 4]);
}

#[test]
fn ordinary_windows_open_keeps_its_click_across_the_save_answer() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview = true;
    let picture = p.copy(1);
    let notice = p.notices.try_recv().unwrap();
    assert!(notice.receipt.is_none());
    drop(notice);
    p.app.on_saved(1, disk_full());
    p.click(1, Click::Open);
    assert_eq!(p.app.editors.len(), 1);
    assert!(!p.app.editors[0].needs_save_on_exit() && picture.upgrade().is_some());
    p.expect_no_more();
}

#[test]
fn a_new_write_gets_its_own_warning_when_the_card_fails_again() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    p.copy(1);
    for attempt in 0..2 {
        p.app.on_saved(1, disk_full());
        p.expect_first_error();
        p.app.defer_failure_card();
        p.app.show_waiting();
        assert_eq!(
            p.app.toasts_said.pop(),
            Some(crate::editor_window::SAVE_FAILED)
        );
        p.app.toast_ended();
        if attempt == 0 {
            p.app.set_locked(true);
            p.app.set_locked(false);
            p.expect_first_error();
            p.app.on_preview(1, PreviewAction::SaveElsewhere);
            p.retry(1);
        }
    }
}

impl SaveProbe {
    fn failed_cards(count: u64) -> Self {
        let mut p = Self::new();
        p.app.settings.screenshots.notification = Notification::Card;
        for id in 1..=count {
            p.copy(id);
        }
        p.app.test_cards = None;
        p.app.test_toast = None;
        for id in 1..=count {
            p.app.on_saved(id, disk_full());
        }
        for _ in 0..=count {
            p.app.show_waiting();
        }
        p
    }
}

#[test]
fn hiding_error_previews_keeps_the_picture_and_ordinary_windows_open() {
    for ordinary in [true, false] {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.preview = ordinary;
        p.app.settings.screenshots.preview_errors = false;
        let first = p.copy(1);
        p.copy(2);
        assert_eq!(p.notices.try_iter().count(), if ordinary { 2 } else { 0 });
        p.app.on_saved(1, disk_full());
        p.app.on_saved(2, saved(2));
        p.app.show_waiting();
        assert_eq!(
            p.app.toasts_said.pop(),
            Some(crate::editor_window::SAVE_FAILED)
        );
        p.app.toast_ended();
        p.expect_no_more();
        assert!(p.withdrawn.try_recv().is_err());
        assert!(p.app.has_unsaved_picture());
        if ordinary {
            p.click(1, Click::Open);
        } else {
            assert!(matches!(
                p.prepare_update(),
                snip_ipc::Reply::Refused { .. }
            ));
            p.app.run_pending();
            assert!(p.app.editors.is_empty());
            p.expect_first_error();
            p.app.on_preview(1, PreviewAction::Open);
        }
        p.finish_open(1);
        assert_eq!(p.app.editors.len(), 1);
        assert!(!p.app.editors[0].needs_save_on_exit());
        assert!(first.upgrade().is_some());
    }
}

impl SaveProbe {
    fn write_from_editor(&mut self, index: usize, id: u64) {
        let path = self.dir.join(format!("editor-{id}.png"));
        let (gate, start) = mpsc::channel();
        gate.send(()).unwrap();
        self.app.editors[index].save_slowly_for_tests(&path, start);
        assert!(self.app.editors[index].settle_saves());
        let disk = snip_output::encode::decode_png(&std::fs::read(path).unwrap()).unwrap();
        assert!(disk == filled(32, 24, [id as u8, 20, 30, 255]));
        self.app.serve_editors();
    }

    fn save_original(&mut self, failure_first: bool) {
        self.app.settings.screenshots.preview = true;
        self.app.settings.screenshots.auto_copy_edits = false;
        self.copy(1);
        drop(self.notices.try_recv().unwrap());
        self.click(1, Click::Open);
        if failure_first {
            self.fail_to_windows(1).receipt.take().unwrap().submitted();
        }
        self.write_from_editor(0, 1);
        assert!(self.app.editors[0].ask_close());
        self.app.serve_editors();
        if !failure_first {
            self.app.on_saved(1, disk_full());
        }
        self.app.on_command(Command::Quit);
        assert!(self.app.quit && self.app.editors.is_empty());
    }
}

#[test]
fn editor_writes_the_original_before_auto_save_fails() {
    SaveProbe::new().save_original(false);
}

#[test]
fn editor_writes_the_original_after_auto_save_fails() {
    SaveProbe::new().save_original(true);
}

#[test]
fn late_windows_open_reaches_the_card_picture_only_once() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview = true;
    p.copy(1);
    p.copy(2);
    assert_eq!(p.notices.try_iter().count(), 2);
    p.app.on_saved(1, disk_full());
    p.app.on_saved(2, saved(2));
    p.expect_first_error();
    p.click(1, Click::SaveElsewhere);
    assert!(p.jobs.try_recv().is_err());
    p.click(1, Click::Open);
    p.click(1, Click::Open);
    assert_eq!(p.app.editors.len(), 1);
    assert!(!p.app.waiting.recovery.card_open());
    p.write_from_editor(0, 1);
    assert!(!p.app.has_unsaved_picture());
}

fn painted_recovery_stays(install: bool) {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview = true;
    let first = p.copy(1);
    drop(p.notices.try_recv().unwrap());
    if install {
        p.fail_to_windows(1).receipt.take().unwrap().submitted();
        assert!(matches!(
            p.prepare_update(),
            snip_ipc::Reply::Refused { .. }
        ));
        p.app.run_pending();
    } else {
        p.copy(2);
        drop(p.notices.try_recv().unwrap());
        p.app.on_saved(1, disk_full());
        p.app.on_saved(2, saved(2));
        p.app.show_waiting();
    }
    let (id, note) = p.cards.try_recv().unwrap();
    assert_eq!(id, 1);
    let r = &mut p.app.waiting.recovery;
    let picture = r.get(id).unwrap().source.picture();
    let action = r.card_action.take().unwrap();
    p.app.preview = Some(Preview::paint_for_tests(&p.renderer, picture, note, action));
    p.app.run_pending();
    assert!(p.app.has_unsaved_picture() && first.upgrade().is_some());
    if install {
        assert!(matches!(
            p.prepare_update(),
            snip_ipc::Reply::Refused { .. }
        ));
    }
    p.app.on_command(Command::Quit);
    assert!(!p.app.quit && p.app.editors.is_empty());
    assert_eq!(p.app.waiting.recovery.questions, [(1, LossAction::Quit)]);
}

#[test]
fn painted_recovery_after_a_second_copy_has_no_timeout() {
    painted_recovery_stays(false);
}

#[test]
fn painted_recovery_during_install_has_no_timeout() {
    painted_recovery_stays(true);
}

impl SaveProbe {
    fn open_failed_capture(&mut self) -> std::sync::Weak<Bitmap> {
        self.app.settings.screenshots.notification = Notification::Card;
        self.app.settings.screenshots.auto_copy_edits = false;
        let picture = self.copy(1);
        self.app.on_saved(1, disk_full());
        self.expect_first_error();
        self.app.on_preview(1, PreviewAction::Open);
        picture
    }

    fn write_edit(&mut self, id: u64) {
        let (gate, start) = mpsc::channel();
        gate.send(()).unwrap();
        self.app.editors[0].save_slowly_for_tests(&self.dir.join("edited.png"), start);
        assert!(self.app.editors[0].settle_saves());
        self.app.serve_editors();
        self.check_edit(id);
    }

    fn check_edit(&self, id: u64) {
        let bytes = std::fs::read(self.dir.join("edited.png")).unwrap();
        let disk = snip_output::encode::decode_png(&bytes).unwrap();
        assert!(disk != filled(32, 24, [id as u8, 20, 30, 255]));
    }

    /// Whichever write finishes first, the editor reads its answer last.
    fn edit_around_failure(&mut self, before: bool) -> std::sync::Weak<Bitmap> {
        self.app.settings.screenshots.preview = true;
        let picture = self.copy(1);
        self.app.settings.screenshots.preview = false;
        drop(self.notices.try_recv().unwrap());
        self.click(1, Click::Open);
        let (gate, start) = mpsc::channel();
        self.app.editors[0].mark_modified_for_tests();
        self.app.editors[0].save_slowly_for_tests(&self.dir.join("edited.png"), start);
        if before {
            gate.send(()).unwrap();
            self.app.editors[0].join_writer_for_tests();
        }
        self.app.on_saved(1, disk_full());
        if !before {
            gate.send(()).unwrap();
        }
        assert!(self.app.editors[0].settle_saves());
        self.check_edit(1);
        assert!(self.app.editors[0].ask_close());
        self.app.serve_editors();
        picture
    }
}

#[test]
fn saving_an_edit_from_the_error_card_clears_quit_and_install() {
    for install in [false, true] {
        let mut p = SaveProbe::new();
        p.open_failed_capture();
        p.app.editors[0].mark_modified_for_tests();
        p.write_edit(1);
        p.expect_no_more();
        assert!(!p.app.has_unsaved_picture());
        if install {
            assert_eq!(p.prepare_update(), snip_ipc::Reply::Ok);
        } else {
            p.app.on_command(Command::Quit);
        }
        assert!(p.app.quit);
    }
}

#[test]
fn saving_an_edit_in_the_quit_question_asks_only_once() {
    let mut p = SaveProbe::new();
    p.open_failed_capture();
    p.app.editors[0].mark_modified_for_tests();
    p.app.on_command(Command::Quit);
    p.app.editors[0].save_on_close_for_tests(&p.dir.join("edited.png"));
    p.app.serve_editors();
    p.check_edit(1);
    assert!(p.app.quit && p.app.editors.is_empty());
    p.expect_no_more();
}

#[test]
fn an_edit_still_writing_at_failure_settles_the_capture() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.auto_copy_edits = false;
    let picture = p.edit_around_failure(false);
    p.expect_no_more();
    assert!(!p.app.has_unsaved_picture());
    wait_until_released(&picture);
}

#[test]
fn an_edit_written_before_failure_is_early_even_if_read_later() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.auto_copy_edits = false;
    let picture = p.edit_around_failure(true);
    assert!(picture.upgrade().is_some() && p.app.has_unsaved_picture());
    p.app.show_waiting();
    assert_eq!(p.notices.try_recv().unwrap().capture, 1);
}

#[test]
fn a_failed_editor_write_keeps_the_recovery() {
    let mut p = SaveProbe::new();
    p.open_failed_capture();
    p.app.editors[0].mark_modified_for_tests();
    let blocked = p.dir.join("file");
    std::fs::write(&blocked, b"").unwrap();
    let (gate, start) = mpsc::channel();
    gate.send(()).unwrap();
    p.app.editors[0].save_slowly_for_tests(&blocked.join("edited.png"), start);
    assert!(!p.app.editors[0].settle_saves());
    p.app.serve_editors();
    assert!(p.app.waiting.recovery.get(1).is_some());
    assert!(p.app.editors[0].needs_save_on_exit());
}

#[test]
fn an_edit_reported_before_failure_does_not_settle_the_original() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.preview = true;
    p.app.settings.screenshots.auto_copy_edits = false;
    p.copy(1);
    drop(p.notices.try_recv().unwrap());
    p.click(1, Click::Open);
    p.app.editors[0].mark_modified_for_tests();
    p.write_edit(1);
    p.fail_to_windows(1).receipt.take().unwrap().submitted();
    p.click(1, Click::Open);
    assert_eq!(p.app.editors.len(), 1);
    assert!(p.app.editors[0].ask_close());
    p.app.serve_editors();
    assert!(p.app.has_unsaved_picture());
    p.click(1, Click::Open);
    p.write_from_editor(0, 1);
    assert!(!p.app.has_unsaved_picture());
}

#[test]
fn open_during_a_retry_keeps_the_write_and_brings_forward_one_editor() {
    let mut p = SaveProbe::new();
    p.copy(1);
    p.fail_to_windows(1).receipt.take().unwrap().submitted();
    p.click(1, Click::SaveElsewhere);
    p.retry(1);
    p.click(1, Click::Open);
    p.click(1, Click::Open);
    assert_eq!(p.app.editors.len(), 1);
    assert!(p.app.has_unsaved_picture());
    p.app.on_saved(1, saved(1));
    assert!(!p.app.has_unsaved_picture());
    assert!(p.app.editors[0].is_open() && !p.app.editors[0].needs_save_on_exit());
    p.expect_no_more();
}
