use super::*;

#[test]
fn a_newer_scrub_wins_even_when_the_retry_gets_no_seeked_event() {
    let asked = Instant::now() - SETTLE_LIMIT;
    let running = Seek::Running {
        goal: 0,
        at: 0,
        started: asked - SETTLE_LIMIT,
        retried: true,
        asked,
    };
    for seeked in [true, false] {
        let mut seek = running;
        let mut wanted = Some(3);
        let now = Instant::now();
        let next = seek.finish(&mut wanted, seeked);
        assert!(matches!(next, Some((3, start)) if start >= now));
        assert_eq!(wanted, None);
    }
}

// At 1 fps a seek for 0 gets the very first tick of 1. Repeat the seek
// one tick earlier, as the worker does, and let the retry settle.
fn boundary_retry(fed: &[Ticks]) -> (u64, Ticks) {
    let mut ticks = SeekTicks::default();
    ticks.ticked(2, time_of(2, 1));
    ticks.begin();
    let late = last_time_of(0, 1) + 1;
    ticks.ticked(nearest_frame(late, 1), late);
    assert_eq!(ticks.fresh(0), Some((1, 5_000_000)));
    ticks.begin();
    // The engine can also send SEEKING for the retry.
    ticks.begin();
    for &pts in fed {
        ticks.ticked(nearest_frame(pts, 1), pts);
    }
    let fresh = ticks.fresh(0);
    let rule = settle(
        fresh.map(|t| t.0),
        ticks.before == Some(0),
        SETTLE_LIMIT,
        true,
        false,
        true,
    );
    if let Some(frame) = fresh {
        assert_eq!(Some(frame), ticks.picture);
        assert_eq!(rule, Settle::Land(frame.0));
        frame
    } else {
        assert_eq!(rule, Settle::Assume);
        ticks.assumed(0, 1, true)
    }
}

#[test]
fn boundary_retry_keeps_or_supersedes_the_late_picture() {
    let cases: [(&str, &[Ticks], (u64, Ticks)); 5] = [
        ("repeated late tick", &[5_000_000], (1, 5_000_000)),
        ("silent retry", &[], (1, 5_000_000)),
        ("tick on target", &[4_999_998], (0, 4_999_998)),
        (
            "target replaced by late tick",
            &[0, 5_000_000],
            (1, 5_000_000),
        ),
        (
            "target, late, then on target",
            &[0, 5_000_000, 4_999_998],
            (0, 4_999_998),
        ),
    ];
    for (row, fed, want) in cases {
        assert_eq!(boundary_retry(fed), want, "{row}");
    }
}

#[test]
fn only_taking_a_current_frame_changes_the_shown_picture() {
    let shared = Mutex::new(Shared::default());
    let mut shown = Shown::default();
    assert_eq!(shown.take(&shared), None);
    assert_eq!(shown.frame, None);
    assert!(!shown.provisional);

    let first = Ready {
        slot: 1,
        generation: 0,
        frame: 17,
        provisional: true,
    };
    lock(&shared).ready = Some(first);
    assert_eq!(shown.take(&shared), Some(1));
    assert_eq!(shown.frame, Some(17));
    assert!(shown.provisional);

    let next = Ready {
        slot: 2,
        frame: 25,
        provisional: false,
        ..first
    };
    lock(&shared).generation = 1;
    lock(&shared).ready = Some(next);
    assert_eq!(shown.take(&shared), None);
    assert_eq!(shown.frame, Some(17));
    assert!(shown.provisional);
    assert_eq!(lock(&shared).front, Some(1));

    lock(&shared).ready = Some(Ready {
        generation: 1,
        ..next
    });
    assert_eq!(shown.take(&shared), Some(2));
    assert_eq!(shown.frame, Some(25));
    assert!(!shown.provisional);
    assert_eq!(lock(&shared).front, Some(2));
}

/// What one paused settling seek did: its end (`Land`/`Assume`), the ms it came at,
/// whether a provisional picture went over before, whether it was asked again.
#[derive(Debug, PartialEq, Eq)]
struct Settled {
    rule: Settle,
    ms: u64,
    provisional: bool,
    retried: bool,
}

/// Feeds one paused settling seek for `at` the ticks `(ms, frame)`, ms counted from its
/// first `SEEKED`, and runs it ms by ms up to `until`. Asked again, the seek begins anew
/// (as `Worker::ask` and `SEEKING` do) and lands again at once (`SEEKED`).
fn run_settle(ticks: &mut SeekTicks, at: u64, fed: &[(u64, u64)], until: u64) -> Settled {
    let (mut provisional, mut retried, mut since) = (false, false, 0);
    for ms in 0..=until {
        for &(_, f) in fed.iter().filter(|(t, _)| *t == ms) {
            ticks.ticked(f, time_of(f, 60));
        }
        let fresh = ticks.fresh(at).map(|t| t.0);
        let waited = Duration::from_millis(ms - since);
        let picture_is_at = ticks.before == Some(at);
        match settle(fresh, picture_is_at, waited, provisional, false, retried) {
            Settle::Wait => {}
            Settle::Provisional => provisional = true,
            Settle::Retry => {
                ticks.begin();
                (retried, since) = (true, ms);
            }
            rule => {
                return Settled {
                    rule,
                    ms,
                    provisional,
                    retried,
                };
            }
        }
    }
    Settled {
        rule: Settle::Wait,
        ms: until,
        provisional,
        retried,
    }
}

