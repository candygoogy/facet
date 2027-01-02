use super::*;
use crate::test_dir::TestDir;

#[test]
fn a_new_core_cannot_reuse_a_name_while_an_old_prepare_can_remove_it() {
    let dir = TestDir::new("waiting-prepare");
    let path = dir.join("clip.mp4");
    let other = dir.join("another.mp4");
    let mut pending = Vec::new();
    assert!(take_clip_name(&path, 0, &mut pending));
    assert!(take_clip_name(&other, 1, &mut pending));
    // The new Core took both empty names after the old one let go.
    std::fs::File::create_new(&path).unwrap();
    std::fs::File::create_new(&other).unwrap();
    assert!(!take_clip_name(&path, 2, &mut pending));
    assert!(!take_clip_name(&other, 1, &mut pending));
    assert!(take_clip_name(&path, 0, &mut pending));
    std::fs::write(&path, b"recorded").unwrap();
    assert!(!take_clip_name(&path, 0, &mut pending));
    assert_eq!(std::fs::read(path).unwrap(), b"recorded");
}

fn clip_helper() -> App {
    let renderer = Renderer::new(Backend::Software).unwrap();
    let (tx, rx) = mpsc::channel();
    App::new(Rc::new(renderer), tx, rx, Waker(0), Instant::now())
}

fn clip_job() -> RecordJob {
    let zone = snip_ipc::PixelRect {
        left: 0,
        top: 0,
        right: 640,
        bottom: 480,
    };
    RecordJob {
        target: Target::Zone {
            monitor: zone,
            rect: zone,
        },
        fps: 60,
        system_sound: false,
        microphone: false,
        pointer: false,
        countdown: false,
        out_path: PathBuf::from("unused.mp4"),
        thumbnail_path: PathBuf::from("unused.png"),
        review: false,
        from_start_bar: true,
        bar_reveal_delay_ms: 0,
        quiet_game: false,
    }
}

fn summary() -> Summary {
    Summary {
        path: PathBuf::from("unused.mp4"),
        duration: 2 * TICKS_PER_SECOND,
        frames_written: 120,
        frames_dropped: 0,
        encoder: snip_media::EncoderKind::Hardware,
        without_sound: false,
        thumbnail: None,
        remux_ms: 0,
        first_frame_at: Some(0),
        stopped: StopReason::User,
    }
}

fn finish_session(app: &mut App) {
    app.session.on(Cmd::Finished(summary())).unwrap();
}

#[test]
fn a_short_automatic_stop_reports_its_cause() {
    for reason in [
        StopReason::TargetClosed,
        StopReason::DisplayLost,
        StopReason::DiskFull,
        StopReason::WriteFailed,
        StopReason::User,
    ] {
        let mut s = Session::new();
        s.on(Cmd::Start(clip_job())).unwrap();
        s.on(Cmd::Prepared).unwrap();
        let (stop, expected) = if reason == StopReason::User {
            (Cmd::Stop, RecState::TooShort)
        } else {
            (Cmd::StoppedByItself(reason), RecState::Failed { reason })
        };
        s.on(stop).unwrap();
        assert_eq!(
            s.on(cmd_for_stop(Err(MediaError::TooShort))).unwrap(),
            expected
        );
        assert!(s.to_review().is_none());
    }
}

#[test]
fn a_finished_job_does_not_prevent_clip_cleanup() {
    let mut app = clip_helper();
    app.job = Some(clip_job());
    app.session.on(Cmd::Start(clip_job())).unwrap();
    app.session.on(Cmd::Prepared).unwrap();
    app.session.on(Cmd::Stop).unwrap();
    finish_session(&mut app);
    assert!(app.job.is_some() && app.session.is_over());
    assert!(app.wants_clip_cleanup(2, 1), "finished job blocked cleanup");
    let last = crate::clip_window::hold_cancelled_strip(Some(app.decoders_gone()));
    app.drain();
    assert!(app.next_cleanup().is_none());
    last();
    app.drain();
    let cleanup = app.next_cleanup().unwrap();
    assert!(app.next_cleanup().is_none());
    assert!(cleanup.run(|| assert!(cleanup.at_start().is_some())));
    app.tx.send(Event::CleanupDone(true)).unwrap();
    app.drain();
    assert!(app.next_cleanup().is_none());
}

