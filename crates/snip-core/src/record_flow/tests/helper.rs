use super::*;

/// The answer to Stop (`Finishing`) handled after the report
/// `Finished` does not set the recording going again.
#[test]
fn an_answer_handled_after_a_newer_report_is_not_applied() {
    let mut r = quiet_recorder();
    r.phase = Phase::Live(RecState::Recording {
        elapsed_ms: 2000,
        mic: MicState::Off,
    });
    let _ = r.on_state(RecState::Discarded);
    let late = Ok(VideoReply::State {
        state: RecState::Finishing,
    });
    assert!(r.on_reply(0, None, false, late, None).is_empty());
    assert!(!r.active());
    // A Start's answer before any report: taken.
    r.phase = Phase::Starting;
    let first = Ok(VideoReply::State {
        state: RecState::Countdown { seconds_left: 3 },
    });
    let _ = r.on_reply(0, Some(r.recording_number), false, first, None);
    assert!(r.counting_down());
}

/// The facet-video.exe Core started only forwarded (its exit came
/// first), and the helper that outlived an earlier Core refuses the Start. Core says so
/// and is idle, not stuck "starting" behind the adoption that the answer brings.
#[test]
fn a_start_refused_by_a_helper_being_adopted_ends_the_recording() {
    let mut r = quiet_recorder();
    r.serial = 1;
    r.phase = Phase::Starting;
    assert!(r.on_exit(1, u32::from(HELPER_FORWARDED_EXIT)).is_empty());
    assert!(r.active());
    let refused = Ok(VideoReply::Refused {
        reason: ALREADY_RUNNING.into(),
    });
    // The answering helper: this test's own process stands in for it.
    let shown = r.on_reply(
        1,
        Some(r.recording_number),
        false,
        refused,
        Some(std::process::id()),
    );
    assert_eq!(
        shown,
        [Ending::Message {
            title: STOPPED_TITLE,
            line: FAILED,
        }]
    );
    assert!(!r.active());
}

#[test]
fn an_old_helper_rejecting_start_does_not_say_a_recording_stopped() {
    // The helper sent no Report. Old readers then either reject
    // the reserved name explicitly or cannot read the new fields.
    for (reply, title, line) in [
        (
            Ok(VideoReply::Refused {
                reason: "The recording's file exists already".into(),
            }),
            START_REFUSED_TITLE,
            START_REFUSED,
        ),
        (
            Err(IpcError::Truncated),
            START_UNCERTAIN_TITLE,
            START_UNCERTAIN,
        ),
    ] {
        let mut r = quiet_recorder();
        r.asked = true;
        assert!(r.on_found(Err(IpcError::Truncated), None).is_empty());
        r.phase = Phase::Starting;
        r.recording_number = 72;
        assert!(
            r.on_reply(r.serial, Some(71), false, Err(IpcError::Truncated), None)
                .is_empty()
        );
        assert!(r.active());
        let shown = r.on_reply(r.serial, Some(72), false, reply, None);
        assert_eq!(shown, [Ending::Message { title, line }]);
        assert_ne!(title, STOPPED_TITLE);
        assert!(!r.active());
        // If that helper was already recording, a lock or Quit must
        // still reach it.
        assert!(r.may_record());
    }
    let mut r = quiet_recorder();
    r.phase = Phase::Starting;
    let _ = r.on_state(RecState::Recording {
        elapsed_ms: 1000,
        mic: MicState::Off,
    });
    assert!(
        r.on_reply(
            r.serial,
            Some(r.recording_number),
            false,
            Err(IpcError::Truncated),
            None
        )
        .is_empty()
    );
    assert!(r.active());
}

