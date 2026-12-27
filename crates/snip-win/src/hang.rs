//! Core's window thread can stop answering without crashing. The observer sleeps without
//! a timeout at rest. Only the window thread reports progress. Other threads can arm the
//! watch for a queued request, but cannot keep an unresponsive Core alive by queuing more.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, Thread};
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_SUCCESS, ERROR_TIMEOUT, GetLastError, HWND, LPARAM, SetLastError, WPARAM,
};
use windows::Win32::System::Diagnostics::Debug::IsDebuggerPresent;
use windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;
use windows::Win32::UI::WindowsAndMessaging::{
    SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW, WM_NULL,
};

use crate::restart;

const LIMIT: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_secs(1);
const LATE: Duration = Duration::from_secs(3);
const PROBE_MS: u32 = 200;

/// The last work the window thread began. Only these fixed labels reach the crash log.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Work(u64);

impl Work {
    /// About to wait indefinitely, with no capture covering the screen.
    pub const IDLE: Self = Self(0);
    /// About to check for queued requests. Clear the pending bit before looking.
    pub const DRAIN: Self = Self(1);
    /// Dispatching Windows messages.
    pub const MESSAGE: Self = Self(2);
    /// Turning the animation and readback loop.
    pub const FRAME: Self = Self(3);
    /// A command line or call from another thread.
    pub const REQUEST: Self = Self(4);
    /// Opening a capture or handling its result.
    pub const CAPTURE: Self = Self(5);
    /// Rebuilding graphics resources after losing the device.
    pub const DEVICE: Self = Self(6);
    /// Making an editor's picture or settling its saves.
    pub const PICTURE: Self = Self(7);

    /// Give an editor or pin time to finish a save, folder lookup or graphics reset.
    pub fn with_picture(self) -> Self {
        Self(self.0 | EXTENDED)
    }

    fn reason(self) -> &'static str {
        match self {
            Self::IDLE => "window thread hung before taking a request",
            Self::FRAME => "window thread hung updating a frame",
            Self::REQUEST => "window thread hung handling a request",
            Self::CAPTURE => "window thread hung handling a capture",
            Self::DEVICE => "window thread hung rebuilding graphics resources",
            Self::PICTURE => "window thread hung preparing or saving a picture",
            _ => "window thread hung handling a window message",
        }
    }

    fn limit(self) -> Duration {
        if self.0 & EXTENDED != 0 || matches!(self, Self::PICTURE | Self::DEVICE) {
            Duration::from_secs(120)
        } else {
            LIMIT
        }
    }
}

// One word so reporting progress, going idle and claiming a hang cannot cross. The
// window thread advances the turn even when the kind of work doesn't change.
const WORK: u64 = 0x07;
const EXTENDED: u64 = 0x08;
const PENDING: u64 = 0x10;
const STOPPED: u64 = 0x20;
const TURN: u64 = 0x40;

fn watching(state: u64) -> bool {
    state & STOPPED == 0 && state & (WORK | PENDING) != 0
}

struct Observer {
    state: Arc<AtomicU64>,
    thread: Thread,
}

