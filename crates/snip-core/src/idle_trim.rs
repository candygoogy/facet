//! When the renderer gives back the memory it keeps between drawings (`Renderer::trim_idle`).
//!
//! Direct2D keeps what it made for the last drawings (intermediate bitmaps, the glyph cache)
//! and the graphics driver keeps buffers for the device's next work; together about 12 MB
//! of Core's idle memory after the start-up warm-up, more after a capture.
//! They are given back once nothing has been drawn for [`DELAY`]: after the start-up
//! warm-up, and after the overlay, an editor, the corner card, the toast or the tray menu
//! closed. Drawing them again costs the next opening nothing measurable (the warm-up's
//! drawing after a trim: 6.9 ms against 7.6 ms without). What the warm-up is for stays:
//! the effects' shaders and the bars' shadows are not part of it.
//!
//! The trim's log line carries the process's private memory after it ([`private_mb`]), so
//! what captures leave behind over a day shows in Core's own log.
//!
//! [`IdleTrim`] applies these rules; it knows nothing of Direct3D, so they are tested with
//! plain values. The on-screen A/B bench (`xtask bench --gap-seconds 15 --runs 30`)
//! measured 11.20 ms median vs 10.47 ms without (+0.73 ms, under a quarter of a 240 Hz
//! frame).

use std::time::Duration;

/// How long nothing has to be drawn before the renderer's memory is given back: captures
/// taken in a row keep it.
pub(crate) const DELAY: Duration = Duration::from_secs(10);

/// One more chance to return allocations freed asynchronously by the driver.
/// The UI thread never waits for a graphics query to complete.
pub(crate) const DRIVER_DELAY: Duration = Duration::from_millis(250);

/// What to do with the timer that runs out [`DELAY`] after the last drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Timer {
    /// Set it (again from now).
    Set,
    /// Kill it: something is drawn again.
    Kill,
    /// Leave it as it is.
    Keep,
}

/// Whether the renderer drew since it last gave its memory back, and whether the timer runs.
#[derive(Debug)]
pub(crate) struct IdleTrim {
    /// Drawn since the last trim: the start-up warm-up counts.
    used: bool,
    /// The timer is set.
    armed: bool,
    /// New work while armed, even if it ended before the next turn.
    restart: bool,
}

impl Default for IdleTrim {
    /// As Core starts: the warm-up has drawn.
    fn default() -> Self {
        IdleTrim {
            used: true,
            armed: false,
            restart: false,
        }
    }
}

impl IdleTrim {
    /// After each turn of Core's loop: `in_use` when a window that draws is open (the
    /// overlay, its fade, an editor, the card, the toast, the tray menu) or a capture or
    /// recording is under way.
    pub(crate) fn on_turn(&mut self, in_use: bool) -> Timer {
        let restart = std::mem::take(&mut self.restart);
        if in_use {
            self.used = true;
            if self.armed {
                self.armed = false;
                return Timer::Kill;
            }
            return Timer::Keep;
        }
        if self.used && (!self.armed || restart) {
            // Both the work and its end may have arrived in this turn. SetTimer
            // with the same window and id restarts an existing delay.
            self.armed = true;
            return Timer::Set;
        }
        Timer::Keep
    }

    /// A zero return from SetTimer leaves the trim due on the next idle turn.
    pub(crate) fn timer_set(&mut self, id: usize) {
        self.armed = id != 0;
    }

    /// Notes that the renderer drew outside the normal open-window states (for example,
    /// rebuilding and warming overlay windows after a display change or device recovery) so
    /// the next idle turn arms the trim timer.
    pub(crate) fn mark_used(&mut self) {
        self.used = true;
        self.restart = self.armed;
    }

    /// Nothing has started drawing since the idle trim. Check both work
    /// observed on previous turns and an opening on this very turn.
    pub(crate) fn still_idle(&self, in_use: bool) -> bool {
        !self.used && !in_use
    }

    /// The timer ran out: true when the memory is to be given back now. In use again (a
    /// turn has not seen it yet), it is not; the next idle turn sets the timer again.
    pub(crate) fn on_timer(&mut self, in_use: bool) -> bool {
        self.armed = false;
        if std::mem::take(&mut self.restart) || in_use {
            self.used = true;
            return false;
        }
        let trim = self.used;
        self.used = false;
        trim
    }
}