#[test]
fn a_selection_reply_does_not_orphan_start_when_the_launch_forwards() {
    for hint_first in [true, false] {
        for answer in [
            Ok(VideoReply::Refused {
                reason: ALREADY_RUNNING.into(),
            }),
            Err(IpcError::Timeout),
            Ok(VideoReply::State {
                state: RecState::Countdown { seconds_left: 3 },
            }),
        ] {
            let mut r = quiet_recorder();
            let (_live, exit) = mpsc::channel();
            r.child = Some(VideoChild::simulated(exit));
            r.adopt_wanted = false;
            r.serial = 1;
            r.phase = Phase::Starting;
            // Expect and Start went out together. Expect identifies the helper
            // already running, here the test process, before Start answers.
            let pid = Some(std::process::id());
            let hint = |r: &mut Recorder| {
                assert!(
                    r.on_reply(1, None, false, Ok(VideoReply::Ok), pid)
                        .is_empty()
                );
            };
            if hint_first {
                hint(&mut r);
            }
            assert!(r.on_exit(1, u32::from(HELPER_FORWARDED_EXIT)).is_empty());
            if !hint_first {
                hint(&mut r);
            }
            assert!(r.child.is_some());
            let accepted = matches!(answer, Ok(VideoReply::State { .. }));
            let shown = r.on_reply(1, Some(r.recording_number), false, answer, pid);
            if accepted {
                assert!(shown.is_empty() && r.counting_down());
            } else {
                assert_eq!(
                    shown,
                    [Ending::Message {
                        title: STOPPED_TITLE,
                        line: FAILED,
                    }]
                );
                assert!(!r.active());
            }
        }
    }
}

/// A quit right after the start, before the answer whether a helper records: none
/// runs, so Core doesn't wait for one to appear.
#[test]
fn a_quit_while_core_still_asks_waits_for_no_helper() {
    let mut r = quiet_recorder();
    r.asked = true;
    let started = Instant::now();
    r.finish_for_quit();
    assert!(started.elapsed() < Duration::from_secs(1), "waited");
    assert!(!r.may_record());
}

/// A Core that starts takes over the recording a helper is making for an earlier Core,
/// unless something newer came before the answer; a helper too old to answer is told to
/// stop at a lock all the same, until it is known to be done.
#[test]
fn a_new_core_takes_over_the_recording_under_way() {
    let recording = || {
        Ok(VideoReply::State {
            state: RecState::Recording {
                elapsed_ms: 60_000,
                mic: MicState::On,
            },
        })
    };
    // This test's own process stands in for the helper.
    let pid = Some(std::process::id());
    let asked = || {
        let mut r = quiet_recorder();
        r.asked = true;
        r
    };
    let mut r = asked();
    assert!(r.on_found(recording(), pid).is_empty());
    assert!(r.active() && r.child.is_some(), "taken over and watched");

    // Its end was reported before the answer was handled.
    let mut r = asked();
    let _ = r.on_state(RecState::Discarded);
    let _ = r.on_found(recording(), pid);
    assert!(!r.may_record());

    // No helper, or one with only a clip window open.
    let mut r = asked();
    let _ = r.on_found(Err(IpcError::NoServer), None);
    assert!(!r.may_record());
    let mut r = asked();
    let idle = Ok(VideoReply::State {
        state: RecState::Idle,
    });
    let _ = r.on_found(idle, pid);
    assert!(!r.may_record());

    // A helper from before the request closes the connection without an answer.
    let mut r = asked();
    let _ = r.on_found(Err(IpcError::Truncated), pid);
    assert!(r.may_record() && !r.active());
    let _ = r.on_state(finished(StopReason::User, false, false));
    assert!(!r.may_record());

    // The helper's own report came first: it is watched all the same.
    let mut r = asked();
    let _ = r.on_state(RecState::Paused {
        elapsed_ms: 60_000,
        mic: MicState::On,
    });
    assert!(r.on_found(recording(), pid).is_empty());
    assert!(r.child.is_some(), "its end is heard");
    assert!(
        matches!(r.phase, Phase::Live(RecState::Paused { .. })),
        "the newer state stays"
    );

    // It ended right after its answer: nobody records.
    let mut r = asked();
    let _ = r.on_found(recording(), Some(u32::MAX));
    assert!(!r.may_record());

    // It could not say, and by the time it is told to stop it is gone.
    let mut r = asked();
    let _ = r.on_found(Err(IpcError::Truncated), None);
    assert!(r.may_record());
    let _ = r.on_reply(r.serial, None, false, Err(IpcError::NoServer), None);
    assert!(!r.may_record());
}

