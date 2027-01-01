use super::*;

#[test]
fn one_update_after_resume_is_not_discarded_by_the_pause_throttle() {
    for in_flight in [false, true] {
        let r = rig(u64::MAX);
        let s = audio::now() - 5 * S;
        let pause = s + 2 * S;
        let snapshot = pause + 100 * MS;
        let resume = snapshot + 50 * MS;
        let only = resume + 30 * MS;
        let mut steps = vec![r.start(s)];
        steps.extend(frames(s, pause - 20 * MS));
        steps.extend([Step::Send(ToFrames::Pause(pause)), Step::Frame(snapshot)]);
        if in_flight {
            // A stale frame delivered alongside Resume still belongs to
            // the pause. The next one must not be throttled.
            steps.push(Step::FrameWith(resume - MS, ToFrames::Resume(resume)));
        } else {
            steps.push(Step::Send(ToFrames::Resume(resume)));
        }
        steps.push(Step::AfterPausedSnapshot(only));
        steps.push(Step::Send(ToFrames::Stop(resume + S)));
        let mut out = Written::default();
        let Ended::Kept(done) = r.run(steps, &mut out) else {
            panic!("not kept");
        };
        assert_eq!(done.duration, 3 * S);
        assert!(
            out.frames.contains(&(only, 2 * S + 30 * MS)),
            "resume at 50 ms"
        );
        assert!(out.frames.iter().all(|&(at, _)| at < pause || at >= resume));
    }
}

#[test]
fn paused_pixels_never_pad_stop_or_repeat_while_minimised() {
    for (minimised, restored) in [(false, false), (true, false), (true, true)] {
        let r = rig(u64::MAX);
        let start = audio::now() - 6 * S;
        let pause = start + 2 * S;
        let resume = pause + 2 * S;
        let mut steps = vec![r.start(start)];
        steps.extend(frames(start, pause - 20 * MS));
        steps.push(Step::Send(ToFrames::Pause(pause)));
        // More snapshots than the texture ring can retain.
        for i in 0..4 {
            steps.push(Step::Frame(pause + (1 + 500 * i) * MS));
        }
        steps.push(Step::AfterPausedSnapshot(resume - 50 * MS));
        steps.push(Step::FrameWith(resume - MS, ToFrames::Resume(resume)));
        if minimised {
            steps.push(Step::Minimised(resume + 40 * MS));
        }
        let fresh = resume + 300 * MS;
        if restored {
            steps.push(Step::Frame(fresh));
        }
        steps.push(Step::Send(ToFrames::Stop(resume + S)));
        let mut out = Written {
            deferred: true,
            ..Written::default()
        };
        let Ended::Kept(done) = r.run(steps, &mut out) else {
            panic!("not kept")
        };
        assert_eq!(done.duration, 3 * S);
        assert!(
            out.frames
                .iter()
                .all(|&(at, _)| at < pause || (restored && at == fresh))
        );
        assert_eq!(out.frames.iter().any(|&(at, _)| at == fresh), restored);
        assert_eq!(
            out.video_end, done.duration,
            "last picture must cover the ending hold"
        );
    }
}

#[test]
fn a_closed_window_or_lost_display_stops_by_itself_and_keeps_the_file() {
    for (event, reason) in [
        (Step::Closed, StopReason::TargetClosed),
        (Step::DisplayLost, StopReason::DisplayLost),
    ] {
        let r = rig(u64::MAX);
        let s = audio::now() - S;
        let mut steps = vec![r.start(s)];
        steps.extend(frames(s, s + S));
        steps.push(event);
        let (out, done) = r.kept(steps);
        assert_eq!(done.reason, reason);
        assert_eq!(*r.stops.lock().unwrap(), vec![reason]);
        assert!(out.finished);
        assert!(matches!(r.sound.try_recv(), Ok(ToSound::Stop(_))));
    }
}

