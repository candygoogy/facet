//! The recording session's states (pure: no window, no recording).

use std::path::PathBuf;

use snip_ipc::{MicState, PixelRect, RecState, RecordJob, StopReason, Target};
use snip_media::{EncoderKind, Summary, TICKS_PER_SECOND};
use snip_video::session::{ALREADY_RUNNING, Cmd, Session};

fn job(countdown: bool) -> RecordJob {
    let r = PixelRect {
        left: 0,
        top: 0,
        right: 640,
        bottom: 360,
    };
    RecordJob {
        target: Target::Zone {
            monitor: PixelRect {
                right: 1920,
                bottom: 1080,
                ..r
            },
            rect: r,
        },
        fps: 60,
        system_sound: true,
        microphone: false,
        pointer: true,
        countdown,
        out_path: PathBuf::from(r"C:\v\Screen Recording.mp4"),
        thumbnail_path: PathBuf::from(r"C:\d\notifications\t.png"),
        review: false,
        from_start_bar: true,
        bar_reveal_delay_ms: 0,
        quiet_game: false,
    }
}

fn summary() -> Summary {
    Summary {
        path: PathBuf::from(r"C:\v\Screen Recording.mp4"),
        duration: 4 * TICKS_PER_SECOND,
        frames_written: 240,
        frames_dropped: 0,
        encoder: EncoderKind::Hardware,
        without_sound: false,
        thumbnail: Some(PathBuf::from(r"C:\d\notifications\t.png")),
        remux_ms: 10,
        first_frame_at: Some(0),
        stopped: StopReason::User,
    }
}

fn recording(elapsed_ms: u64) -> RecState {
    RecState::Recording {
        elapsed_ms,
        mic: MicState::Off,
    }
}

fn finished_state(stopped: StopReason) -> RecState {
    RecState::Finished {
        job_id: None,
        path: PathBuf::from(r"C:\v\Screen Recording.mp4"),
        duration_ms: 4000,
        stopped,
        without_sound: false,
        thumbnail: Some(PathBuf::from(r"C:\d\notifications\t.png")),
        opened: false,
    }
}

#[test]
fn only_identified_jobs_return_a_token_even_without_a_thumbnail() {
    for (name, expected) in [
        ("s-clip-1.png", None),
        ("s-clip-id-1.png", Some("s-clip-id-1")),
    ] {
        let mut job = job(false);
        job.thumbnail_path = name.into();
        let mut session = start(job, 0);
        session.on(Cmd::Prepared).unwrap();
        session.on(Cmd::Stop).unwrap();
        let mut summary = summary();
        summary.thumbnail = None;
        let result = session.on(Cmd::Finished(summary)).unwrap();
        assert!(
            matches!(result, RecState::Finished { job_id, .. } if job_id.as_deref() == expected)
        );
    }
}

#[track_caller]
fn start(job: RecordJob, seconds_left: u8) -> Session {
    let mut s = Session::new();
    assert_eq!(s.state(), &RecState::Idle);
    let initial = RecState::Countdown { seconds_left };
    assert_eq!(s.on(Cmd::Start(job)), Ok(initial.clone()));
    assert_eq!(s.state(), &initial);
    s
}

#[track_caller]
fn recording_session(review: bool) -> Session {
    let mut s = start(
        RecordJob {
            review,
            ..job(false)
        },
        0,
    );
    assert_eq!(s.on(Cmd::Prepared), Ok(recording(0)));
    assert_eq!(s.state(), &recording(0));
    s
}

#[test]
fn recording_waits_for_both_countdown_and_prepare_unless_stopped() {
    for prepared in [false, true] {
        let mut s = start(job(true), 3);
        if prepared {
            assert_eq!(
                s.on(Cmd::Prepared),
                Ok(RecState::Countdown { seconds_left: 3 })
            );
        }
        for seconds_left in [2, 1] {
            assert_eq!(
                s.on(Cmd::CountdownTick),
                Ok(RecState::Countdown { seconds_left }),
                "prepared={prepared}"
            );
        }
        if prepared {
            assert_eq!(s.on(Cmd::CountdownTick), Ok(recording(0)));
        } else {
            s.on(Cmd::CountdownTick).unwrap();
            assert_eq!(s.state(), &RecState::Countdown { seconds_left: 0 });
            // A late tick changes nothing.
            let _ = s.on(Cmd::CountdownTick);
            assert_eq!(s.state(), &RecState::Countdown { seconds_left: 0 });
            assert_eq!(s.on(Cmd::Prepared), Ok(recording(0)));
        }
    }
    let mut s = start(job(true), 3);
    assert_eq!(s.on(Cmd::Stop), Ok(RecState::Discarded));
    assert!(s.is_over());
}

