//! What keeps a test recording on the test pattern, kept pure so it is tested offscreen.
//!
//! The rule: the real desktop is never recorded. A recording may run only while the
//! full-screen pattern covers every monitor, so the pattern must outlive the recording on
//! every path, an error or a panic included.
//!
//! - [`Recording`] owns the pattern from just before a recording is asked for. Dropped while
//!   still armed (an error return, a panic unwinding), it asks the helper to throw the
//!   recording away, ends the test's own helper process and only then lets the pattern go.
//!   When the helper cannot be confirmed ended, the pattern stays on the screen.
//! - [`watch`] stands in for every wait while a recording runs: it looks at the pattern every
//!   step and stops at once when the pattern no longer covers the desktop.
//! - [`run_then_clean`] runs a whole test run and cleans up after it, also after a panic.
//! - [`Halt`]: once a pattern had to be kept on the screen, the run ends at once, without
//!   another case or key press ([`run_until_halted`]): an Esc could close it.
//! - [`emergency_stop`] is what Ctrl+C, Ctrl+Break or a closed console does.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often [`watch`] looks at the pattern.
pub const WATCH_STEP: Duration = Duration::from_millis(100);

/// The test's recording helper, as the guard reaches it.
pub trait Helper {
    /// Asks the helper to stop and throw the recording away (`Discard`). Best effort: the
    /// helper may be gone, or idle already.
    fn discard(&mut self);
    /// Lets the helper finish what it still does on its own and leave, as when Core quits
    /// (`Finish`), within a bound: a recording thrown away is reported to Core before its
    /// file is deleted, so a helper ended at once can leave that file behind. Best effort.
    fn settle(&mut self);
    /// Ends the test's own helper process (the test copy of Core's child, never the user's)
    /// and waits until it is gone. True once no helper of the test runs, also when none did.
    fn end(&mut self) -> bool;
}

/// Set once a pattern was kept on the screen because the helper recording it could not be
/// confirmed ended, or once the run found a reason of its own to end ([`Halt::stop`], such
/// as another copy of Facet whose hook would take the keys): the run must end at once,
/// pressing no key. Shared by the run's guards.
#[derive(Debug, Clone, Default)]
pub struct Halt(Arc<AtomicBool>, Arc<Mutex<Option<String>>>);

impl Halt {
    /// Marks the run halted: a pattern was kept ([`HALTED`]).
    pub fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Marks the run halted for `why`; the first reason given is the one kept.
    pub fn stop(&self, why: String) {
        if let Ok(mut slot) = self.1.lock() {
            slot.get_or_insert(why);
        }
        self.set();
    }

    /// Whether the run is halted.
    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Why the run halted: the reason given to [`Halt::stop`], else [`HALTED`].
    pub fn why(&self) -> String {
        self.1
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .unwrap_or_else(|| HALTED.to_owned())
    }
}

/// What the run says when it ends on a kept pattern.
pub const HALTED: &str = "a test pattern was left on the screen because the test's \
                          facet-video.exe could not be confirmed ended, so the run stopped \
                          here. First end the test copy of Facet (the facet-video.exe and \
                          facet.exe the harness started) in Task Manager, then end pattern.exe";

/// A recording under way, with the pattern it records. See the module's notes.
pub struct Recording<H: Helper, P> {
    helper: H,
    pattern: Option<P>,
    armed: bool,
    halt: Halt,
}

impl<H: Helper, P> Recording<H, P> {
    /// Takes `pattern` before the recording is asked for: from here on, any way out of the
    /// test ends the recording before the pattern goes. A pattern kept sets `halt`.
    pub fn new(helper: H, pattern: P, halt: Halt) -> Self {
        Recording {
            helper,
            pattern: Some(pattern),
            armed: true,
            halt,
        }
    }