/// Encoder fails: the recording stops by itself with the encoder's reason,
/// and the file written so far (fragmented, playable up to its last fragment) is kept
/// even though closing it fails too.
#[test]
fn an_encoder_failing_mid_recording_stops_and_keeps_the_file() {
    let mut r = rig(u64::MAX);
    let dir = clip_dir();
    r.ctx.path = dir.join(format!("unit-encoder-failed-{}.mp4", std::process::id()));
    std::fs::write(&r.ctx.path, b"fragments so far").unwrap();
    let s = audio::now() - S;
    let mut steps = vec![r.start(s)];
    steps.extend(frames(s, s + S));
    let mut out = Written {
        fails_from: Some(31),
        ..Written::default()
    };
    let ended = r.run(steps, &mut out);
    let _ = std::fs::remove_file(&r.ctx.path);
    let Ended::Kept(done) = ended else {
        panic!("not kept");
    };
    assert_eq!(done.reason, StopReason::EncoderFailed);
    assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::EncoderFailed]);
    assert_eq!(out.frames.len(), 30, "the frames before the failure");
    assert!(out.finished, "the file was closed as far as it goes");
}

#[test]
fn low_free_space_stops_with_disk_full_within_two_seconds() {
    let mut r = rig(100 * 1024 * 1024);
    let s = r.near_disk_check();
    let t0 = Instant::now();
    let (out, done) = r.kept(vec![r.start(s), Step::Frame(s)]);
    let elapsed = r.ctx.recorded + t0.elapsed();
    assert!(elapsed >= FREE_CHECK_EVERY);
    assert!(elapsed < Duration::from_secs(2));
    assert_eq!(done.reason, StopReason::DiskFull);
    assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::DiskFull]);
    // The screen stayed still: its frame goes in again at the end, so the video track
    // lasts as long as the recording.
    assert_eq!(out.frames.len(), 2);
    assert_eq!(out.frames[1].1, done.duration - S / 60);
    assert!(out.finished);
}

#[test]
fn a_stop_under_half_a_second_is_too_short() {
    let r = rig(u64::MAX);
    let s = audio::now();
    let mut steps = vec![r.start(s)];
    steps.extend(frames(s, s + 200 * MS));
    steps.push(Step::Send(ToFrames::Stop(s + 200 * MS)));
    let mut out = Written::default();
    assert!(matches!(r.run(steps, &mut out), Ended::TooShort));
    assert!(out.finished, "the file is closed so it can be removed");
}

/// A window minimised before its first frame delivers no video frames while sound arrives
/// past `TOO_SHORT`: it must fail rather than report a saved zero-frame clip.
#[test]
fn a_recording_with_no_video_frames_fails_even_past_too_short() {
    // Sound alone past TOO_SHORT, stopped by the user.
    let r = rig(u64::MAX);
    let s = audio::now();
    let steps = vec![
        r.start(s),
        Step::Send(ToFrames::Sound(vec![0.1, -0.1], 0)),
        Step::Nothing,
        Step::Send(ToFrames::Sound(vec![0.1, -0.1], 500 * MS)),
        Step::Send(ToFrames::Stop(s + S)),
    ];
    let mut out = Written::default();
    let ended = r.try_run(steps, &mut out);
    assert!(
        matches!(ended, Err(MediaError::Encoder(_))),
        "expected encoder error for zero video frames, got {ended:?}"
    );
    assert_eq!(out.sound_blocks, 2);
    assert!(out.finished, "the writer must close before file cleanup");
    assert!(
        !out.finishing_called,
        "no thumbnail work should start for a zero-frame clip"
    );

    // Every offered frame dropped by a busy encoder past TOO_SHORT.
    let r = rig(u64::MAX);
    let s = audio::now();
    let mut steps = vec![r.start(s)];
    steps.extend(frames(s, s + S));
    steps.push(Step::Send(ToFrames::Stop(s + S)));
    let mut out = Written {
        busy_every: Some(1),
        ..Written::default()
    };
    let ended = r.try_run(steps, &mut out);
    assert!(
        matches!(ended, Err(MediaError::Encoder(_))),
        "expected encoder error when every frame was dropped, got {ended:?}"
    );
    assert!(out.finished);
    assert!(!out.finishing_called);

    // Target closed or display lost past TOO_SHORT with no video frames captured.
    for (event, check) in [
        (
            Step::Closed,
            (|e: &MediaError| matches!(e, MediaError::TargetGone)) as fn(&MediaError) -> bool,
        ),
        (Step::DisplayLost, |e: &MediaError| {
            matches!(e, MediaError::DisplayLost)
        }),
    ] {
        let r = rig(u64::MAX);
        let s = audio::now() - S;
        let steps = vec![r.start(s), event];
        let mut out = Written::default();
        let ended = r.try_run(steps, &mut out);
        assert!(
            matches!(&ended, Err(e) if check(e)),
            "unexpected result for zero-frame loss: {ended:?}"
        );
        assert!(out.finished);
        assert!(!out.finishing_called);
    }
}