#[test]
fn a_discarded_prepare_cannot_take_the_next_recordings_name() {
    let dir = record_path(&format!("discard-{}", std::process::id()));
    let mut r = quiet_recorder();
    let mut at = LocalTime {
        year: 2026,
        month: 12,
        day: 29,
        hour: 10,
        minute: 5,
        second: 6,
    };
    // A prepare thread can still be about to open the file after the
    // countdown goes away and Core releases its empty reservation.
    for suffix in ["", " (2)", " (3)"] {
        let path = r.clip_names.take(&dir, at);
        assert_eq!(
            path,
            dir.join(format!("Screen Recording 2026-12-29 100506{suffix}.mp4"))
        );
        assert!(path.exists());
        r.taken = Some(path.clone());
        r.phase = Phase::Starting;
        let _ = r.on_state(RecState::Discarded);
        assert!(!path.exists());
    }
    let first = dir.join(file_name(Kind::Recording, at, "mp4"));
    let alias = std::fs::canonicalize(&dir).unwrap();
    let same_folder = r.clip_names.take(&alias, at);
    let other_folder = r.clip_names.take(&dir.join("other"), at);
    assert_ne!(same_folder.file_name(), first.file_name(), "same folder");
    assert_eq!(
        other_folder.file_name(),
        first.file_name(),
        "different folder"
    );
    r.clip_names.release(same_folder);
    r.clip_names.release(other_folder);
    std::fs::remove_dir(dir.join("other")).unwrap();
    at.second += 1;
    let fresh = r.clip_names.take(&dir, at);
    assert_eq!(fresh, dir.join(file_name(Kind::Recording, at, "mp4")));
    r.clip_names.release(fresh);
    at.second -= 1;
    assert!(r.on_exit(0, u32::from(HELPER_FORWARDED_EXIT)).is_empty());
    let again = r.clip_names.take(&dir, at);
    r.clip_names.release(again.clone());
    // Once the worker's process really ended, the plain name is free again.
    assert!(r.on_exit(0, 0).is_empty());
    let free = r.clip_names.take(&dir, at);
    std::fs::remove_file(&free).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert_ne!(again, first);
    assert_eq!(free, first);
}

#[test]
fn update_waits_for_discovery_and_the_review_or_export_to_end() {
    let mut r = quiet_recorder();
    r.core_pipe.clear(); // no real pipe; supply the retry's answer below
    r.asked = true;
    assert!(r.blocks_update(|| true));
    r.on_found(Err(IpcError::Truncated), None);
    assert!(r.blocks_update(|| true));
    r.asked = true;
    r.on_found(
        Ok(VideoReply::State {
            state: RecState::Idle,
        }),
        None,
    );
    assert!(!r.may_record());
    assert!(r.blocks_update(|| false));
    assert!(!r.blocks_update(|| true));
}

#[test]
fn a_start_still_in_the_queue_reaches_the_surviving_helper_once() {
    for (case, exit, launches) in [
        ("retry", 0, 2),
        ("forward", u32::from(HELPER_FORWARDED_EXIT), 1),
    ] {
        let mut a = Ahead::new(case);
        let release = a.hold_sender();
        let job = RecordJob {
            target: target_for(&zone(r(0, 0, 400, 300))).unwrap(),
            fps: 60,
            system_sound: true,
            microphone: false,
            pointer: true,
            countdown: true,
            out_path: "clip.mp4".into(),
            thumbnail_path: "clip.png".into(),
            review: true,
            from_start_bar: false,
            bar_reveal_delay_ms: 0,
            quiet_game: false,
        };
        let rec = &mut a.recorder;
        rec.launch(&["record"]).unwrap();
        rec.phase = Phase::Starting;
        rec.unreported = Some(job.clone());
        rec.send(VideoRequest::Start { job: job.clone() });
        assert!(rec.on_exit(rec.serial, exit).is_empty());
        release.send(()).unwrap();
        assert_eq!(a.starts(), launches);
        assert_eq!(a.next_request(), VideoRequest::Start { job });
        a.no_request();
    }
}

