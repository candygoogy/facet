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
        let job = self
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
                    quit: true,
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
    assert!(p.app.editors[0].asking());
    p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Cancel);
    p.app.serve_editors();
    assert!(!p.app.quit_requested());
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
        if from_card {
            pictures.insert(1, p.open_failed_capture());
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
            } else {
                next() % 27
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
                            assert!(!p.app.editors[0].ask_close());
                            p.app.editors[0]
                                .answer_question_for_tests(snip_win::CloseChoice::Discard);
                        }
                    }
                    p.app.serve_editors();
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
                assert!(
                    *f.source.picture().get().unwrap() == filled(32, 24, [id as u8, 20, 30, 255])
                );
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
            if p.app.waiting.warning == Warning::Showing {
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
            for _ in 0..=p.app.waiting.warnings.len() {
                if !p.app.waiting.warning_pending() {
                    break;
                }
                p.app.show_waiting();
                if p.toasts
                    .try_iter()
                    .any(|t| matches!(t, ToastSays::Say(_, crate::editor_window::SAVE_FAILED)))
                {
                    p.app.toast_ended();
                }
            }
            p.app.serve_editors();
            if !owed.is_empty() {
                if let Some(f) = p
                    .app
                    .waiting
                    .recovery
                    .pending
                    .iter()
                    .find(|f| f.offer == Offer::Opening)
                {
                    p.finish_open(f.source.id);
                }
                let editor = p.app.editors.iter().find(|e| e.asking()).unwrap();
                editor.answer_question_for_tests(snip_win::CloseChoice::Cancel);
                p.app.serve_editors();
                assert!(!p.app.quit_requested() && p.app.has_unsaved_picture());
            }
        }
    }
    assert!(
        edited && edited_on_close,
        "seeds must cover both editor save paths"
    );
}