/// With real frame timing or deferred software read-back, accepting frame 0 does not
/// submit a video sample yet. If the first real write fails at Stop (even when a header
/// or audio-only file already exists on disk), the recording must fail rather than keep a
/// zero-sample clip.
#[test]
fn a_deferred_first_write_failure_rejects_the_clip_even_if_a_file_exists() {
    let dir = clip_dir();
    let pid = std::process::id();

    // Case 1: unpaused static recording; frame 0 accepted, Stop's repeat write fails the
    // very first deferred WriteSample, and finish() then has nothing pending and returns Ok.
    let mut r = rig(u64::MAX);
    r.ctx.path = dir.join(format!("unit-deferred-stop-fail-{pid}.mp4"));
    std::fs::write(&r.ctx.path, b"ftyp+audio-only").unwrap();
    let s = audio::now() - S;
    let steps = vec![
        r.start(s),
        Step::Frame(s),
        Step::Send(ToFrames::Stop(s + S)),
    ];
    let mut out = Written {
        deferred: true,
        fail_deferred_write_at: Some(1),
        ..Written::default()
    };
    let ended = r.try_run(steps, &mut out);
    let _ = std::fs::remove_file(&r.ctx.path);
    assert!(
        matches!(ended, Err(MediaError::Encoder(_))),
        "zero submitted video samples must fail even when the file exists, got {ended:?}"
    );
    assert_eq!(out.submitted, 0);
    assert!(out.finished);

    // Case 2: paused static recording; frame 0 accepted, first deferred WriteSample fails
    // inside finish() while the file exists on disk. Thumbnail work may have started in
    // parallel with finish(), so cleanup_unkept must remove both clip and thumbnail.
    let mut r = rig(u64::MAX);
    r.ctx.path = dir.join(format!("unit-deferred-finish-fail-{pid}.mp4"));
    let thumb = dir.join(format!("unit-deferred-finish-fail-{pid}.png"));
    std::fs::write(&r.ctx.path, b"ftyp+audio-only").unwrap();
    let steps = r.paused_clip();
    let mut out = Written {
        deferred: true,
        fail_deferred_write_at: Some(1),
        ..Written::default()
    };
    let ended = r.try_run(steps, &mut out);
    assert!(
        matches!(ended, Err(MediaError::Encoder(_))),
        "first deferred write failing during finish must fail, got {ended:?}"
    );
    assert_eq!(out.submitted, 0);
    assert!(out.finishing_called);
    assert!(out.finished);
    let thumb_path = thumb.clone();
    let handle = std::thread::spawn(move || {
        std::fs::write(&thumb_path, b"thumb").map_err(|e| e.to_string())
    });
    r.ctx
        .ending
        .cleanup_unkept(&r.ctx.path, &thumb, Some(handle));
    assert!(!r.ctx.path.exists(), "rejected clip file must be removed");
    assert!(!thumb.exists(), "rejected thumbnail file must be removed");
}