#[test]
fn a_recording_or_prepare_defers_clip_cleanup_until_workers_finish() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static TRIMS: AtomicUsize = AtomicUsize::new(0);
    fn trim() {
        TRIMS.fetch_add(1, Ordering::SeqCst);
    }
    let mut app = clip_helper();
    assert!(app.wants_clip_cleanup(2, 1));
    let finish_strip = crate::clip_window::hold_cancelled_strip(Some(app.decoders_gone()));
    assert_eq!(TRIMS.load(Ordering::SeqCst), 0);
    app.job = Some(clip_job());
    app.session.on(Cmd::Start(clip_job())).unwrap();
    assert!(matches!(
        app.session.on(Cmd::Prepared).unwrap(),
        RecState::Recording { .. }
    ));
    finish_strip();
    app.drain();
    assert_eq!(app.cleanups_due, 1);
    assert!(app.next_cleanup().is_none());
    assert_eq!(TRIMS.load(Ordering::SeqCst), 0, "trim ran while recording");
    app.session.on(Cmd::Pause).unwrap();
    assert!(app.next_cleanup().is_none());
    app.session.on(Cmd::Stop).unwrap();
    assert!(app.next_cleanup().is_none());
    finish_session(&mut app);
    assert!(app.next_cleanup().unwrap().run(trim));
    app.tx.send(Event::CleanupDone(true)).unwrap();
    app.drain();
    assert!(app.next_cleanup().is_none());
    assert_eq!(TRIMS.load(Ordering::SeqCst), 1);
    drop(app);
    let mut app = clip_helper();
    app.tx.send(Event::DecodersGone).unwrap();
    app.drain();
    let cleanup = app.next_cleanup().unwrap();
    app.session.on(Cmd::Start(clip_job())).unwrap();
    app.workers = 1;
    assert!(cleanup.at_start().is_none());
    let done = cleanup.run(|| panic!("Start got there first"));
    assert!(!done);
    app.tx.send(Event::CleanupDone(done)).unwrap();
    app.drain();
    assert!(app.next_cleanup().is_none());
    app.session.on(Cmd::Discard).unwrap();
    assert!(
        app.next_cleanup().is_none(),
        "discarded prepare still running"
    );
    app.tx.send(Event::WorkerDone).unwrap();
    app.drain();
    assert!(app.next_cleanup().unwrap().run(|| {}));
}

#[test]
fn a_writer_completed_after_overlay_close_is_released_before_the_next_warm_up() {
    let selection = (snip_geometry::Size { w: 1280, h: 720 }, 60);
    let (tx, rx) = mpsc::channel();
    let mut last = None;
    let writers = std::cell::Cell::new(0);
    let _ = warm_selection(&mut last, selection, || {
        tx.send(None).unwrap(); // overlay closes while the writer is being made
        writers.set(1);
        Ok(true)
    });
    drop(tx);
    assert_eq!(writers.get(), 1);
    assert_eq!(next_selection(&rx, &mut last, || writers.set(0)), None);
    assert_eq!(
        writers.get(),
        0,
        "late writer still held by the clip helper"
    );
    assert!(warm_selection(&mut last, selection, || Ok(true)).is_some());
}

#[test]
fn only_a_software_selection_leaves_the_previous_warm_writer_available() {
    let size = snip_geometry::Size { w: 1280, h: 720 };
    let tiny = snip_geometry::Size { w: 64, h: 64 };
    let a = (size, 60);
    let b = (snip_geometry::Size { w: 960, h: 540 }, 60);
    for (case, key, result) in [
        ("no writer", b, Ok(false)),
        ("failure", b, Err(MediaError::Unsupported("test encoder"))),
        ("rate change", (size, 30), Ok(true)),
    ] {
        let mut last = Some(a);
        assert!(
            warm_selection(&mut last, (tiny, 60), || unreachable!()).is_none(),
            "{case}"
        );
        assert!(
            warm_selection(&mut last, a, || unreachable!()).is_none(),
            "{case}"
        );
        assert!(
            warm_selection(&mut last, key, || result).is_some(),
            "{case}"
        );
        assert_eq!(last, Some(key), "{case}");
        assert!(
            warm_selection(&mut last, key, || unreachable!()).is_none(),
            "{case}"
        );
        assert!(
            matches!(warm_selection(&mut last, a, || Ok(true)), Some(Ok(true))),
            "{case}"
        );
        assert!(
            warm_selection(&mut last, a, || unreachable!()).is_none(),
            "{case}"
        );
    }
}