    /// The recording is over: Core has heard of the clip saved or thrown away, or the test
    /// itself ended the helper. The helper, idle now, finishes its own work and is ended
    /// too, and the pattern handed back. Errs, leaving the pattern on the screen, when the helper cannot be confirmed
    /// ended.
    pub fn finish(mut self) -> Result<P, String> {
        self.armed = false;
        self.helper.settle();
        if self.helper.end() {
            self.pattern
                .take()
                .ok_or_else(|| "the pattern was already let go".to_owned())
        } else {
            self.keep_pattern();
            Err(NOT_ENDED.to_owned())
        }
    }

    /// The clip is saved (Core has heard so) and the helper is idle, its clip window open
    /// for the next step (`cargo xtask demo`'s clip take): the pattern is handed back and
    /// the helper left running. Only once the clip is saved: nothing records then.
    pub fn saved(mut self) -> P {
        self.armed = false;
        match self.pattern.take() {
            Some(p) => p,
            // `new` always holds a pattern and only `finish`, `saved` and `drop` take it,
            // each consuming the guard.
            None => unreachable!("a guard always holds its pattern until it is consumed"),
        }
    }

    /// Leaves the pattern on the screen for good, the helper may still record, and halts
    /// the run.
    fn keep_pattern(&mut self) {
        self.halt.set();
        if let Some(p) = self.pattern.take() {
            eprintln!("harness: {HALTED}");
            std::mem::forget(p);
        }
    }
}

/// Why [`Recording::finish`] failed.
const NOT_ENDED: &str = "the test's facet-video.exe could not be confirmed ended";

impl<H: Helper, P> Drop for Recording<H, P> {
    /// Still armed: `Discard`, then the helper ended, then the pattern dropped; the pattern
    /// stays when the helper is not confirmed ended.
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        self.helper.discard();
        if self.helper.end() {
            drop(self.pattern.take());
        } else {
            self.keep_pattern();
        }
    }
}

/// Time as [`watch`] sees it.
pub trait Clock {
    /// Time since the watch began.
    fn elapsed(&self) -> Duration;
    /// Waits `d`.
    fn sleep(&mut self, d: Duration);
}

/// The real clock.
pub struct WallClock(Instant);

impl WallClock {
    /// Starts now.
    pub fn start() -> Self {
        WallClock(Instant::now())
    }
}

impl Clock for WallClock {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// How a [`watch`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watched {
    /// What was waited for came.
    Done,
    /// The limit went by, the pattern there throughout.
    Elapsed,
    /// The pattern stopped covering the desktop this long into the watch.
    PatternLost(Duration),
}

/// Waits up to `limit` for `done`, looking every `step` whether the pattern still `covers`
/// the desktop; stops at the first look that finds it does not. The pattern is looked at
/// before `done`, so a lost pattern is never missed.
pub fn watch(
    limit: Duration,
    step: Duration,
    clock: &mut impl Clock,
    mut covers: impl FnMut() -> bool,
    mut done: impl FnMut() -> bool,
) -> Watched {
    loop {
        if !covers() {
            return Watched::PatternLost(clock.elapsed());
        }
        if done() {
            return Watched::Done;
        }
        let elapsed = clock.elapsed();
        if elapsed >= limit {
            return Watched::Elapsed;
        }
        clock.sleep(step.min(limit - elapsed));
    }
}

/// Runs `run` on each of `cases` in turn, and `after` once a case has returned (its
/// [`Recording`] dropped, so its helper is ended and its pattern gone): `after` may press
/// keys, say to close an overlay a failed case left open. Once `halt` is set, nothing more
/// runs, not even `after`: the results so far and [`Halt::why`] come back as an error.
#[allow(
    clippy::type_complexity,
    reason = "the results so far and why the run stopped"
)]
pub fn run_until_halted<C, R>(
    halt: &Halt,
    cases: impl IntoIterator<Item = C>,
    mut run: impl FnMut(C) -> R,
    mut after: impl FnMut(),
) -> Result<Vec<R>, (Vec<R>, String)> {
    let mut done = Vec::new();
    for case in cases {
        if halt.is_set() {
            return Err((done, halt.why()));
        }
        done.push(run(case));
        if halt.is_set() {
            return Err((done, halt.why()));
        }
        after();
    }
    Ok(done)
}