#[test]
fn zero_frame_stops_carry_disk_full_and_write_failed_reasons() {
    let mut r = rig(100 * 1024 * 1024);
    let s = r.near_disk_check();
    let mut out = Written::default();
    let t0 = Instant::now();
    let ended = r.try_run(vec![r.start(s)], &mut out);
    assert!(r.ctx.recorded + t0.elapsed() >= FREE_CHECK_EVERY);
    assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::DiskFull]);
    assert!(matches!(ended, Err(MediaError::DiskFull)), "{ended:?}");
    let r = rig(100 * 1024 * 1024);
    let s = audio::now() - S;
    let steps = vec![
        r.start(s),
        Step::Frame(s),
        Step::Send(ToFrames::Stop(s + S)),
    ];
    let mut out = Written {
        deferred: true,
        fail_deferred_write_at: Some(1),
        ..Written::default()
    };
    let ended = r.try_run(steps, &mut out);
    assert!(matches!(ended, Err(MediaError::DiskFull)), "{ended:?}");
    // A write error while the clip file is missing triggers WriteFailed with zero video frames.
    let r = rig(u64::MAX);
    let s = audio::now() - S;
    let steps = vec![r.start(s), Step::Send(ToFrames::Sound(vec![0.1, -0.1], 0))];
    let mut out = Written {
        sound_fails_from: Some(1),
        ..Written::default()
    };
    let ended = r.try_run(steps, &mut out);
    assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::WriteFailed]);
    assert!(matches!(ended, Err(MediaError::Disk(_))), "{ended:?}");
}

#[test]
fn audio_write_errors_after_stop_preserve_disk_full_and_write_failed() {
    let dir = clip_dir();
    let pid = std::process::id();
    for (wait, video, err_kind) in [
        (true, false, SimErr::DiskFull),
        (true, false, SimErr::Disk),
        (false, false, SimErr::DiskFull),
        (false, true, SimErr::Encoder),
    ] {
        let mut r = rig(u64::MAX);
        r.ctx.path = dir.join(format!("unit-audio-post-stop-{pid}.mp4"));
        std::fs::write(&r.ctx.path, b"header").unwrap();
        let s = audio::now() - S;
        let (wait_tx, wait_rx) = mpsc::channel();
        let tx = r.tx.clone();
        let sound = move || {
            tx.send(ToFrames::Sound(vec![0.1, -0.1], 0)).unwrap();
            tx.send(ToFrames::SoundDone(false)).unwrap();
        };
        let mut feed = Script {
            can_repeat: false,
            steps: VecDeque::new(),
            tx: r.tx.clone(),
        };
        let sender = if wait {
            r.ctx.on_sound_wait = Some(wait_tx);
            feed.steps = vec![r.start(s), Step::Send(ToFrames::Stop(s + S))].into();
            Some(std::thread::spawn(move || {
                wait_rx.recv().expect("post-stop sound wait");
                sound();
            }))
        } else {
            let Step::Send(start) = r.start(s) else {
                unreachable!()
            };
            r.tx.send(start).unwrap();
            r.tx.send(ToFrames::Stop(s + S)).unwrap();
            if video {
                feed.steps.push_back(Step::Frame(s));
            }
            sound();
            None
        };
        let mut out = Written {
            sound_fails_from: Some(1),
            sound_err: err_kind,
            ..Written::default()
        };
        let ended = run(&mut feed, &mut out, &r.ctx, Primed::default());
        // Drop the hook sender so `sender` cannot block if `run` ever skips the wait loop.
        r.ctx.on_sound_wait = None;
        if let Some(sender) = sender {
            sender.join().unwrap();
        }
        std::fs::remove_file(&r.ctx.path).unwrap();
        assert_eq!(out.sound_blocks, 1);
        match (err_kind, ended) {
            (SimErr::DiskFull, Err(MediaError::DiskFull))
            | (SimErr::Disk, Err(MediaError::Disk(_))) => (),
            (SimErr::Encoder, Ok(Ended::Kept(done))) => {
                assert!(out.finished && done.written > 0);
                assert_eq!(done.reason, StopReason::EncoderFailed);
            }
            (_, other) => panic!("wait={wait} {err_kind:?}: {other:?}"),
        }
    }
}

