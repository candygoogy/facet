//! The recording session's states (pure: no window, no recording).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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

#[track_caller]
fn count_down(job: RecordJob) -> Session {
    let mut s = start(job, 3);
    assert_eq!(
        s.on(Cmd::Prepared),
        Ok(RecState::Countdown { seconds_left: 3 })
    );
    for seconds_left in [2, 1] {
        assert_eq!(
            s.on(Cmd::CountdownTick),
            Ok(RecState::Countdown { seconds_left })
        );
    }
    assert_eq!(s.on(Cmd::CountdownTick), Ok(recording(0)));
    s
}

#[test]
fn start_counts_down_then_records() {
    count_down(job(true));
}

#[test]
fn countdown_waits_for_prepare() {
    let mut s = start(job(true), 3);
    for _ in 0..3 {
        s.on(Cmd::CountdownTick).unwrap();
    }
    assert_eq!(s.state(), &RecState::Countdown { seconds_left: 0 });
    // A late tick changes nothing.
    let _ = s.on(Cmd::CountdownTick);
    assert_eq!(s.state(), &RecState::Countdown { seconds_left: 0 });
    assert_eq!(s.on(Cmd::Prepared), Ok(recording(0)));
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
fn stop_during_countdown_discards() {
    let mut s = start(job(true), 3);
    assert_eq!(s.on(Cmd::Stop), Ok(RecState::Discarded));
    assert!(s.is_over());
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
fn stopped_by_itself_carries_the_reason() {
    let mut s = recording_session(false);
    assert_eq!(
        s.on(Cmd::StoppedByItself(StopReason::DiskFull)),
        Ok(RecState::Finishing)
    );
    assert_eq!(
        s.on(Cmd::Finished(summary())),
        Ok(finished_state(StopReason::DiskFull))
    );
    assert!(s.is_over());
}

/// The review is known at the Stop, not only once the file is closed: the helper makes the
/// clip window then, while the Stop's click (or Core's Win+Shift+R) still lets it take the
/// foreground (2026-12-04: made at Finished, half a second later, it opened behind). Only a
/// user's Stop of a job asking for review; never a recording that stopped by itself, nor
/// after the file is closed.
#[test]
fn a_review_is_known_at_the_stop() {
    let finish = |review, stop, will_review| {
        let mut s = recording_session(review);
        assert!(!s.will_review(), "not while recording");
        assert_eq!(s.on(stop), Ok(RecState::Finishing));
        assert_eq!(s.will_review(), will_review);
        s.on(Cmd::Finished(summary())).unwrap();
        assert!(!s.will_review(), "the file is closed: to_review takes over");
        s
    };
    let mut s = finish(true, Cmd::Stop, true);
    assert_eq!(
        s.to_review(),
        Some(std::path::Path::new(r"C:\v\Screen Recording.mp4"))
    );
    assert!(matches!(
        s.opened(),
        RecState::Finished { opened: true, .. }
    ));
    assert_eq!(s.to_review(), None, "opened once");
    assert!(s.is_over());

    assert_eq!(finish(false, Cmd::Stop, false).to_review(), None);
    let mut by_itself = finish(true, Cmd::StoppedByItself(StopReason::DiskFull), false);
    assert_eq!(by_itself.to_review(), None);
    assert!(matches!(
        by_itself.opened(),
        RecState::Finished { opened: false, .. }
    ));
}

/// Quiet game recordings suppress automatic post-Stop review (leaving `opened: false`)
/// and still drive the full countdown/recording/pause/stop state machine cleanly even when
/// `countdown` is enabled and no chrome windows are created.
#[test]
fn quiet_game_suppresses_review_and_runs_state_machine_smoothly() {
    let quiet = RecordJob {
        review: true,
        quiet_game: true,
        ..job(true)
    };
    let mut s = count_down(quiet);
    assert_eq!(
        s.on(Cmd::Pause),
        Ok(RecState::Paused {
            elapsed_ms: 0,
            mic: MicState::Off,
        })
    );
    assert_eq!(s.on(Cmd::Resume), Ok(recording(0)));
    assert_eq!(s.on(Cmd::Stop), Ok(RecState::Finishing));
    assert!(!s.will_review(), "quiet game jobs never pre-open review");
    assert_eq!(
        s.on(Cmd::Finished(summary())),
        Ok(finished_state(StopReason::User))
    );
    assert_eq!(s.to_review(), None);
    assert!(matches!(
        s.opened(),
        RecState::Finished { opened: false, .. }
    ));
}

/// A user-stopped recording whose Finalize failed because the disk filled (or writing
/// failed) keeps the partial clip, carries the failure stop reason in `RecState::Finished`
/// so Core shows its warning, and does not silently open for review as a clean user stop.
#[test]
fn user_stop_carries_finalize_disk_full_or_write_failed_reason_and_skips_review() {
    for reason in [StopReason::DiskFull, StopReason::WriteFailed] {
        let mut s = recording_session(true);
        assert_eq!(s.on(Cmd::Stop), Ok(RecState::Finishing));
        let partial = Summary {
            stopped: reason,
            ..summary()
        };
        assert_eq!(s.on(Cmd::Finished(partial)), Ok(finished_state(reason)));
        assert_eq!(s.to_review(), None);
    }
}