#[test]
fn a_step_never_lands_on_the_picture_from_before_it() {
    let mut ticks = SeekTicks::default();
    // Paused on 23, ticked.
    ticks.ticked(23, time_of(23, 60));
    // Right: the seek to 24 begins (issued, then SEEKING).
    ticks.begin();
    ticks.ticked(23, time_of(23, 60));
    ticks.begin();
    // After SEEKED: 23 ticks again at once, 24 only at 70 ms.
    let got = run_settle(&mut ticks, 24, &[(0, 23), (70, 24)], 2000);
    assert_eq!((got.rule, got.ms), (Settle::Land(24), 70), "{got:?}");
    assert!(got.provisional, "no provisional picture while waiting");
    assert_eq!(ticks.picture, Some((24, time_of(24, 60))));

    // The seek lands at 3 ms, before the old picture ticks again at 4 ms.
    let mut ticks = SeekTicks::default();
    ticks.ticked(23, time_of(23, 60));
    ticks.begin();
    let got = run_settle(&mut ticks, 24, &[(3, 24), (4, 23)], 2000);
    assert_eq!((got.rule, got.ms), (Settle::Land(24), 3));

    // Nothing new ever ticks: the old picture stays provisional, the seek is asked again
    // at 500 ms, and only after that is the old picture taken as 24 (a frame not stored).
    let mut ticks = SeekTicks::default();
    ticks.ticked(23, time_of(23, 60));
    ticks.begin();
    let got = run_settle(&mut ticks, 24, &[(1, 23)], 2000);
    assert_eq!(
        got,
        Settled {
            rule: Settle::Assume,
            ms: 2 * u64::try_from(SETTLE_LIMIT.as_millis()).unwrap_or(0),
            provisional: true,
            retried: true,
        }
    );
    assert_eq!(ticks.assumed(24, 60, true), (24, time_of(24, 60)));
    // Asked again, the new picture still lands and the old one doesn't.
    let mut ticks = SeekTicks::default();
    ticks.ticked(24, time_of(24, 60));
    ticks.begin();
    let got = run_settle(&mut ticks, 25, &[(510, 24), (530, 25)], 2000);
    assert_eq!(
        (got.rule, got.ms, got.retried),
        (Settle::Land(25), 530, true)
    );
    // Playing goes on without asking again.
    assert_eq!(
        settle(None, false, SETTLE_LIMIT, true, true, false),
        Settle::Assume
    );
    assert_eq!(
        settle(None, true, SETTLE, false, false, false),
        Settle::Assume
    );
}

/// Holding Right: five steps from 23 pressed while the first seek runs. The worker chains
/// the latest (28) after each `SEEKED`; frames ticked on the way (24, 26) are the engine's
/// picture when 28's seek begins, so only 28 lands it.
#[test]
fn five_rapid_steps_land_on_the_fifth_frame() {
    let mut ticks = SeekTicks::default();
    ticks.ticked(23, time_of(23, 60));
    // 24 issued; 25..28 pressed meanwhile (the latest wins, chained after SEEKED).
    ticks.begin();
    ticks.ticked(24, time_of(24, 60));
    // 28 issued after 24's SEEKED, then SEEKING.
    ticks.begin();
    ticks.ticked(26, time_of(26, 60));
    ticks.begin();
    assert_eq!(ticks.before, Some(26));
    let got = run_settle(&mut ticks, 28, &[(0, 26), (12, 28)], 2000);
    assert_eq!((got.rule, got.ms), (Settle::Land(28), 12));
}

/// Measured 2026-12-04 (offscreen, paused 200 ms after playing): a seek the engine took
/// read back as the time asked and seeking; a dropped one as the pause's time, not seeking.
#[test]
fn a_seek_the_engine_dropped_is_told_from_one_it_took() {
    // Taken: the time asked, seeking.
    assert!(!seek_dropped(0.491_667, 0.491_667, true));
    // Dropped after a pause: the engine stays on 0.499999 s.
    assert!(seek_dropped(0.508_333, 0.499_999, false));
    assert!(seek_dropped(0.491_667, 0.499_999, false));
    // Before the first frame: it stays on 0.
    assert!(seek_dropped(0.008_333, 0.0, false));
    // A seek to the time it is at already, landed at once: nothing to wake.
    assert!(!seek_dropped(0.475, 0.475, false));
    // Seeking, its time not yet set: taken.
    assert!(!seek_dropped(0.508_333, 0.499_999, true));
}

/// A tick just after pausing may show the wrong frame, so the next step must seek.
#[test]
fn a_step_after_a_pause_from_playing_always_seeks() {
    let mut held = EngineHeld::default();
    held.published(23, true, false);
    held.lost();
    // The engine ticked once more as it paused.
    held.published(24, false, false);
    assert!(
        !held.holds(24),
        "a frame ticked after the pause was taken as held"
    );
    held.lost();
    assert!(!held.holds(23));
    // A seek that landed: the engine holds exactly that frame.
    held.lost();
    held.published(30, false, true);
    assert!(held.holds(30));
    assert!(!held.holds(31));
    // Playing again: nothing held.
    held.lost();
    assert!(!held.holds(30));
}