#[test]
fn only_submitted_video_survives_and_the_most_specific_failure_is_reported() {
    use SimErr::*;
    let path = clip_dir().join(format!("unit-last-write-{}.mp4", std::process::id()));
    std::fs::write(&path, b"saved fragment").unwrap();
    let check = |write: Option<SimErr>, finish: Option<SimErr>, low: bool, submitted: u64| {
        let mut r = rig(if low { 100 * 1024 * 1024 } else { u64::MAX });
        r.ctx.path = path.clone();
        let s = audio::now() - (1 + submitted as i64) * S;
        let mut out = Written {
            deferred: true,
            fail_deferred_write_at: write.map(|_| submitted + 1),
            deferred_err: write.unwrap_or_default(),
            fail_finalize: finish.is_some(),
            finalize_err: finish.unwrap_or_default(),
            ..Written::default()
        };
        let steps = if write.is_none() {
            r.paused_clip()
        } else {
            let mut steps = vec![r.start(s), Step::Frame(s)];
            if submitted == 1 {
                steps.push(Step::Frame(s + S));
            }
            steps.push(Step::Send(ToFrames::Stop(s + (1 + submitted as i64) * S)));
            steps
        };
        let ended = r.try_run(steps, &mut out);
        let expected = match (write, finish) {
            _ if low => StopReason::DiskFull,
            (Some(DiskFull), _) | (_, Some(DiskFull)) => StopReason::DiskFull,
            (Some(Disk), _) | (_, Some(Disk)) => StopReason::WriteFailed,
            _ => StopReason::EncoderFailed,
        };
        let case = format!("write={write:?} finish={finish:?} low={low} submitted={submitted}");
        assert!(out.finished, "{case}");
        assert_eq!(out.submitted, submitted, "{case}");
        assert_eq!(
            out.write_attempts,
            submitted + u64::from(write.is_some()),
            "{case}"
        );
        let reason = match ended {
            Ok(Ended::Kept(done)) if submitted > 0 => {
                assert_eq!(done.written, submitted, "{case}");
                done.reason
            }
            Err(MediaError::DiskFull) if submitted == 0 => StopReason::DiskFull,
            Err(MediaError::Disk(_)) if submitted == 0 => StopReason::WriteFailed,
            Err(MediaError::Encoder(_)) if submitted == 0 => StopReason::EncoderFailed,
            other => panic!("{case}: {other:?}"),
        };
        assert_eq!(reason, expected, "{case}");
    };
    check(Some(Encoder), None, false, 1);
    for (error, low) in [
        (Encoder, false),
        (DiskFull, false),
        (Encoder, true),
        (Disk, false),
    ] {
        check(None, Some(error), low, 1);
    }
    for (first, last) in [(Encoder, DiskFull), (Encoder, Disk), (DiskFull, Encoder)] {
        check(Some(first), Some(last), false, 0);
    }
    let errors = || proptest::sample::select(vec![Encoder, Disk, DiskFull]);
    proptest::proptest!(|(
        first in errors(), last in errors(), low in proptest::bool::ANY, submitted in 0u64..=1
    )| {
        check(Some(first), Some(last), low, submitted);
    });
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_failed_finish_keeps_a_busy_file_but_not_an_empty_reservation() {
    use std::io::Write;
    for busy in [true, false] {
        let mut r = rig(u64::MAX);
        r.ctx.path = clip_dir().join(format!("unit-finish-{busy}-{}.mp4", std::process::id()));
        let writer = std::fs::File::create_new(&r.ctx.path).unwrap();
        let pending = busy.then_some(writer);
        let mut out = Written {
            deferred: true,
            fail_finalize: true,
            finalize_err: SimErr::DiskFull,
            ..Written::default()
        };
        let steps = r.paused_clip();
        let ended = r.try_run(steps, &mut out);
        if let Some(mut file) = pending {
            file.write_all(b"late fragment").unwrap();
            drop(file);
            assert_eq!(std::fs::read(&r.ctx.path).unwrap(), b"late fragment");
            std::fs::remove_file(&r.ctx.path).unwrap();
            let Ok(Ended::Kept(done)) = ended else {
                panic!("must keep a file still being written: {ended:?}");
            };
            assert_eq!(done.reason, StopReason::DiskFull);
        } else {
            std::fs::remove_file(&r.ctx.path).unwrap();
            assert_eq!(out.submitted, 1);
            assert!(matches!(ended, Err(MediaError::DiskFull)), "{ended:?}");
        }
    }
}

#[test]
fn a_name_taken_while_capture_opens_is_no_longer_a_recording_target() {
    let path = clip_dir().join(format!("unit-late-file-{}.mp4", std::process::id()));
    check_recording_name(&path).unwrap();
    std::fs::File::create_new(&path).unwrap();
    check_recording_name(&path).unwrap();
    std::fs::write(&path, b"another file").unwrap();
    let checked = check_recording_name(&path);
    let kept = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(checked, Err(MediaError::Disk(_))));
    assert_eq!(kept, b"another file");
}