impl Observer {
    fn stop(&self) {
        if self.state.swap(STOPPED, Ordering::AcqRel) & STOPPED == 0 {
            self.thread.unpark();
        }
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One observer for the window thread. Clones in request senders share its state.
/// A default watch does nothing, as in tests without Core's crash handlers.
#[derive(Clone, Default)]
pub struct Watch(Arc<OnceLock<Observer>>);

impl Watch {
    /// Exercise the real mailbox and deadline without starting a thread or ending a process.
    #[cfg(any(test, feature = "test-support"))]
    pub fn start_for_test(&self) {
        let _ = self.0.set(Observer {
            state: Arc::new(AtomicU64::new(Work::MESSAGE.0)),
            thread: thread::current(),
        });
    }

    /// One missed probe per awake second, with no change in Core's state.
    #[cfg(feature = "test-support")]
    pub fn would_restart_after(&self, seconds: u64) -> bool {
        let Some(observer) = self.0.get() else {
            return false;
        };
        let state = observer.state.load(Ordering::Acquire);
        let mut silence = Silence::default();
        (0..=seconds).any(|s| silence.hung(state, || Some(Duration::from_secs(s)), || true))
    }

    /// Arm all existing mailbox clones together, only after Core is ready. The first
    /// turn covers requests queued during startup, before the loop drains them.
    pub fn start(&self, hwnd: HWND) {
        if !restart::restarts_on_crash() {
            return;
        }
        let state = Arc::new(AtomicU64::new(Work::MESSAGE.0));
        let shared = Arc::clone(&state);
        let hwnd = hwnd.0 as isize;
        match thread::Builder::new()
            .name("facet-window-watch".into())
            .spawn(move || observe(&shared, HWND(hwnd as *mut _)))
        {
            Ok(worker) => {
                let _ = self.0.set(Observer {
                    state,
                    thread: worker.thread().clone(),
                });
            }
            Err(error) => {
                tracing::warn!("window hang detection unavailable: {error}");
            }
        }
    }

    /// The sender posts a wake after queuing work. This bit remains set across
    /// the window thread's last transition to idle until it checks its mailbox.
    pub fn requested(&self) {
        if let Some(observer) = self.0.get() {
            let old = observer.state.fetch_or(PENDING, Ordering::AcqRel);
            if old & (WORK | PENDING | STOPPED) == 0 {
                observer.thread.unpark();
            }
        }
    }

    /// Reports progress from the window thread.
    pub fn working(&self, work: Work) {
        let Some(observer) = self.0.get() else {
            return;
        };
        let draining = work.0 & WORK == Work::DRAIN.0;
        let mut old = observer.state.load(Ordering::Acquire);
        while old & STOPPED == 0 {
            let pending = if draining { 0 } else { old & PENDING };
            let next = ((old & !(TURN - 1)).wrapping_add(TURN)) | pending | work.0;
            match observer.state.compare_exchange_weak(
                old,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    if watching(old) != watching(next) {
                        observer.thread.unpark();
                    }
                    break;
                }
                Err(current) => old = current,
            }
        }
    }

    /// Terminal. The session, an update or a normal quit is committed.
    pub fn stop(&self) {
        if let Some(observer) = self.0.get() {
            observer.stop();
        }
    }
}

/// Sleep and hibernation do not advance this clock. No usable sample while debugging.
/// The observer alone queries the clock, never a keyboard hook or a frame.
fn awake() -> Option<Duration> {
    let mut ticks = 0;
    // SAFETY: the debugger query takes no arguments and the output is a live local.
    let usable = unsafe {
        !IsDebuggerPresent().as_bool() && QueryUnbiasedInterruptTime(&mut ticks).as_bool()
    };
    usable.then(|| Duration::from_micros(ticks / 10))
}

/// Windows' own modal loops do not return to Core's outer loop, but still process
/// sent messages. WM_NULL has no payload and asks nothing of the application.
fn timed_out(hwnd: HWND) -> bool {
    // SAFETY: a single window owned by this process. No pointers cross threads.
    // The timeout is bounded and the observer never attaches to the window's queue.
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let sent = SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_BLOCK | SMTO_ERRORONEXIT,
            PROBE_MS,
            None,
        );
        sent.0 == 0 && GetLastError() == ERROR_TIMEOUT
    }
}

#[derive(Default)]
struct Silence {
    previous: Option<(u64, Duration)>,
    since: Duration,
}

impl Silence {
    fn hung(
        &mut self,
        state: u64,
        clock: impl Fn() -> Option<Duration>,
        probe_timed_out: impl FnOnce() -> bool,
    ) -> bool {
        let Some(now) = clock().filter(|_| watching(state)) else {
            self.previous = None;
            return false;
        };
        // A sender is not progress. A late observation (e.g. the whole machine stalled)
        // is not evidence against the window thread either. Start a fresh interval.
        let turn = state & !PENDING;
        if !matches!(
            self.previous.replace((turn, now)),
            Some((last, at)) if last == turn && now >= at && now - at <= LATE
        ) {
            self.since = now;
            return false;
        }
        let limit = Work(state & (WORK | EXTENDED)).limit();
        let elapsed = now - self.since;
        if elapsed < limit - LATE {
            return false;
        }
        if !probe_timed_out() {
            self.since = now;
            return false;
        }
        if elapsed < limit {
            return false;
        }
        // The probe itself can span a scheduling stall or the debugger attaching.
        // Recheck the clock immediately before committing to a restart.
        if !clock().is_some_and(|end| end >= now && end - now <= LATE) {
            self.previous = None;
            return false;
        }
        true
    }
}