#[test]
fn a_closed_clip_gives_its_memory_back_if_the_helper_stays() {
    let mut app = clip_helper();
    assert!(app.wants_clip_cleanup(2, 1));
    assert!(!app.wants_clip_cleanup(1, 0), "the process ends");
    assert!(!app.wants_clip_cleanup(2, 2), "none closed");
    assert!(!app.wants_clip_cleanup(0, 0));
    app.session.on(Cmd::Start(clip_job())).unwrap();
    assert!(app.wants_clip_cleanup(1, 0), "recording keeps the helper");
    assert!(app.wants_clip_cleanup(2, 1));
    app.tx.send(Event::DecodersGone).unwrap();
    app.drain();
    assert!(app.next_cleanup().is_none(), "the job is preparing");
}

#[test]
fn ready_event_omits_the_clip_path() {
    let events = snip_win::run_log::events(|| {
        log_ready(
            &Launch::Clip(PathBuf::from("D:/private-sentinel.mp4")),
            Instant::now(),
        );
        log_ready(&Launch::Record, Instant::now());
    });
    assert_eq!(events.matches("facet-video ready").count(), 2);
    assert!(!events.contains("private-sentinel"));
}

/// A lock, sleep, disconnect or display-off ends the recording in the helper itself, with
/// no Core to ask for it (Core gone or restarting); a Core that comes back is told where
/// the recording is.
#[test]
fn the_helper_stops_by_itself_when_the_user_leaves() {
    use snip_win::Away;
    let job = RecordJob {
        countdown: true,
        ..clip_job()
    };
    for away in [
        Away::Locked,
        Away::Disconnected,
        Away::Suspending,
        Away::DisplayOff,
    ] {
        let mut app = clip_helper();
        // Nobody records yet: nothing happens.
        assert!(app.tx.send(Event::Away(away)).is_ok());
        app.drain();
        assert_eq!(app.session.state(), &RecState::Idle);
        // The session alone counts down: no window, no recorder.
        assert!(app.session.on(Cmd::Start(job.clone())).is_ok());
        let (reply, answer) = mpsc::channel();
        app.request(VideoRequest::Report, reply);
        assert_eq!(
            answer.try_recv().ok(),
            Some(VideoReply::State {
                state: app.session.state().clone()
            })
        );
        assert!(matches!(app.session.state(), RecState::Countdown { .. }));
        assert!(app.tx.send(Event::Away(away)).is_ok());
        app.drain();
        assert_eq!(app.session.state(), &RecState::Discarded, "{away:?}");
    }
}

/// Ready to end, the helper still waits while a clip window's trim winds down (so the
/// trim removes its temporary file), at most `TRIM_WAIT`; not ready, it never ends.
#[test]
fn the_helper_waits_for_a_trim_before_it_ends() {
    use EndStep::{Cut, Exit, Stay};
    let t0 = Instant::now();
    let mut since = None;
    assert_eq!(end_step(false, 0, &mut since, t0), Stay);
    assert_eq!(end_step(true, 0, &mut since, t0), Exit);
    // Work still running (a trim, a Save as copy, a remux): it waits.
    assert_eq!(end_step(true, 1, &mut since, t0), Stay);
    assert_eq!(end_step(true, 1, &mut since, t0 + TRIM_WAIT / 2), Stay);
    // The work ended: at once.
    assert_eq!(end_step(true, 0, &mut since, t0 + TRIM_WAIT / 2), Exit);
    // Work that does not end: cut at the limit, then given a moment to clean up.
    let mut since = None;
    assert_eq!(end_step(true, 1, &mut since, t0), Stay);
    assert_eq!(end_step(true, 1, &mut since, t0 + TRIM_WAIT), Cut);
    assert_eq!(end_step(true, 0, &mut since, t0 + TRIM_WAIT), Exit);
    assert_eq!(
        end_step(true, 1, &mut since, t0 + TRIM_WAIT + CUT_WAIT),
        Exit
    );
    // No longer ready: the wait starts again next time.
    assert_eq!(end_step(false, 1, &mut since, t0 + TRIM_WAIT), Stay);
    assert_eq!(since, None);
}