#[test]
fn quit_waits_for_the_write_and_for_any_undelivered_warning() {
    for errors in [true, false] {
        let mut p = SaveProbe::new();
        p.app.settings.screenshots.preview_errors = errors;
        let picture = p.copy(1);
        p.app.on_command(Command::Quit);
        assert!(!p.app.quit_requested());
        p.app.on_saved(1, disk_full());
        p.app.serve_editors();
        assert!(!p.app.quit_requested());
        if errors {
            assert!(p.app.editors[0].asking());
            p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Discard);
        } else {
            assert!(picture.upgrade().is_some());
            assert!(p.app.has_unsaved_picture());
            p.app.show_waiting();
            assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED]);
            // The first drain after starting the toast can precede its first paint.
            p.app.serve_editors();
            assert!(!p.app.quit_requested());
            assert!(p.app.has_unsaved_picture());
            p.app.set_locked(true);
            p.app.toast_ended();
            p.app.serve_editors();
            assert!(!p.app.quit_requested());
            p.app.set_locked(false);
            assert_eq!(p.app.toasts_said, [crate::editor_window::SAVE_FAILED; 2]);
            p.app.toast_ended();
            p.app.serve_editors();
            assert!(p.app.editors[0].asking());
            p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Discard);
        }
        p.app.serve_editors();
        assert!(p.app.quit_requested());
    }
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
fn pin_save_as_stays_recoverable_after_the_pin_is_gone() {
    let mut p = SaveProbe::new();
    let picture = filled(32, 24, [0, 20, 30, 255]);
    let png = Arc::new(snip_output::encode_png(&picture));
    let bytes = Arc::downgrade(&png);
    p.app.save_pin_to(
        png,
        p.dir.join("pin.png"),
        ImageFormat::Png,
        Rect::default(),
    );
    let id = p.jobs.try_recv().unwrap().capture;
    p.app.on_saved(id, disk_full());
    p.app.show_waiting();
    let (shown, note) = p.cards.try_recv().unwrap();
    assert_eq!(shown, id);
    assert_eq!(
        snip_render::preview_lines(&note, false).0,
        "Couldn\u{2019}t save that image"
    );
    p.app.on_preview(id, PreviewAction::SaveElsewhere);
    let job = p.jobs.try_recv().unwrap();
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
fn session_end_only_counts_edits_and_unsaved_pastes() {
    let mut p = SaveProbe::new();
    p.app.settings.screenshots.notification = Notification::Card;
    p.copy(1);
    p.app.on_saved(1, disk_full());
    p.expect_first_error();
    p.app.on_preview(1, PreviewAction::Open);
    p.app.serve_editors();
    assert!(p.app.editors[0].needs_save_on_exit());
    assert_eq!(UNSAVED_EDITORS.get(), 0);
    p.app.ask_unsaved_editors(false);
    assert!(!p.app.editors[0].asking());
    p.app.on_command(Command::Quit);
    assert!(p.app.editors[0].asking());
    p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Cancel);
    p.app.editors[0].mark_modified_for_tests();
    p.app.serve_editors();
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
    assert!(p.app.waiting.warning_pending());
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
    assert!(p.app.waiting.warning_pending() && p.app.next_waiting().is_none());
    p.copy(2);
    p.app.on_saved(2, saved(2));
    p.app.show_waiting();
    assert!(matches!(
        p.toasts.try_recv(),
        Ok(ToastSays::Say(_, crate::editor_window::SAVE_FAILED))
    ));
    p.app.toast_ended();
    assert!(!p.app.waiting.warning_pending());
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
    assert_eq!(p.app.editors.len(), 1);
    assert!(p.app.editors[0].needs_save_on_exit());
    assert!(first.upgrade().is_some());
    p.app.on_command(Command::Quit);
    p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Discard);
    p.app.serve_editors();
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
        action: PreviewAction::Open,
    });
    assert_eq!(p.app.editors.len(), 1);
    assert!(p.app.editors[0].needs_save_on_exit());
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
    p.app.on_command(Command::Quit);
    assert_eq!(p.app.waiting.recovery.get(1).unwrap().offer, Offer::Opening);
    p.app.set_locked(true);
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
    p.finish_open(1);
    assert!(p.app.editors[0].asking());
    p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Cancel);
    p.app.serve_editors();
    assert!(!p.app.quit && picture.upgrade().is_some());
    p.app.on_command(Command::Quit);
    p.app.editors[0].answer_question_for_tests(snip_win::CloseChoice::Discard);
    p.app.serve_editors();
    assert!(p.app.quit && picture.upgrade().is_none());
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
    assert!(p.app.next_waiting().is_none());
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.run_pending();
    assert!(p.app.editors[0].needs_save_on_exit());
    p.write_from_editor(0, 1);
    assert_eq!(p.prepare_update(), snip_ipc::Reply::Ok);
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
fn quit_and_install_can_settle_failures_without_a_renderer() {
    use snip_win::CloseChoice;
    for install in [false, true] {
        for choice in [
            None,
            Some(CloseChoice::Cancel),
            Some(CloseChoice::Discard),
            Some(CloseChoice::Save),
        ] {
            let mut p = SaveProbe::new();
            p.app.settings.screenshots.notification = Notification::Card;
            p.app.settings.screenshots.preview_errors = choice.is_some();
            let picture = p.copy(1);
            p.app.test_cards = None;
            p.app.test_toast = None;
            p.app.on_saved(1, disk_full());
            p.app.show_waiting();
            p.app.show_waiting();
            p.app.waiting.recovery.plain_choice = Some(choice.unwrap_or(CloseChoice::Discard));
            if install {
                assert!(matches!(
                    p.prepare_update(),
                    snip_ipc::Reply::Refused { .. }
                ));
            } else {
                p.app.on_command(Command::Quit);
                p.app.show_waiting();
            }
            p.app.run_pending();
            if choice.is_none() && install {
                assert!(matches!(
                    p.prepare_update(),
                    snip_ipc::Reply::Refused { .. }
                ));
                p.app.run_pending();
            }
            assert!(p.app.waiting.recovery.plain_choice.is_none());
            match choice {
                None => assert_eq!(p.app.waiting.recovery.plain_warnings, 1),
                Some(CloseChoice::Save) => {
                    p.retry(1);
                    assert!(picture.upgrade().is_some() && !p.app.quit);
                    p.app.on_saved(1, saved(1));
                    p.app.serve_editors();
                }
                Some(CloseChoice::Discard) => {}
                Some(CloseChoice::Cancel) => {
                    assert!(picture.upgrade().is_some() && !p.app.quit);
                    assert!(p.app.unsaved_round.is_none());
                    if install {
                        assert!(
                            matches!(p.prepare_update(),snip_ipc::Reply::Refused {reason} if reason != snip_ipc::update::UNSAVED)
                        );
                    }
                    continue;
                }
            }
            assert!(picture.upgrade().is_none());
            if install {
                assert_eq!(p.prepare_update(), snip_ipc::Reply::Ok);
            }
            assert!(p.app.quit);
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
    assert_eq!(p.app.waiting.recovery.plain_warnings, 1);
    assert!(!p.app.waiting.warning_pending());
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.run_pending();
    p.write_from_editor(0, 1);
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
    assert!(p.app.editors[0].needs_save_on_exit() && picture.upgrade().is_some());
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
fn install_waits_for_one_recovery_editor_at_a_time() {
    let mut p = SaveProbe::failed_cards(2);
    for _ in 0..2 {
        assert!(matches!(
            p.prepare_update(),
            snip_ipc::Reply::Refused { .. }
        ));
        p.app.run_pending();
        assert_eq!(p.app.editors.len(), 1);
    }
    p.write_from_editor(0, 1);
    assert!(matches!(
        p.prepare_update(),
        snip_ipc::Reply::Refused { .. }
    ));
    p.app.run_pending();
    assert_eq!(p.app.editors.len(), 2);
    assert!(p.app.editors[1].needs_save_on_exit());
}

#[test]
fn native_questions_identify_the_same_picture_for_quit_and_install() {
    for install in [true, false] {
        let mut p = SaveProbe::failed_cards(2);
        for id in 1..=2 {
            p.app.waiting.recovery.plain_choice = Some(snip_win::CloseChoice::Discard);
            if install {
                assert!(matches!(
                    p.prepare_update(),
                    snip_ipc::Reply::Refused { .. }
                ));
                p.app.run_pending();
            } else if id == 1 {
                p.app.on_command(Command::Quit);
            } else {
                p.app.serve_editors();
            }
            assert!(p.app.waiting.recovery.get(id).is_none());
            assert_eq!(
                p.app.waiting.recovery.plain_reason,
                format!("Capture {id}. Couldn’t save that image.")
            );
        }
    }
}

#[test]
fn a_rejected_native_save_does_not_cancel_install() {
    let mut p = SaveProbe::failed_cards(1);
    p.app.saver.as_mut().unwrap().jobs = None;
    p.app.waiting.recovery.plain_choice = Some(snip_win::CloseChoice::Save);
    let waiting = snip_ipc::Reply::Refused {
        reason: snip_ipc::update::UNSAVED.into(),
    };
    assert_eq!(p.prepare_update(), waiting);
    p.app.run_pending();
    assert!(p.jobs.try_recv().is_err());
    p.app.show_waiting();
    p.app.show_waiting();
    assert!(p.app.waiting.warning_pending());
    assert_eq!(p.prepare_update(), waiting);
    p.app.waiting.recovery.plain_choice = Some(snip_win::CloseChoice::Discard);
    p.app.run_pending();
    assert_eq!(p.prepare_update(), snip_ipc::Reply::Ok);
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
        }
        p.finish_open(1);
        assert_eq!(p.app.editors.len(), 1);
        assert!(p.app.editors[0].needs_save_on_exit());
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
    assert!(!p.app.quit && p.app.editors[0].asking());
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
    assert!(picture.upgrade().is_none() && !p.app.has_unsaved_picture());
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