/// This process's private memory (its commit charge) in MB, to one decimal; `None` when
/// Windows cannot say. One system call.
pub(crate) fn private_mb() -> Option<f64> {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: `counters` is a live PROCESS_MEMORY_COUNTERS_EX whose size is passed (the
    // call fills the larger structure when `cb` says so); the pseudo handle needs no
    // closing.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
    }
    .ok()?;
    Some((counters.PrivateUsage as f64 / 104_857.6).round() / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_timer_is_retried_on_the_next_idle_turn() {
        let mut trim = IdleTrim::default();
        let mut attempts = 0;
        let mut set_timer = || {
            attempts += 1;
            usize::from(attempts > 1)
        };
        for _ in 0..50 {
            if trim.on_turn(false) == Timer::Set {
                trim.timer_set(set_timer());
            }
        }
        assert_eq!(attempts, 2, "one failure and one successful retry");
        assert!(trim.on_timer(false));
        assert_eq!(trim.on_turn(false), Timer::Keep);
    }

    #[test]
    fn a_late_driver_trim_cannot_run_after_drawing_resumes() {
        let mut trim = IdleTrim::default();
        assert!(!trim.still_idle(false));
        assert_eq!(trim.on_turn(false), Timer::Set);
        assert!(trim.on_timer(false));
        assert!(trim.still_idle(false));
        assert!(!trim.still_idle(true));
        assert_eq!(trim.on_turn(true), Timer::Keep);
        assert!(!trim.still_idle(false));
        assert_eq!(trim.on_turn(false), Timer::Set);
        assert!(!trim.still_idle(false));
        assert!(trim.on_timer(false));
        trim.mark_used();
        assert!(!trim.still_idle(false));
        assert_eq!(trim.on_turn(false), Timer::Set);
    }

    #[test]
    fn private_memory_counts_what_this_process_commits() {
        let before = private_mb().expect("Windows reports private memory");
        let block = vec![1u8; 64 << 20];
        let with_block = private_mb().expect("Windows reports private memory");
        drop(std::hint::black_box(block));
        assert!(before > 0.0);
        assert!(
            with_block - before > 60.0,
            "a 64 MB block shows: {before} MB, then {with_block} MB"
        );
    }

    #[test]
    fn the_start_up_warm_up_is_given_back_once_idle() {
        let mut t = IdleTrim::default();
        assert_eq!(t.on_turn(false), Timer::Set);
        // Further idle turns leave the timer running.
        assert_eq!(t.on_turn(false), Timer::Keep);
        assert!(t.on_timer(false));
        // Nothing drawn since: no timer, no second trim.
        assert_eq!(t.on_turn(false), Timer::Keep);
        assert!(!t.on_timer(false));
    }

    #[test]
    fn a_capture_stops_the_timer_and_its_end_starts_it_again() {
        let mut t = IdleTrim::default();
        assert_eq!(t.on_turn(false), Timer::Set);
        assert_eq!(t.on_turn(true), Timer::Kill);
        assert_eq!(t.on_turn(true), Timer::Keep);
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(t.on_timer(false));
    }

    #[test]
    fn a_timer_that_fires_while_in_use_trims_nothing_and_waits_for_the_next_idle_turn() {
        let mut t = IdleTrim::default();
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(!t.on_timer(true));
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(t.on_timer(false));
    }

    #[test]
    fn use_after_a_trim_sets_the_timer_again() {
        let mut t = IdleTrim::default();
        t.on_turn(false);
        assert!(t.on_timer(false));
        assert_eq!(t.on_turn(true), Timer::Keep);
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(t.on_timer(false));
    }

    #[test]
    fn the_first_idle_tick_can_trim_the_startup_work_directly() {
        // App can receive a tick before its first turn with a renderer.
        let mut trim = IdleTrim::default();
        assert!(trim.on_timer(false));
        assert_eq!(trim.on_turn(false), Timer::Keep);
        assert!(!trim.on_timer(false));
    }

    #[test]
    fn drawing_between_idle_turns_restarts_the_delay_even_if_no_window_stays_open() {
        let mut trim = IdleTrim::default();
        assert_eq!(trim.on_turn(false), Timer::Set);
        trim.timer_set(1);
        // Both Win+Shift and its release may be in the same batch of events.
        // Core marks the preparations as used, but only sees idle at each turn.
        trim.mark_used();
        trim.mark_used();
        assert_eq!(trim.on_turn(false), Timer::Set);
        trim.timer_set(1);
        assert_eq!(trim.on_turn(false), Timer::Keep);
        assert!(trim.on_timer(false));
        assert_eq!(trim.on_turn(false), Timer::Keep);
    }

    #[test]
    fn new_drawing_still_cancels_an_armed_timer_if_a_window_stays_open() {
        let mut trim = IdleTrim::default();
        assert_eq!(trim.on_turn(false), Timer::Set);
        trim.timer_set(1);
        trim.mark_used();
        assert_eq!(trim.on_turn(true), Timer::Kill);
        assert_eq!(trim.on_turn(true), Timer::Keep);
        assert_eq!(trim.on_turn(false), Timer::Set);
        trim.timer_set(1);
        assert_eq!(trim.on_turn(false), Timer::Keep);
        assert!(trim.on_timer(false));
    }

    #[test]
    fn a_tick_after_new_drawing_cannot_trim_before_the_next_idle_turn() {
        let mut trim = IdleTrim::default();
        assert_eq!(trim.on_turn(false), Timer::Set);
        trim.timer_set(1);
        trim.mark_used();
        assert!(!trim.on_timer(false));
        assert_eq!(trim.on_turn(false), Timer::Set);
        trim.timer_set(1);
        assert!(trim.on_timer(false));
    }

    #[test]
    fn mark_used_after_a_trim_arms_the_timer_on_the_next_idle_turn() {
        let mut t = IdleTrim::default();
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(t.on_timer(false));
        assert_eq!(t.on_turn(false), Timer::Keep);
        t.mark_used();
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(t.on_timer(false));
    }
}