/// What Ctrl+C, Ctrl+Break or a closed console does while the harness runs: `halt` set
/// first, so the run starts no more cases alongside it; `Discard`, the test's helper ended,
/// then the test copy of Core (`end_core`, true once it is gone) and the helper looked for
/// again (Core may have started another), and only then the pattern (`end_pattern`) and
/// the clips (`clean`). True when done; false, the pattern left on the screen, when the
/// helper or Core could not be confirmed ended.
pub fn emergency_stop(
    helper: &mut impl Helper,
    halt: &Halt,
    end_core: impl FnOnce() -> bool,
    end_pattern: impl FnOnce(),
    clean: impl FnOnce(),
) -> bool {
    halt.set();
    helper.discard();
    let ended = helper.end() && end_core() && helper.end();
    if !ended {
        eprintln!("harness: {HALTED}");
        return false;
    }
    end_pattern();
    clean();
    true
}

/// Runs `run` with the result lines gathered so far; whatever happens, an error or a panic
/// in it included, `clean` runs afterwards. A panic comes back as an error, its message in
/// `lines` after what was gathered: whatever `run` owned (a [`Recording`], the programs it
/// started) was dropped as it unwound, before `clean`.
pub fn run_then_clean<T>(
    lines: &mut Vec<String>,
    run: impl FnOnce(&mut Vec<String>) -> Result<T, String>,
    clean: impl FnOnce(),
) -> Result<T, String> {
    let result = catch_unwind(AssertUnwindSafe(|| run(&mut *lines)));
    clean();
    match result {
        Ok(r) => r,
        Err(payload) => {
            let what = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic".to_owned());
            let line = format!("ERROR the run panicked: {what}");
            lines.push(line.clone());
            Err(line)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    type Steps = Rc<RefCell<Vec<&'static str>>>;

    struct FakeHelper {
        steps: Steps,
        ends: bool,
    }

    impl Helper for FakeHelper {
        fn discard(&mut self) {
            self.steps.borrow_mut().push("discard");
        }
        fn settle(&mut self) {
            self.steps.borrow_mut().push("helper settled");
        }
        fn end(&mut self) -> bool {
            self.steps.borrow_mut().push("helper ended");
            self.ends
        }
    }

    struct FakePattern(Steps);

    impl Drop for FakePattern {
        fn drop(&mut self) {
            self.0.borrow_mut().push("pattern closed");
        }
    }

    fn recording(ends: bool) -> (Recording<FakeHelper, FakePattern>, Steps) {
        let steps = Steps::default();
        (recording_in(&steps, ends, &Halt::default()), steps)
    }

    fn recording_in(steps: &Steps, ends: bool, halt: &Halt) -> Recording<FakeHelper, FakePattern> {
        let helper = FakeHelper {
            steps: steps.clone(),
            ends,
        };
        Recording::new(helper, FakePattern(steps.clone()), halt.clone())
    }

    #[test]
    fn a_saved_clip_hands_the_pattern_back_and_leaves_the_helper_alone() {
        let (steps, halt) = (Steps::default(), Halt::default());
        let pattern = recording_in(&steps, true, &halt).saved();
        assert!(steps.borrow().is_empty());
        drop(pattern);
        assert_eq!(*steps.borrow(), ["pattern closed"]);
        assert!(!halt.is_set());
    }

    #[test]
    fn a_helper_not_confirmed_ended_leaves_the_pattern_up_and_halts_the_run() {
        let (steps, halt) = (Steps::default(), Halt::default());
        drop(recording_in(&steps, false, &halt));
        assert_eq!(*steps.borrow(), ["discard", "helper ended"]);
        assert!(halt.is_set());
        let (steps, halt) = (Steps::default(), Halt::default());
        assert!(recording_in(&steps, false, &halt).finish().is_err());
        assert_eq!(*steps.borrow(), ["helper settled", "helper ended"]);
        assert!(halt.is_set());
    }

    #[test]
    fn keys_after_a_failed_case_come_only_once_its_recording_is_over() {
        let (steps, halt) = (Steps::default(), Halt::default());
        let ran = run_until_halted(
            &halt,
            [true, true],
            |ends| -> Result<(), String> {
                let _r = recording_in(&steps, ends, &halt);
                Err("the overlay did not close on Enter".to_owned())
            },
            || steps.borrow_mut().push("Esc"),
        );
        assert!(ran.is_ok_and(|r| r.len() == 2));
        assert_eq!(
            steps.borrow()[..4],
            ["discard", "helper ended", "pattern closed", "Esc"]
        );
    }

    #[test]
    fn a_kept_pattern_ends_the_run_with_no_more_cases_or_keys() {
        let (steps, halt) = (Steps::default(), Halt::default());
        let ran = run_until_halted(
            &halt,
            ["kept", "next"],
            |name| -> Result<(), String> {
                steps.borrow_mut().push(name);
                let _r = recording_in(&steps, false, &halt);
                Err("stop refused".to_owned())
            },
            || steps.borrow_mut().push("Esc"),
        );
        assert!(ran.is_err_and(|(done, why)| done.len() == 1 && why == HALTED));
        assert_eq!(*steps.borrow(), ["kept", "discard", "helper ended"]);
    }

    #[test]
    fn a_stop_ends_the_run_with_its_own_reason_and_no_esc() {
        let halt = Halt::default();
        let steps = RefCell::new(Vec::new());
        let ran = run_until_halted(
            &halt,
            ["failed", "next"],
            |name| {
                steps.borrow_mut().push(name);
                halt.stop("another Facet runs".to_owned());
                halt.stop("a later reason".to_owned());
            },
            || steps.borrow_mut().push("Esc"),
        );
        assert!(ran.is_err_and(|(done, why)| done.len() == 1 && why == "another Facet runs"));
        assert_eq!(*steps.borrow(), ["failed"]);
        assert_eq!(Halt::default().why(), HALTED);
    }

    #[test]
    fn ctrl_c_ends_helper_and_core_before_the_pattern_and_the_clips() {
        let (steps, halt) = (Steps::default(), Halt::default());
        let mut helper = FakeHelper {
            steps: steps.clone(),
            ends: true,
        };
        let done = emergency_stop(
            &mut helper,
            &halt,
            || {
                steps.borrow_mut().push("core ended");
                true
            },
            || steps.borrow_mut().push("pattern closed"),
            || steps.borrow_mut().push("clips deleted"),
        );
        // Halted first: the main thread starts no case alongside the handler.
        assert!(done && halt.is_set());
        assert_eq!(
            *steps.borrow(),
            [
                "discard",
                "helper ended",
                "core ended",
                "helper ended",
                "pattern closed",
                "clips deleted"
            ]
        );
        // A helper that does not end: the pattern stays and the run is halted.
        let (steps, halt) = (Steps::default(), Halt::default());
        helper.steps = steps.clone();
        helper.ends = false;
        let done = emergency_stop(
            &mut helper,
            &halt,
            || {
                steps.borrow_mut().push("core ended");
                true
            },
            || steps.borrow_mut().push("pattern closed"),
            || steps.borrow_mut().push("clips deleted"),
        );
        assert!(!done && halt.is_set());
        assert_eq!(*steps.borrow(), ["discard", "helper ended"]);
        // A Core that does not end: the pattern stays too.
        let (steps, halt) = (Steps::default(), Halt::default());
        helper.steps = steps.clone();
        helper.ends = true;
        let done = emergency_stop(
            &mut helper,
            &halt,
            || {
                steps.borrow_mut().push("core not ended");
                false
            },
            || steps.borrow_mut().push("pattern closed"),
            || steps.borrow_mut().push("clips deleted"),
        );
        assert!(!done && halt.is_set());
        assert_eq!(
            *steps.borrow(),
            ["discard", "helper ended", "core not ended"]
        );
    }

    #[test]
    fn a_finished_recording_ends_the_idle_helper_and_hands_the_pattern_back() {
        let (r, steps) = recording(true);
        let pattern = r.finish();
        // Its own work done first (a discarded clip's file deleted), then ended.
        assert_eq!(*steps.borrow(), ["helper settled", "helper ended"]);
        drop(pattern);
        assert_eq!(
            *steps.borrow(),
            ["helper settled", "helper ended", "pattern closed"]
        );
    }

    #[test]
    fn a_panic_ends_the_recording_before_the_pattern_goes_and_still_cleans() {
        let (r, steps) = recording(true);
        let cleaned = Rc::new(RefCell::new(false));
        let mut lines = vec!["header".to_owned()];
        let result: Result<(), String> = run_then_clean(
            &mut lines,
            |lines| {
                let _r = r;
                lines.push("PASS one".to_owned());
                panic!("a test step failed");
            },
            || *cleaned.borrow_mut() = true,
        );
        assert!(*cleaned.borrow());
        assert_eq!(
            *steps.borrow(),
            ["discard", "helper ended", "pattern closed"]
        );
        assert!(result.is_err_and(|e| e.contains("a test step failed")));
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], "PASS one");
    }

    #[test]
    fn an_error_keeps_the_lines_and_still_cleans() {
        let cleaned = Rc::new(RefCell::new(false));
        let mut lines = Vec::new();
        let result: Result<(), String> = run_then_clean(
            &mut lines,
            |lines| {
                lines.push("PASS one".to_owned());
                Err("Facet did not get ready".to_owned())
            },
            || *cleaned.borrow_mut() = true,
        );
        assert!(*cleaned.borrow());
        assert_eq!(result, Err("Facet did not get ready".to_owned()));
        assert_eq!(lines, ["PASS one"]);
    }

    /// Time moves only when slept; the pattern check may read it too.
    struct FakeClock {
        now: Rc<std::cell::Cell<Duration>>,
        sleeps: u32,
    }

    impl Clock for FakeClock {
        fn elapsed(&self) -> Duration {
            self.now.get()
        }
        fn sleep(&mut self, d: Duration) {
            self.now.set(self.now.get() + d);
            self.sleeps += 1;
        }
    }

    fn clock() -> FakeClock {
        FakeClock {
            now: Rc::default(),
            sleeps: 0,
        }
    }

    #[test]
    fn a_lost_pattern_stops_the_watch_at_the_next_look() {
        let mut c = clock();
        let now = c.now.clone();
        let seen = watch(
            Duration::from_secs(120),
            WATCH_STEP,
            &mut c,
            || now.get() < Duration::from_millis(2350),
            || false,
        );
        assert_eq!(seen, Watched::PatternLost(Duration::from_millis(2400)));
    }

    #[test]
    fn a_watch_with_the_pattern_there_lasts_its_limit_in_short_steps() {
        let mut c = clock();
        let seen = watch(
            Duration::from_millis(1050),
            WATCH_STEP,
            &mut c,
            || true,
            || false,
        );
        assert_eq!(seen, Watched::Elapsed);
        assert_eq!(c.now.get(), Duration::from_millis(1050));
        assert_eq!(c.sleeps, 11);
    }

    #[test]
    fn a_watch_ends_when_what_it_waits_for_comes() {
        let mut c = clock();
        let mut looks = 0;
        let seen = watch(
            Duration::from_secs(90),
            WATCH_STEP,
            &mut c,
            || true,
            || {
                looks += 1;
                looks == 4
            },
        );
        assert_eq!(seen, Watched::Done);
        assert_eq!(c.now.get(), Duration::from_millis(300));
    }
}