/// The prepare of a recording discarded during its countdown comes
/// back in the next recording's countdown; it is thrown away, never armed, and its
/// failure fails nothing.
#[test]
fn a_prepare_of_an_earlier_job_is_disposed_of_not_adopted() {
    let ok = |v: u8| -> Result<u8, &str> { Ok(v) };
    assert_eq!(fate(ok(1), 1, 2, true, false), Fate::Dispose(Some(1)));
    assert_eq!(
        fate(Err::<u8, _>("slow"), 1, 2, true, false),
        Fate::Dispose(None)
    );
    // Its own job's: armed, or its failure ends the job.
    assert_eq!(fate(ok(2), 2, 2, true, false), Fate::Arm(2));
    assert_eq!(fate(Err::<u8, _>("x"), 2, 2, true, false), Fate::Fail("x"));
    // Never over a recorder already armed or running, nor after the countdown.
    assert_eq!(fate(ok(2), 2, 2, true, true), Fate::Dispose(Some(2)));
    assert_eq!(fate(ok(2), 2, 2, false, false), Fate::Dispose(Some(2)));
}

/// The folders Core names come first and are kept; without them the
/// helper has none (outside a test copy's `SNIP_DATA_DIR`), so it writes nothing.
#[test]
fn the_folders_core_names_are_used_and_none_are_guessed() {
    let a = |s: &[&str]| parse_command(&s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    let Ok((folders, launch)) = a(&[
        "--data",
        r"C:\L\snip",
        "--settings",
        r"C:\R\snip\settings.toml",
        "clip",
        r"C:\v\a.mp4",
    ]) else {
        panic!("not read");
    };
    assert_eq!(launch, Launch::Clip(PathBuf::from(r"C:\v\a.mp4")));
    assert_eq!(folders.data_dir(None), Some(PathBuf::from(r"C:\L\snip")));
    assert_eq!(
        folders.settings_path(None),
        Some(PathBuf::from(r"C:\R\snip\settings.toml"))
    );
    let Ok((none, launch)) = a(&["record"]) else {
        panic!("not read");
    };
    assert_eq!(launch, Launch::Record);
    assert_eq!(none.data_dir(None), None);
    assert_eq!(none.settings_path(None), None);
    // A test copy's folder.
    let t = PathBuf::from(r"D:\t");
    assert_eq!(none.data_dir(Some(t.clone())), Some(t.clone()));
    assert_eq!(
        none.settings_path(Some(t.clone())),
        Some(t.join("settings.toml"))
    );
    assert!(a(&["--data", r"C:\x", "--data", r"C:\y", "record"]).is_err());
}

#[test]
fn windows_review_forwarded_arguments_must_not_open_external_files() {
    let args = ["external-clip".to_owned(), r"D:\file.mp4".to_owned()];
    assert!(matches!(
        parse_command(&args),
        Ok((_, Launch::ExternalClip(_)))
    ));
    for command in ["clip", "external-clip"] {
        let words = [command.into(), args[1].clone()];
        let (_, launch) = parse_command(&words).unwrap();
        assert!(instance_args(&launch, &words).is_empty());
        let expected = PathBuf::from(&args[1]);
        assert_eq!(
            clip_request(launch),
            Some(if command == "clip" {
                VideoRequest::OpenClip { path: expected }
            } else {
                VideoRequest::OpenExternalClip { path: expected }
            })
        );
    }
}

#[test]
fn the_command_line_is_read() {
    let a = |s: &[&str]| parse_args(&s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    assert_eq!(a(&["record"]), Ok(Launch::Record));
    let path = r"D:\Film clips\Una città.mp4";
    assert_eq!(
        a(&["external-clip", path]),
        Ok(Launch::ExternalClip(PathBuf::from(path)))
    );
    assert!(a(&["external-clip", path, "record"]).is_err());
    assert_eq!(
        a(&["clip", r"C:\v\a.mp4"]),
        Ok(Launch::Clip(PathBuf::from(r"C:\v\a.mp4")))
    );
    assert!(a(&[]).is_err());
    assert!(a(&["record", "--other"]).is_err());
}

#[test]
fn a_temporary_clip_stays_at_its_name_while_its_request_waits() {
    use std::fs;
    let dir = crate::test_dir::TestDir::new("open-held");
    let data = std::path::absolute(dir.as_ref()).unwrap();
    let folder = snip_ipc::temporary_recordings_folder(&data);
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("Screen Recording 2026-12-30 131342.mp4");
    let moved = folder.join("moved.mp4");
    fs::write(&path, b"clip").unwrap();
    let ask = |request| {
        let (reply, _) = mpsc::channel();
        Asked::new(request, reply, Instant::now(), REPLY_WAIT).holding(|| Some(data.clone()))
    };
    let queued = ask(VideoRequest::OpenClip { path: path.clone() });
    assert!(fs::rename(&path, &moved).is_err(), "moved before it opened");
    assert!(fs::remove_file(&path).is_err());
    drop(queued);
    fs::rename(&path, &moved).unwrap();
    // The player of a file opened from Explorer has a lock of its own.
    let queued = ask(VideoRequest::OpenExternalClip {
        path: moved.clone(),
    });
    fs::rename(&moved, &path).unwrap();
    drop(queued);
}

#[test]
fn a_request_whose_asker_gave_up_is_dropped_not_acted_on() {
    let t0 = Instant::now();
    let (tx, rx) = mpsc::channel();
    let late = Asked::new(VideoRequest::Stop, tx, t0, REPLY_WAIT);
    // Handled after its connection answered "did not answer": dropped, its answer's way
    // closed.
    assert!(late.live(t0 + REPLY_WAIT).is_none());
    assert!(rx.try_recv().is_err());
    // Still inside its time (less the margin): acted on.
    let (tx, _rx) = mpsc::channel();
    let soon = Asked::new(VideoRequest::Stop, tx, t0, REPLY_WAIT);
    assert!(soon.live(t0 + REPLY_WAIT - REPLY_MARGIN).is_some());
    let (tx, _rx) = mpsc::channel();
    let edge = Asked::new(VideoRequest::Stop, tx, t0, REPLY_WAIT);
    assert!(
        edge.live(t0 + REPLY_WAIT - REPLY_MARGIN + Duration::from_millis(1))
            .is_none()
    );
}

/// Core quits while a clip window is open: answered, the helper stays. Core starts
/// again and records through this helper: that recording's Stop finishes the file
/// (remux, summary, thumbnail), not the quit's drop.
#[test]
fn finish_with_a_clip_open_then_start_and_stop_stops_normally() {
    let mut q = Quitting::default();
    assert_eq!(q.stop_kind(), StopKind::Finish);
    let (tx, rx) = mpsc::channel();
    q.ask(tx);
    // A recording stopped by the Finish itself is dropped, for a quick answer.
    assert_eq!(q.stop_kind(), StopKind::DropForQuit);
    assert!(q.waiting());
    let leaves = q.answer(true);
    assert!(!leaves, "a clip window keeps the helper");
    assert_eq!(rx.try_recv(), Ok(VideoReply::Ok));
    assert!(!q.waiting());
    // Start and Stop from Core started again.
    assert_eq!(q.stop_kind(), StopKind::Finish);
    // With no clip open the helper leaves once Core is answered.
    let (tx, _rx) = mpsc::channel();
    q.ask(tx);
    assert!(q.answer(false));
}

#[test]
fn shortcut_caps_uses_extra_record_when_set_else_record() {
    let mut settings = Settings::default();
    assert_eq!(
        shortcut_caps_for(&settings),
        vec!["Win".to_owned(), "Shift".to_owned(), "R".to_owned()]
    );
    settings.shortcuts.extra_record = Some("Alt+F9".parse().unwrap());
    assert_eq!(
        shortcut_caps_for(&settings),
        vec!["Alt".to_owned(), "F9".to_owned()]
    );
}

#[test]
fn should_run_frame_gates_win32_message_wakeups_while_animating() {
    use windows::Win32::Foundation::WAIT_OBJECT_0;

    let waits = transient::request_frame();
    let handles = waits.as_slice();
    let handles_len = handles.len();
    let msg_woke = WAIT_EVENT(WAIT_OBJECT_0.0 + handles_len as u32);
    // Win32 message wakeup (`WAIT_OBJECT_0 + handles_len`) must NEVER bypass FrameClock.
    assert!(!should_run_frame(true, msg_woke, handles_len, None, false));
    assert!(!should_run_frame(true, msg_woke, handles_len, None, true));
    // WAIT_TIMEOUT always runs the due frame.
    assert!(should_run_frame(
        true,
        WAIT_TIMEOUT,
        handles_len,
        None,
        false
    ));
    // FrameClock handle signal runs the frame.
    if let Some(&clock_handle) = handles.first() {
        assert!(should_run_frame(
            true,
            WAIT_OBJECT_0,
            handles_len,
            Some(clock_handle),
            false,
        ));
    }
    // When idle (`animating == false`), a frame runs only if messages/events made
    // `needs_frame` become true (e.g. first-show prime or hover), never on idle wakes.
    assert!(!should_run_frame(false, msg_woke, 0, None, false));
    assert!(should_run_frame(false, msg_woke, 0, None, true));
}

#[test]
fn the_last_recording_size_reads_back_and_nothing_else_does() {
    let size = snip_geometry::Size { w: 1920, h: 1080 };
    assert_eq!(
        parse_record_size(&record_size_text(size, 60)),
        Some((size, 60))
    );
    for bad in [
        "",
        "1920 1080",
        "1920 1080 0",
        "0 1080 60",
        "1920 1080 60 1",
        "a b c",
    ] {
        assert_eq!(parse_record_size(bad), None, "{bad:?}");
    }
}

#[test]
fn remember_record_size_uses_actual_prepared_size_and_skips_software_sizes() {
    let dir = TestDir::new("record-size");

    // A window requested at 160x100 that shrank to 96x48 before capture records in
    // software and must not write a hardware warm-up size.
    remember_record_size_in(&dir, snip_geometry::Size { w: 96, h: 48 }, 60);
    assert!(!dir.join(RECORD_SIZE_FILE).exists());
    assert_eq!(last_record_size_in(&dir), None);

    // A hardware-sized capture is remembered (rounded down to even).
    remember_record_size_in(&dir, snip_geometry::Size { w: 321, h: 201 }, 60);
    assert_eq!(
        last_record_size_in(&dir),
        Some((snip_geometry::Size { w: 320, h: 200 }, 60))
    );

    // A later software-sized capture leaves the remembered hardware size alone.
    remember_record_size_in(&dir, snip_geometry::Size { w: 96, h: 48 }, 30);
    assert_eq!(
        last_record_size_in(&dir),
        Some((snip_geometry::Size { w: 320, h: 200 }, 60))
    );

    // A file containing a software-only size is ignored when reading back.
    std::fs::write(dir.join(RECORD_SIZE_FILE), "96 48 60").unwrap();
    assert_eq!(last_record_size_in(&dir), None);
}

#[test]
fn shutdown_stop_reports_failure_instead_of_kept_when_clip_was_rejected() {
    let kept = summary();
    for (result, want) in [
        (
            Err(MediaError::Encoder("no video frames were captured".into())),
            Cmd::Failed(StopReason::EncoderFailed),
        ),
        (Err(MediaError::DiskFull), Cmd::Failed(StopReason::DiskFull)),
        (
            Err(MediaError::TargetGone),
            Cmd::Failed(StopReason::TargetClosed),
        ),
        (Err(MediaError::TooSmall), Cmd::Failed(StopReason::TooSmall)),
        (
            Err(MediaError::DisplayLost),
            Cmd::Failed(StopReason::DisplayLost),
        ),
        (
            Err(MediaError::Disk("full".into())),
            Cmd::Failed(StopReason::WriteFailed),
        ),
        (
            Err(MediaError::NoMediaFeatures),
            Cmd::Failed(StopReason::NoMediaFeatures),
        ),
        (Err(MediaError::TooShort), Cmd::TooShort),
        (Ok(kept.clone()), Cmd::Finished(kept)),
    ] {
        let mut event = None;
        let stop = stop_worker(
            7,
            StopKind::DropForQuit,
            (),
            |()| panic!("the remux must run only on a worker during an ordinary stop"),
            |()| result,
            |e| event = Some(e),
        );
        stop();
        let Some(Event::Stopped(7, stopped)) = event else {
            panic!("expected Event::Stopped for {want:?}");
        };
        assert_eq!(cmd_for_stop(stopped), want, "{want:?}");
    }
}

#[test]
fn finish_waits_for_an_ordinary_stop_already_in_progress() {
    let mut job = clip_job();
    job.review = true;
    let mut session = Session::new();
    session.on(Cmd::Start(job)).unwrap();
    session.on(Cmd::Prepared).unwrap();
    assert_eq!(session.on(Cmd::Stop).unwrap(), RecState::Finishing);
    let mut q = Quitting::default();
    let (tx, rx) = mpsc::channel();
    let mut event = None;
    stop_worker(
        7,
        q.stop_kind(),
        (),
        |()| {
            q.ask(tx);
            assert!(rx.try_recv().is_err());
            Ok(summary())
        },
        |()| unreachable!("Stop chose its worker before Quit"),
        |e| event = Some(e),
    )();
    let Some(Event::Stopped(7, result)) = event else {
        panic!("no stop")
    };
    session.on(cmd_for_stop(result)).unwrap();
    assert!(q.waiting() && session.to_review().is_some());
    assert!(q.answer(false));
    assert_eq!(rx.try_recv(), Ok(VideoReply::Ok));
}

fn recovery_app(other: &Renderer, start: bool, countdown: bool, cmds: &[Cmd]) -> (App, Instant) {
    let monitor = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let zone = Rect {
        left: 100,
        top: 100,
        right: 740,
        bottom: 580,
    };
    let mut app = clip_helper();
    app.geo = Some(Geo {
        zone,
        screen: follow::Screen {
            monitor,
            work: monitor,
            scale_percent: 100,
        },
    });
    if start {
        let mut job = clip_job();
        job.countdown = countdown;
        app.session.on(Cmd::Start(job)).unwrap();
        for cmd in cmds {
            app.session.on(cmd.clone()).unwrap();
        }
    }
    app.border = Some(Border::new(other, zone, monitor, 100, false).unwrap());
    (app, Instant::now())
}

#[test]
fn recovery_drops_ending_and_over_borders_so_helper_can_exit() {
    let other = Renderer::new(Backend::Software).unwrap();
    for (name, start, countdown, cmds, over) in [
        ("Idle", false, false, vec![], false),
        (
            "Finishing",
            true,
            false,
            vec![Cmd::Prepared, Cmd::Stop],
            false,
        ),
        (
            "Finished",
            true,
            false,
            vec![Cmd::Prepared, Cmd::Stop, Cmd::Finished(summary())],
            true,
        ),
        (
            "TooShort",
            true,
            false,
            vec![Cmd::Prepared, Cmd::Stop, Cmd::TooShort],
            true,
        ),
        ("Discarded", true, true, vec![Cmd::Discard], true),
        (
            "Failed",
            true,
            false,
            vec![Cmd::Failed(StopReason::DisplayLost)],
            true,
        ),
    ] {
        let (mut app, now) = recovery_app(&other, start, countdown, &cmds);
        app.recover(now);
        assert!(app.border.is_none(), "{name} must not recreate border");
        if over {
            assert!(app.ready_to_exit(), "{name} must be ready to exit");
        }
    }
}

#[test]
fn recovery_restores_paused_border_at_half_opacity() {
    let other = Renderer::new(Backend::Software).unwrap();
    let accent = [215, 120, 0, 255];
    for (name, countdown, cmds, want_opacity) in [
        ("Countdown", true, vec![], 0.5),
        ("Recording", false, vec![Cmd::Prepared], 1.0),
        ("Paused", false, vec![Cmd::Prepared, Cmd::Pause], 0.5),
    ] {
        let (mut app, now) = recovery_app(&other, true, countdown, &cmds);
        app.recover(now);
        let border = app
            .border
            .as_mut()
            .unwrap_or_else(|| panic!("{name} must rebuild border"));
        border.suppress_window();
        border.frame(now, accent).unwrap();
        assert_eq!(
            border.content_opacity(now),
            want_opacity,
            "{name} border opacity"
        );
    }
}

#[test]
fn minimised_window_starts_away_and_restores_on_unminimise() {
    let bounds = snip_ipc::PixelRect {
        left: 100,
        top: 100,
        right: 740,
        bottom: 580,
    };
    let mut job = clip_job();
    job.target = Target::Window {
        hwnd: 0x1234,
        bounds,
    };

    let (geo, away) = geo_and_away(&job, |_| Spot::Hidden);
    assert!(geo.is_some());
    assert!(away, "minimised target must start away");

    let (geo_at, away_at) = geo_and_away(&job, |_| Spot::At(Rect::from(bounds)));
    assert!(geo_at.is_some());
    assert!(!away_at);

    // Follow spot transitions Hidden -> At(same bounds) clear away cleanly.
    let mut app = clip_helper();
    app.geo = geo;
    app.away = false;
    let now = Instant::now();
    app.apply_follow_spot(Spot::Hidden, now);
    assert!(app.away);
    app.apply_follow_spot(Spot::At(Rect::from(bounds)), now);
    assert!(!app.away);
}