#[test]
fn discarding_cannot_delete_a_later_recording_at_the_same_path() {
    let r = rig(u64::MAX);
    let clip = clip_dir().join(format!("unit-discard-{}.mp4", std::process::id()));
    let thumb = clip.with_extension("png");
    std::fs::write(&clip, b"discard").unwrap();
    // The frame thread removed the clip. This recording had no thumbnail.
    r.ctx.ending.cleanup_unkept(&clip, &thumb, None);
    assert!(!clip.exists());
    std::fs::write(&clip, b"next clip").unwrap();
    std::fs::write(&thumb, b"next thumb").unwrap();
    // The owner finally joins it, after both names have been taken again.
    let mut link = Link {
        frames: r.tx,
        wake: None,
        sound: r.ctx.sound.clone(),
        thread: None,
        sound_thread: None,
        mic: Arc::new(Mutex::new(AudioSourceState::Silent(Silent::Off))),
        mic_level: MicLevel::default(),
        stopped_at: Arc::new(AtomicI64::new(i64::MAX)),
        out_path: clip.clone(),
        thumbnail_path: thumb.clone(),
        ending: r.ctx.ending,
        first: r.ctx.first,
    };
    link.discard();
    assert_eq!(std::fs::read(&clip).unwrap(), b"next clip");
    assert_eq!(std::fs::read(&thumb).unwrap(), b"next thumb");
    std::fs::remove_file(clip).unwrap();
    std::fs::remove_file(thumb).unwrap();
}

#[test]
fn quit_stops_both_tracks_once_at_the_same_time() {
    let r = rig(u64::MAX);
    let link = Link {
        frames: r.tx,
        wake: None,
        sound: r.ctx.sound.clone(),
        thread: None,
        sound_thread: None,
        mic: Arc::new(Mutex::new(AudioSourceState::Silent(Silent::Off))),
        mic_level: MicLevel::default(),
        stopped_at: Arc::new(AtomicI64::new(i64::MAX)),
        out_path: r.ctx.path.clone(),
        thumbnail_path: r.ctx.path.clone(),
        ending: Arc::clone(&r.ctx.ending),
        first: Arc::clone(&r.ctx.first),
    };
    let recorder = Recorder {
        link: Some(link),
        timing: Stamper::new(audio::now() - S),
        mic_level: MicLevel::default(),
    };
    let _ = recorder.stop_without_remux();
    let Ok(ToFrames::Stop(at)) = r.ctx.rx.try_recv() else {
        panic!("still capturing at Quit");
    };
    assert!(matches!(r.sound.try_recv(), Ok(ToSound::Stop(t)) if t == at));
    assert_eq!(r.ctx.ending.mode.load(Ordering::SeqCst), FINISH_ONLY);
    assert!(r.ctx.rx.try_recv().is_err());
    assert!(r.sound.try_recv().is_err());
}