fn observe(state: &AtomicU64, hwnd: HWND) {
    let mut silence = Silence::default();
    loop {
        let sample = state.load(Ordering::Acquire);
        if sample & STOPPED != 0 {
            return;
        }
        if !watching(sample) {
            silence = Silence::default();
            thread::park();
            continue;
        }
        if silence.hung(sample, awake, || timed_out(hwnd))
            // The thread may have answered or begun shutdown during the last probe.
            && state.compare_exchange(sample, STOPPED, Ordering::AcqRel, Ordering::Acquire).is_ok()
        {
            restart::crash(Work(sample & WORK).reason(), ERROR_TIMEOUT.0);
        }
        thread::park_timeout(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> impl Fn() -> Option<Duration> {
        move || Some(Duration::from_secs(seconds))
    }

    #[test]
    fn only_a_capture_or_outstanding_work_needs_a_timed_wait() {
        let watch = Watch::default();
        let sender = watch.clone();
        let read = || watch.0.get().map_or(0, |o| o.state.load(Ordering::Acquire));
        sender.requested();
        watch.working(Work::DEVICE);
        assert!(!watching(read()));
        watch.start_for_test();
        assert!(watching(read()));
        watch.working(Work::CAPTURE);
        assert!(watching(read()));

        // A sender on either side of the final idle transition must arm the watch.
        for before in [true, false] {
            watch.working(Work::DRAIN);
            if before {
                sender.requested();
            }
            watch.working(Work::IDLE.with_picture());
            if !before {
                assert!(!watching(read()));
                sender.requested();
            }
            assert!(watching(read()));
            assert_eq!(
                Work(read() & (WORK | EXTENDED)).limit(),
                Duration::from_secs(120)
            );
            watch.working(Work::DRAIN.with_picture());
            assert!(watching(read()));
            watch.working(Work::IDLE);
            assert!(!watching(read()));
        }

        watch.working(Work::REQUEST);
        let sample = read();
        watch.working(Work::REQUEST);
        assert_ne!(sample, read());
        watch.stop();
        watch.requested();
        watch.working(Work::MESSAGE);
        assert!(!watching(read()));
        assert_ne!(read() & STOPPED, 0);
    }

    #[test]
    fn require_uninterrupted_awake_silence_and_a_failed_probe() {
        let mut silence = Silence::default();
        let state = Work::REQUEST.0;
        // A modal loop answers every probe, even though no outer turn completes.
        for second in 0..60 {
            assert!(!silence.hung(state, at(second), || false));
        }
        // A scheduling pause cannot count as time spent hung. Nor can a debugger,
        // a missing clock sample, a suspended clock or progress in the same kind of job.
        for second in 120..135 {
            assert!(!silence.hung(state, at(second), || true));
        }
        assert!(!silence.hung(state, || None, || true));
        for second in 135..150 {
            assert!(!silence.hung(state, at(second), || true));
        }
        for _ in 0..60 {
            assert!(!silence.hung(state, at(149), || true));
        }
        for second in 150..165 {
            let queued = if second > 160 { PENDING } else { 0 };
            assert!(!silence.hung(state | TURN | queued, at(second), || true));
        }
        assert!(silence.hung(state | TURN | PENDING, at(165), || true));

        for work in [
            Work::PICTURE,
            Work::DEVICE,
            Work::MESSAGE.with_picture(),
            Work::CAPTURE.with_picture(),
        ] {
            for second in 0..120 {
                assert!(!silence.hung(work.0, at(second), || true));
            }
            assert!(silence.hung(work.0, at(120), || true));
        }
    }

    #[test]
    fn a_stall_or_debugger_during_the_last_probe_restarts_the_clock() {
        let state = Work::MESSAGE.0;
        for after in [None, Some(Duration::from_secs(60))] {
            let mut silence = Silence::default();
            for second in 0..15 {
                assert!(!silence.hung(state, at(second), || true));
            }
            let now = std::cell::Cell::new(Some(LIMIT));
            let missed = || {
                now.set(after);
                true
            };
            assert!(!silence.hung(state, || now.get(), missed));
            assert!(!silence.hung(state, at(16), || true));
        }
    }
}