/// A start during the countdown, the recording or its finishing is refused and changes
/// nothing.
#[test]
fn a_start_while_busy_is_refused() {
    let counting = start(job(true), 3);
    let mut finishing = recording_session(false);
    assert_eq!(finishing.on(Cmd::Stop), Ok(RecState::Finishing));
    for mut s in [counting, recording_session(false), finishing] {
        let before = s.state().clone();
        assert_eq!(s.on(Cmd::Start(job(false))), Err(ALREADY_RUNNING));
        assert_eq!(s.state(), &before);
    }
}

#[test]
fn pause_and_resume() {
    let mut s = recording_session(false);
    s.on(Cmd::Progress {
        elapsed_ms: 1500,
        mic: MicState::Off,
    })
    .unwrap();
    assert_eq!(
        s.on(Cmd::Pause),
        Ok(RecState::Paused {
            elapsed_ms: 1500,
            mic: MicState::Off
        })
    );
    assert!(s.on(Cmd::Pause).is_err());
    assert_eq!(s.on(Cmd::Resume), Ok(recording(1500)));
    assert!(s.on(Cmd::Resume).is_err());
}

#[test]
fn a_late_target_closed_report_still_explains_a_short_clip() {
    for paused in [false, true] {
        let mut s = recording_session(true);
        if paused {
            s.on(Cmd::Pause).unwrap();
        }
        assert_eq!(s.on(Cmd::Stop), Ok(RecState::Finishing));
        assert!(s.will_review());
        let reason = StopReason::TargetClosed;
        assert_eq!(s.on(Cmd::StoppedByItself(reason)), Ok(RecState::Finishing));
        assert!(!s.will_review());
        assert_eq!(s.on(Cmd::TooShort), Ok(RecState::Failed { reason }));
    }
    let mut ordinary = recording_session(true);
    ordinary.on(Cmd::Stop).unwrap();
    assert_eq!(ordinary.on(Cmd::TooShort), Ok(RecState::TooShort));
}

#[test]
fn automatic_and_finalize_errors_keep_their_reason_and_skip_review() {
    for (automatic, reason) in [
        (true, StopReason::DiskFull),
        (false, StopReason::DiskFull),
        (false, StopReason::WriteFailed),
    ] {
        let mut s = recording_session(!automatic);
        let mut partial = summary();
        let stop = if automatic {
            Cmd::StoppedByItself(reason)
        } else {
            partial.stopped = reason;
            Cmd::Stop
        };
        assert_eq!(
            s.on(stop),
            Ok(RecState::Finishing),
            "automatic={automatic}, {reason:?}"
        );
        assert_eq!(
            s.on(Cmd::Finished(partial)),
            Ok(finished_state(reason)),
            "automatic={automatic}, {reason:?}"
        );
        assert_eq!(s.to_review(), None, "automatic={automatic}, {reason:?}");
        assert!(s.is_over(), "automatic={automatic}, {reason:?}");
    }
}

#[test]
fn review_opens_once_only_after_an_ordinary_non_game_stop() {
    for (case, review, quiet_game, stop, opens) in [
        ("review", true, false, Cmd::Stop, true),
        ("off", false, false, Cmd::Stop, false),
        (
            "automatic",
            true,
            false,
            Cmd::StoppedByItself(StopReason::DiskFull),
            false,
        ),
        ("quiet game", true, true, Cmd::Stop, false),
    ] {
        let mut s = start(
            RecordJob {
                review,
                quiet_game,
                ..job(false)
            },
            0,
        );
        s.on(Cmd::Prepared).unwrap();
        assert!(!s.will_review(), "{case}");
        assert_eq!(s.on(stop), Ok(RecState::Finishing), "{case}");
        assert_eq!(s.will_review(), opens, "{case}");
        s.on(Cmd::Finished(summary())).unwrap();
        assert!(!s.will_review(), "{case}");
        assert_eq!(
            s.to_review(),
            opens.then_some(std::path::Path::new(r"C:\v\Screen Recording.mp4")),
            "{case}"
        );
        let state = s.opened();
        assert!(
            matches!(state,RecState::Finished{opened,..} if opened==opens),
            "{case}"
        );
        if quiet_game {
            assert_eq!(state, finished_state(StopReason::User));
        }
        assert_eq!(s.to_review(), None, "{case}");
        assert!(s.is_over(), "{case}");
    }
}