#[test]
fn stop_freezes_both_tracks_before_the_review_worker_joins() {
    let r = rig(u64::MAX);
    let at = audio::now() - S;
    let link = Link {
        frames: r.tx,
        wake: None,
        sound: r.ctx.sound.clone(),
        thread: None,
        sound_thread: None,
        mic: Arc::new(Mutex::new(AudioSourceState::Silent(Silent::Off))),
        mic_level: MicLevel::default(),
        stopped_at: Arc::new(AtomicI64::new(i64::MAX)),
        out_path: r.ctx.path.clone(),
        thumbnail_path: r.ctx.path.clone(),
        ending: Arc::clone(&r.ctx.ending),
        first: Arc::clone(&r.ctx.first),
    };
    link.stop_at(at);
    assert!(matches!(r.ctx.rx.try_recv(), Ok(ToFrames::Stop(t)) if t == at));
    assert!(matches!(r.sound.try_recv(), Ok(ToSound::Stop(t)) if t == at));
    assert_eq!(link.stopped_at.load(Ordering::SeqCst), at);
    let recorder = Recorder {
        link: Some(link),
        timing: Stamper::new(at - S),
        mic_level: MicLevel::default(),
    };
    // Neither another request nor joining later moves the end past the click.
    recorder.request_stop();
    assert_eq!(recorder.elapsed(), S);
    let _ = recorder.stop();
    assert!(r.ctx.rx.try_recv().is_err());
    assert!(r.sound.try_recv().is_err());
}

#[test]
fn discard_while_armed_or_recording_keeps_nothing() {
    let r = rig(u64::MAX);
    let mut out = Written::default();
    let armed = vec![Step::Send(ToFrames::Discard)];
    assert!(matches!(r.run(armed, &mut out), Ended::Discarded));
    let r = rig(u64::MAX);
    let s = audio::now();
    let mut steps = vec![r.start(s)];
    steps.extend(frames(s, s + S));
    steps.push(Step::Send(ToFrames::Discard));
    assert!(matches!(r.run(steps, &mut out), Ended::Discarded));
}