#[test]
fn queued_commands_do_not_reach_a_replacement_after_the_helper_exits() {
    let mut a = Ahead::new("retire");
    let release = a.hold_sender();
    let rec = &mut a.recorder;
    rec.launch(&["record"]).unwrap();
    rec.ahead_tried = true;
    rec.ahead_with_clip = true;
    rec.sync_ahead(false, false, false);
    rec.send(VideoRequest::Discard);
    rec.send(VideoRequest::Finish);
    assert!(rec.on_exit(rec.serial, 0).is_empty());
    rec.launch(&["record"]).unwrap();
    release.send(()).unwrap();
    a.no_request();
}

/// The overlay's Record side starts one helper ahead, however often the sides are
/// switched, and Start sends the job to it without starting another.
#[test]
fn the_record_side_starts_one_helper_ahead_and_start_uses_it() {
    let mut a = Ahead::new("ahead-start");
    a.recorder.sync_ahead(true, false, true);
    a.recorder.sync_ahead(true, true, true);
    a.take_launch();
    let serial = a.recorder.serial;
    a.recorder.sync_ahead(true, false, true);
    a.recorder.sync_ahead(true, true, true);
    a.no_launch_since(serial);
    assert_eq!(a.starts(), 1);

    let dir = record_path("ahead");
    let _ = std::fs::remove_dir_all(&dir);
    let mut settings = Settings::default();
    settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
    a.start_zone(&settings, &dir.join("data"));
    assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
    assert_eq!(a.starts(), 1);
    // Closing the overlay after Start leaves the recording's helper alone.
    a.recorder.sync_ahead(false, false, true);
    a.no_request();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The helper started ahead is told each settled selection once (so it makes its
/// encoder for that size before Start), nothing before it runs, and nothing after Start.
#[test]
fn the_helper_started_ahead_is_told_each_selection_once_until_start() {
    let mut a = Ahead::new("ahead-expect");
    let first = zone(r(0, 0, 2565, 1557));
    // No helper yet: nothing to tell.
    a.recorder.expect(Some(&first), 60);
    a.recorder.sync_ahead(true, true, true);
    a.take_launch();
    a.recorder.expect(None, 60);
    a.recorder.expect(Some(&first), 60);
    a.recorder.expect(Some(&first), 60);
    let told = |r: VideoRequest| match r {
        VideoRequest::Expect { target, fps } => (target, fps),
        other => panic!("not an Expect: {other:?}"),
    };
    let (target, fps) = told(a.next_request());
    assert_eq!(fps, 60);
    assert_eq!(target, target_for(&first).unwrap());
    // A zone too small to record is not told.
    a.recorder.expect(Some(&zone(r(0, 0, 10, 10))), 60);
    let second = zone(r(0, 0, 1214, 1064));
    a.recorder.expect(Some(&second), 60);
    assert_eq!(told(a.next_request()).0, target_for(&second).unwrap());

    let dir = record_path("ahead-expect");
    let _ = std::fs::remove_dir_all(&dir);
    let mut settings = Settings::default();
    settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
    a.start_zone(&settings, &dir.join("data"));
    assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
    a.recorder.expect(Some(&first), 60);
    a.no_request();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_delayed_start_reply_does_not_change_the_next_job_on_the_same_helper() {
    let dir = record_path("delayed-start-reply");
    let _ = std::fs::remove_dir_all(&dir);
    let mut settings = Settings::default();
    settings.recording.auto_save = false;
    let mut a = Ahead::new("delayed-start-reply");
    for old in [
        Ok(VideoReply::State {
            state: RecState::Countdown { seconds_left: 2 },
        }),
        Err(IpcError::Timeout),
        Ok(VideoReply::Refused {
            reason: ALREADY_RUNNING.into(),
        }),
    ] {
        a.start_zone(&settings, &dir);
        assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
        let VideoEvent::Reply {
            child, start, clip, ..
        } = a.events.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected the first job's reply");
        };
        // Reports arrive on another channel. Core has heard the end
        // and started another job before processing that reply.
        assert!(a.recorder.on_state(RecState::Discarded).is_empty());
        a.start_zone(&settings, &dir);
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("expected a second job");
        };
        assert_eq!(a.recorder.serial, child);
        let shown = a.recorder.on_reply(child, start, clip, old, None);
        assert!(shown.is_empty());
        assert_eq!(a.recorder.phase, Phase::Starting);
        assert_eq!(a.recorder.unreported.as_ref(), Some(&job));
        assert!(job.out_path.exists());
        // A reply to this job still takes effect.
        let VideoEvent::Reply {
            child, start, clip, ..
        } = a.events.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected the second job's reply");
        };
        let state = RecState::Countdown { seconds_left: 2 };
        let fresh = Ok(VideoReply::State {
            state: state.clone(),
        });
        assert!(
            a.recorder
                .on_reply(child, start, clip, fresh, None)
                .is_empty()
        );
        assert_eq!(a.recorder.phase, Phase::Live(state));
        assert!(a.recorder.unreported.is_none());
        assert!(a.recorder.on_state(RecState::Discarded).is_empty());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn start_wakes_the_pending_launch_and_claims_its_helper() {
    let mut a = Ahead::new("ahead-wake");
    // Longer than the harness timeout, so only a wake can start this helper.
    a.recorder.launch_ahead(Duration::from_secs(60));
    let data = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join("target/tmp/record-ahead-wake");
    let mut settings = Settings::default();
    settings.recording.folder = data.join("videos").to_string_lossy().into_owned();
    a.start_zone(&settings, &data);
    a.take_launch();
    assert_eq!(a.starts(), 1);
    assert!(a.recorder.ahead.is_none());
    assert!(matches!(a.next_request(), VideoRequest::Start { .. }));
    let _ = std::fs::remove_dir_all(&data);
}

/// The overlay closing without a recording tells the helper started ahead to end; the
/// next opening on the Record side starts one again once it has ended.
#[test]
fn closing_without_a_recording_ends_the_helper_started_ahead() {
    let mut a = Ahead::new("ahead-close");
    a.recorder.sync_ahead(true, true, true);
    a.take_launch();
    a.recorder.sync_ahead(false, false, true);
    assert_eq!(a.next_request(), VideoRequest::Finish);
    // Told once only.
    a.recorder.sync_ahead(false, false, true);
    a.no_request();
    assert!(a.recorder.on_exit(a.recorder.serial, 0).is_empty());
    a.recorder.sync_ahead(true, true, true);
    a.take_launch();
    assert_eq!(a.starts(), 2);
    // Recording off: no start ahead.
    a.recorder.sync_ahead(false, false, false);
    assert_eq!(a.next_request(), VideoRequest::Finish);
    assert!(a.recorder.on_exit(a.recorder.serial, 0).is_empty());
    let serial = a.recorder.serial;
    a.recorder.sync_ahead(true, true, false);
    a.no_launch_since(serial);
    assert_eq!(a.starts(), 2);
}

#[test]
fn a_stop_before_the_first_report_prevents_retrying_start() {
    let mut a = Ahead::new("stop-before-report");
    let dir = record_path("stop-before-report");
    let mut settings = Settings::default();
    settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
    a.start_zone(&settings, &dir.join("data"));
    let VideoRequest::Start { job } = a.next_request() else {
        panic!("no job sent");
    };
    let child = a.recorder.serial;
    // The helper closed its pipe before we could stop it. Its exit
    // is still in the event queue when the Stop key or a lock arrives.
    drop(a._server);
    a.recorder.send(VideoRequest::Stop);
    assert!(a.recorder.active() && job.out_path.exists());
    let shown = a.recorder.on_exit(child, 0);
    assert_eq!(*a.starts.lock().unwrap(), 1);
    assert!(!a.recorder.active() && !job.out_path.exists());
    assert_eq!(
        shown,
        [Ending::Message {
            title: STOPPED_TITLE,
            line: FAILED,
        }]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The helper given the job ends before reporting any state for it (one that was
/// ending as the job reached it): a new helper is started and given the same job, once;
/// a second such end stops the recording with a message, as before.
#[test]
fn a_helper_ending_before_the_job_is_reported_gets_the_job_resent_once() {
    let mut a = Ahead::new("resend");
    let dir = record_path("resend");
    let _ = std::fs::remove_dir_all(&dir);
    let mut settings = Settings::default();
    settings.recording.folder = dir.join("videos").to_string_lossy().into_owned();
    a.start_zone(&settings, &dir.join("data"));
    let VideoRequest::Start { job: first } = a.next_request() else {
        panic!("no job sent");
    };
    assert_eq!(a.starts(), 1);

    assert!(a.recorder.on_exit(a.recorder.serial, 0).is_empty());
    assert_eq!(a.starts(), 2);
    assert_eq!(a.next_request(), VideoRequest::Start { job: first });
    assert!(a.recorder.active());

    let shown = a.recorder.on_exit(a.recorder.serial, 0);
    assert_eq!(
        shown,
        [Ending::Message {
            title: STOPPED_TITLE,
            line: FAILED,
        }]
    );
    assert_eq!(a.starts(), 2);
    assert!(!a.recorder.active());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn counting_down_ignores_zero_seconds_left() {
    let mut r = quiet_recorder();
    assert!(!r.counting_down());
    let _ = r.on_state(RecState::Countdown { seconds_left: 0 });
    assert!(
        !r.counting_down(),
        "seconds_left == 0 is encoder startup with countdown off; Esc must not be swallowed"
    );
    let _ = r.on_state(RecState::Countdown { seconds_left: 3 });
    assert!(r.counting_down());
    let _ = r.on_state(RecState::Countdown { seconds_left: 1 });
    assert!(r.counting_down());
    let _ = r.on_state(RecState::Recording {
        elapsed_ms: 0,
        mic: MicState::Off,
    });
    assert!(!r.counting_down());
}

/// A helper that cannot say what it records (0.5.0's) refuses a job while an earlier
/// Core's recording ends. Its reports and the refusal come on two channels: in any order
/// the job is over, with its name given back, and Core is free once that recording is.
#[test]
fn a_job_refused_as_an_earlier_recording_ends_leaves_core_free() {
    let dir = record_path("refused-late");
    let _ = std::fs::remove_dir_all(&dir);
    let mut settings = Settings::default();
    settings.recording.folder = dir.join("saved").to_string_lossy().into_owned();
    for refused_at in 0..3 {
        let mut a = Ahead::new(&format!("refused-late-{refused_at}"));
        let selection = || zone(r(0, 0, 1920, 1080));
        let (data, opts) = (dir.join("data"), RecordOptions::default);
        let started = a.recorder.start(&settings, &data, "s", selection(), opts());
        assert_eq!(started, Ok(()));
        let VideoRequest::Start { job } = a.next_request() else {
            panic!("no job sent");
        };
        let rec = &mut a.recorder;
        let mut reports = vec![
            RecState::Finishing,
            RecState::Finished {
                job_id: None,
                path: dir.join("saved").join("earlier.mp4"),
                duration_ms: 3000,
                stopped: StopReason::User,
                without_sound: false,
                thumbnail: None,
                opened: true,
            },
        ]
        .into_iter();
        for at in 0..3 {
            if at == refused_at {
                let refused = Ok(VideoReply::Refused {
                    reason: ALREADY_RUNNING.into(),
                });
                let said =
                    rec.on_reply(rec.serial, Some(rec.recording_number), false, refused, None);
                assert!(matches!(said.as_slice(), [Ending::Message { .. }]));
                assert!(!job.out_path.exists(), "the name is given back");
            } else {
                rec.on_state(reports.next().unwrap());
            }
            assert_eq!(rec.active(), at < 2 && (at, refused_at) != (0, 0), "{at}");
        }
        let again = rec.start(&settings, &data, "s", selection(), opts());
        assert_eq!(again, Ok(()), "refused at {refused_at}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