#[test]
fn a_lost_source_ends_priming_and_handles_start_and_cancellation() {
    for (lost, reason) in [
        (Step::Closed, StopReason::TargetClosed),
        (Step::DisplayLost, StopReason::DisplayLost),
    ] {
        // Priming stops as soon as the source reports loss and keeps the last frame.
        let r = rig(u64::MAX);
        let mut feed = Script {
            can_repeat: false,
            steps: [Step::Frame(42), lost].into(),
            tx: r.tx.clone(),
        };
        let checks = std::cell::Cell::new(0);
        let primed = prime(&mut feed, || {
            checks.set(checks.get() + 1);
            checks.get() > 2
        });
        assert_eq!(checks.get(), 2);
        assert_eq!(primed.held, Some(42));
        assert_eq!(primed.gone, Some(reason));

        // Discard after SoundDone cancels cleanly without calling the stop callback or
        // polling the lost source again.
        let calls = Arc::new(AtomicI64::new(0));
        let mut closed_feed = Closed(Arc::clone(&calls));
        r.tx.send(ToFrames::SoundDone(false)).unwrap();
        r.tx.send(ToFrames::Discard).unwrap();
        let ended = run(&mut closed_feed, &mut Written::default(), &r.ctx, primed).unwrap();
        assert!(matches!(ended, Ended::Discarded));
        assert!(r.stops.lock().unwrap().is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Start after a priming loss stops at the start with the original reason and
        // preserves message order (SoundDone before Start), without polling the source.
        let r = rig(u64::MAX);
        let calls = Arc::new(AtomicI64::new(0));
        let mut closed_feed = Closed(Arc::clone(&calls));
        let primed = Primed {
            held: Some(42),
            gone: Some(reason),
        };
        r.tx.send(ToFrames::SoundDone(false)).unwrap();
        let stops = Arc::clone(&r.stops);
        r.tx.send(ToFrames::Start(
            audio::now(),
            Box::new(move |why| stops.lock().unwrap().push(why)),
        ))
        .unwrap();
        let ended = run(&mut closed_feed, &mut Written::default(), &r.ctx, primed).unwrap();
        assert!(matches!(ended, Ended::TooShort));
        assert_eq!(*r.stops.lock().unwrap(), vec![reason]);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn a_window_closed_during_the_countdown_is_not_polled_and_stops_at_the_start() {
    let mut r = rig(u64::MAX);
    let (waiting, wait) = mpsc::channel();
    r.ctx.on_countdown_wait = Some(waiting);
    let calls = Arc::new(AtomicI64::new(0));
    let mut feed = Closed(Arc::clone(&calls));
    let (tx, stops) = (r.tx.clone(), Arc::clone(&r.stops));
    let starter = std::thread::spawn(move || {
        // Enter the wait with no message, then wake once before Start.
        // Send Start even on timeout so a broken countdown can finish.
        let entered = || wait.recv_timeout(Duration::from_secs(10)).is_ok();
        let closed = entered();
        tx.send(ToFrames::SoundDone(false)).unwrap();
        let waited_again = closed && entered();
        let cb: OnStop = Box::new(move |reason| stops.lock().unwrap().push(reason));
        tx.send(ToFrames::Start(audio::now(), cb)).unwrap();
        waited_again
    });
    let ended = run(
        &mut feed,
        &mut Written::default(),
        &r.ctx,
        Primed::default(),
    )
    .unwrap();
    assert!(starter.join().unwrap(), "the countdown did not wait twice");
    assert!(matches!(ended, Ended::TooShort));
    assert_eq!(*r.stops.lock().unwrap(), vec![StopReason::TargetClosed]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn the_remux_is_skipped_without_room_for_its_copy() {
    let dir = clip_dir();
    let clip = dir.join(format!("remux-room-{}.mp4", std::process::id()));
    /// Deletes the clip even when an assertion fails.
    struct Gone(PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _gone = Gone(clip.clone());
    let bytes = vec![7u8; 4096];
    std::fs::write(&clip, &bytes).unwrap();
    // Free space under the clip's size plus MIN_FREE_BYTES: not tried, file untouched.
    let low = MIN_FREE_BYTES + 4095;
    assert_eq!(
        remux_if_room(&clip, &move |_| low, &|| false),
        Remux::Skipped
    );
    assert_eq!(std::fs::read(&clip).unwrap(), bytes);
    // With room it is tried (and fails on a file that is not an MP4; the file stays).
    assert_eq!(
        remux_if_room(&clip, &|_| u64::MAX, &|| false),
        Remux::Failed
    );
    assert_eq!(std::fs::read(&clip).unwrap(), bytes);
    // Discarded meanwhile: given up at once, the file as it was, no temporary.
    let t0 = Instant::now();
    assert_eq!(
        remux_if_room(&clip, &|_| u64::MAX, &|| true),
        Remux::Cancelled
    );
    assert!(t0.elapsed() < Duration::from_secs(1));
    assert_eq!(std::fs::read(&clip).unwrap(), bytes);
    let name = clip.file_name().unwrap().to_string_lossy().into_owned();
    assert!(std::fs::read_dir(dir).unwrap().flatten().all(|e| {
        !e.file_name()
            .to_string_lossy()
            .starts_with(&format!("~{name}."))
    }));
}

#[test]
fn write_errors_name_their_cause() {
    let enc = MediaError::Encoder("WriteSample video: failed".into());
    assert_eq!(
        classify(&MediaError::DiskFull, false, true),
        StopReason::DiskFull
    );
    assert_eq!(
        classify(&MediaError::Disk("write failed".into()), false, true),
        StopReason::WriteFailed
    );
    assert_eq!(
        classify(&MediaError::Disk("write failed".into()), true, true),
        StopReason::DiskFull
    );
    assert_eq!(
        classify(&MediaError::TargetGone, false, true),
        StopReason::TargetClosed
    );
    assert_eq!(
        classify(&MediaError::DisplayLost, false, true),
        StopReason::DisplayLost
    );
    assert_eq!(classify(&enc, true, true), StopReason::DiskFull);
    assert_eq!(classify(&enc, false, false), StopReason::WriteFailed);
    assert_eq!(classify(&enc, false, true), StopReason::EncoderFailed);
}
