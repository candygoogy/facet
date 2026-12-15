//! A drag's frame goes out just after a display refresh, never in the last moments before
//! one.
//!
//! A drag's frames are painted when the swap chain's frame signal comes, which follows the
//! desktop compositor's clock: normally 0.4 to 0.6 ms after a refresh, so the present has
//! the whole refresh to reach the compositor. That clock drifts against the display's
//! refreshes now and then: over a few hundred milliseconds the compositor starts its frames
//! up to 0.7 ms earlier (its frame start to the refresh it aims at grows from 4.1 to 4.8 ms
//! at 240 Hz), and the signal, with snip's present 0.3 ms after it, then lands in the last
//! half millisecond before a refresh. About one in five of those frames was shown a refresh
//! late (`cargo xtask smooth --no-recorder`, 2026-11-28, from each frame's swap chain
//! statistics: 100 such presents, 20 shown late, in 5 of 14 long slow drags, none outside
//! that last half millisecond; snip answered every signal within 0.3 ms). Waiting until
//! just past that refresh, then reading the pointer again, put every frame on time (0 of
//! 552 held frames late, 0 missed refreshes mid-drag in 6 drags), and the pointer each
//! frame shows is newer, not older, for the wait. The guard is on the signal, the present
//! comes about 0.3 ms after it: a signal 0.51 ms before a refresh, let through by a
//! 0.5 ms guard, presented 0.24 ms before it and was shown late.
//!
//! The refreshes come from the window's own swap chain statistics (`SyncQPCTime`, the
//! refresh a present was shown at, and the running refresh count), sampled after each of
//! the drag's frames: the period is measured between two samples, so a monitor at any rate
//! is followed by its own refreshes.
//!
//! The guard was widened from 0.8 to 1.6 ms: frames signalled just outside
//! 0.8 ms were still shown late now and then. Over the eleven long slow drags of
//! `cargo xtask smooth`, four runs each: 9, 13, 13 and 11 late frames at 0.8 ms, 8, 8, 8 and
//! 9 at 1.6 ms (1.2 ms: 14 and 12); about 0.2 % of a drag's frames wait a refresh for it.
//!
//! A display in variable refresh (FreeSync and the like) has no refreshes to wait for: it
//! refreshes when a frame comes. There a drag's frames that wait for the frame signal wait
//! for a refresh the previous frame brought, so the refresh, the signal and the frames chase
//! one another at their own pace, slower than the mouse: in logs of 2026-11-29 a
//! 125 Hz drag at 4K 240 Hz ran at 88 frames/s (median; 117 at most, against 120 and 147 at
//! the fixed rate), the display refreshing every 8.8 to 9.6 ms (once 15 ms), while 1000 Hz
//! moves kept 235 Hz. The clock tells such a display by its refreshes, measured clearly longer than the
//! monitor's own rate ([`VARIABLE_ABOVE`]); then the guard waits for nothing, and a
//! move presents its frame at once when the swap chain can take it
//! ([`VblankClock::input_frame_due`]), so the display follows the mouse.

use std::sync::OnceLock;

use snip_render::SwapSample;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// A frame whose signal came less than this before the next refresh waits for it: the
/// stretch before the refresh where presents were shown late, and the 0.3 ms from the
/// signal to the present (see the module's notes for the measurements).
pub(crate) const GUARD_US: i64 = 1_600;
/// How long after the refresh such a frame is painted.
pub(crate) const PAST_US: i64 = 100;
/// The most refreshes between two samples the period is measured over; further apart, the
/// later sample starts afresh.
const MAX_REFRESHES: u32 = 240;
/// A sample older than this, in microseconds, says nothing about the refreshes now.
const STALE_US: i64 = 1_000_000;

/// A refresh measured more than this times the monitor's own period long says the display
/// waits for frames (variable refresh); a fixed rate's measures it within a few parts in a
/// thousand.
const VARIABLE_ABOVE: f64 = 1.05;
/// Samples in a row that say otherwise than the clock believes (variable refresh or not),
/// after which they are believed.
const VARIABLE_AFTER: u32 = 3;

/// The display's refreshes as one window's swap chain statistics tell them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct VblankClock {
    /// The latest sample.
    last: Option<SwapSample>,
    /// The time between two refreshes, in `QueryPerformanceCounter` ticks; `None` until two
    /// samples measured it.
    period: Option<f64>,
    /// Samples in a row left out for disagreeing with `period` ([`VblankClock::observe`]).
    disagreed: u32,
    /// The monitor's own refresh period, by its display mode ([`VblankClock::set_rate`]);
    /// `None` until looked up, `None` inside when Windows could not say.
    nominal: Option<Option<Nominal>>,
    /// The display refreshes when frames come, not at its own rate ([`VARIABLE_ABOVE`]).
    variable: bool,
    /// Samples in a row that disagreed with `variable`.
    contrary: u32,
}

/// A monitor's own refresh period.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Nominal {
    /// In `QueryPerformanceCounter` ticks.
    ticks: f64,
    period: std::time::Duration,
}

/// How far a sample's own period may be from the known one and still be believed: the
/// count of a sample that disagrees more jumped (seen 2026-11-29: up by 2 within one
/// refresh), so it says nothing about the refreshes.
const PERIOD_TOLERANCE: f64 = 0.1;
/// Samples in a row that disagree with the known period, after which they are believed: the
/// display's rate changed.
const DISAGREE_LIMIT: u32 = 3;

impl VblankClock {
    /// Takes a sample of the swap chain's statistics (`None` when Windows could not say).
    /// A sample whose refreshes disagree with the known period (its count jumped) is left
    /// out, unless [`DISAGREE_LIMIT`] in a row do: then the display's rate changed.
    pub(crate) fn observe(&mut self, sample: Option<SwapSample>) {
        let Some(s) = sample else { return };
        match self.last {
            Some(last) if s.sync_refresh_count == last.sync_refresh_count => return,
            Some(last)
                if s.sync_refresh_count > last.sync_refresh_count
                    && s.sync_refresh_count - last.sync_refresh_count <= MAX_REFRESHES
                    && s.sync_qpc > last.sync_qpc =>
            {
                let n = f64::from(s.sync_refresh_count - last.sync_refresh_count);
                let measured = (s.sync_qpc - last.sync_qpc) as f64 / n;
                self.track_rate(measured);
                let agrees = self
                    .period
                    .is_none_or(|p| (measured - p).abs() <= PERIOD_TOLERANCE * p);
                if !agrees {
                    self.disagreed += 1;
                    if self.disagreed < DISAGREE_LIMIT {
                        return;
                    }
                }
                self.disagreed = 0;
                self.period = Some(measured);
            }
            // The first sample, counts that went back, or samples too far apart.
            _ => {
                self.period = None;
                self.disagreed = 0;
                self.variable = false;
                self.contrary = 0;
            }
        }
        self.last = Some(s);
    }

    /// Whether the monitor's own rate is still to be looked up ([`VblankClock::set_rate`]).
    pub(crate) fn needs_rate(&self) -> bool {
        self.nominal.is_none()
    }

    /// The monitor's own refresh rate, by its display mode (`None` when Windows cannot say:
    /// the display is then never taken for a variable one); `freq` ticks a second.
    pub(crate) fn set_rate(&mut self, hz: Option<f64>, freq: i64) {
        self.nominal = Some(hz.filter(|&hz| hz > 0.0 && freq > 0).map(|hz| Nominal {
            ticks: freq as f64 / hz,
            period: std::time::Duration::from_secs_f64(1.0 / hz),
        }));
    }

    /// The display mode changed: the rate is looked up again, and the display measured
    /// afresh.
    pub(crate) fn forget_rate(&mut self) {
        self.nominal = None;
        self.variable = false;
        self.contrary = 0;
    }

    /// Whether the display refreshes when frames come (variable refresh): its refreshes
    /// measured more than [`VARIABLE_ABOVE`] times the monitor's own period, in
    /// [`VARIABLE_AFTER`] samples in a row; as many at its own rate end it.
    #[cfg(test)]
    pub(crate) fn variable(&self) -> bool {
        self.variable
    }

    /// The monitor's own refresh period, if known.
    pub(crate) fn nominal_period(&self) -> Option<std::time::Duration> {
        self.nominal.flatten().map(|n| n.period)
    }

    /// Whether a drag's move presents its frame at once, when the swap chain can take it,
    /// instead of waiting for the frame signal: on a variable display only, and no sooner
    /// than a refresh at the monitor's own rate after the last frame presented
    /// (`since_present`; `None` when none was), so a fast mouse does not flood it.
    pub(crate) fn input_frame_due(&self, since_present: Option<std::time::Duration>) -> bool {
        let Some(Some(n)) = self.nominal else {
            return false;
        };
        self.variable && since_present.is_none_or(|d| d >= n.period)
    }

    /// Counts a sample's measured refresh (`measured` ticks) for or against variable
    /// refresh ([`VARIABLE_ABOVE`]).
    fn track_rate(&mut self, measured: f64) {
        let Some(Some(n)) = self.nominal else { return };
        let longer = measured > VARIABLE_ABOVE * n.ticks;
        if longer == self.variable {
            self.contrary = 0;
            return;
        }
        self.contrary += 1;
        if self.contrary >= VARIABLE_AFTER {
            self.variable = longer;
            self.contrary = 0;
        }
    }

    /// Where a frame whose signal came at `now` (`QueryPerformanceCounter` ticks, `freq` a
    /// second) should wait until: just past the next refresh when that is less than
    /// [`GUARD_US`] away; `None` to paint at once (not that close, the refreshes are not
    /// known well enough, or the display is a variable one, which refreshes when the frame
    /// comes).
    pub(crate) fn wait_until(&self, now: i64, freq: i64) -> Option<i64> {
        if self.variable {
            return None;
        }
        let next = self.next_refresh(now, freq)?;
        let us = |n: i64| n.saturating_mul(freq) / 1_000_000;
        (next - now < us(GUARD_US)).then_some(next + us(PAST_US))
    }

    /// The first refresh after `now` (`QueryPerformanceCounter` ticks, `freq` a second), as
    /// the samples predict it; `None` when the refreshes are not known well enough.
    pub(crate) fn next_refresh(&self, now: i64, freq: i64) -> Option<i64> {
        let (last, period) = (self.last?, self.period?);
        let us = |n: i64| n.saturating_mul(freq) / 1_000_000;
        let since = now.checked_sub(last.sync_qpc).filter(|&d| d >= 0)?;
        if freq <= 0 || since > us(STALE_US) || period <= 0.0 {
            return None;
        }
        Some(last.sync_qpc + (((since as f64 / period).floor() + 1.0) * period).round() as i64)
    }
}

/// Now, in `QueryPerformanceCounter` ticks.
pub(crate) fn qpc_now() -> i64 {
    let mut q = 0i64;
    // SAFETY: `q` is a live local.
    let _ = unsafe { QueryPerformanceCounter(&mut q) };
    q
}

/// `QueryPerformanceCounter` ticks a second; read once.
pub(crate) fn qpc_freq() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: `f` is a live local.
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f
    })
}

/// Spins until `until` (`QueryPerformanceCounter` ticks): the waits are under a millisecond,
/// shorter than a timer can be trusted to keep.
pub(crate) fn spin_until(until: i64) {
    while qpc_now() < until {
        std::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 MHz, as Windows' counter runs on most PCs.
    const FREQ: i64 = 10_000_000;
    /// A 240 Hz refresh in ticks.
    const PERIOD: i64 = 41_667;

    fn sample(present: u32, refresh: u32, qpc: i64) -> Option<SwapSample> {
        Some(SwapSample {
            present_count: present,
            present_refresh_count: refresh,
            sync_refresh_count: refresh,
            sync_qpc: qpc,
        })
    }

    /// A clock that saw refreshes 100 and 102 at 240 Hz, the last at `t`.
    fn measured(t: i64) -> VblankClock {
        let mut c = VblankClock::default();
        c.observe(sample(7, 100, t - 2 * PERIOD));
        c.observe(sample(9, 102, t));
        c
    }

    #[test]
    fn a_signal_just_before_a_refresh_waits_until_just_after_it() {
        let t = 5_000_000;
        let c = measured(t);
        // 0.3 ms before the third refresh after the last sample: wait to 0.1 ms past it.
        let next = t + 3 * PERIOD;
        let now = next - 3_000;
        assert_eq!(c.wait_until(now, FREQ), Some(next + 1_000));
        // Just inside the guard too: 1.59 ms before it.
        assert_eq!(c.wait_until(next - 15_900, FREQ), Some(next + 1_000));
    }

    #[test]
    fn a_signal_early_in_the_refresh_paints_at_once() {
        let t = 5_000_000;
        let c = measured(t);
        // 0.4 ms after a refresh, as the signal normally comes; and 1.7 ms before the next.
        assert_eq!(c.wait_until(t + PERIOD + 4_000, FREQ), None);
        assert_eq!(c.wait_until(t + 2 * PERIOD - 17_000, FREQ), None);
    }

    #[test]
    fn without_a_measured_period_nothing_waits() {
        let t = 5_000_000;
        let mut c = VblankClock::default();
        assert_eq!(c.wait_until(t, FREQ), None);
        c.observe(sample(9, 102, t));
        assert_eq!(c.wait_until(t + PERIOD - 3_000, FREQ), None);
        // A sample whose refresh did not move measures nothing either.
        c.observe(sample(9, 102, t));
        assert_eq!(c.wait_until(t + PERIOD - 3_000, FREQ), None);
        // Missing statistics keep what was known.
        let mut m = measured(t);
        m.observe(None);
        assert_eq!(
            m.wait_until(t + PERIOD - 3_000, FREQ),
            Some(t + PERIOD + 1_000)
        );
    }

    #[test]
    fn a_sample_whose_count_jumped_does_not_move_the_refreshes() {
        // Seen 2026-11-29: the statistics' refresh count went up by 2 within one refresh
        // (4.05 ms). Taken as is, the period halved and well-timed frames were held.
        let t = 5_000_000;
        let mut c = measured(t);
        c.observe(sample(10, 104, t + PERIOD - 1_100));
        // A signal 0.1 ms after the real next refresh is far from the one after it: no wait.
        let after = t + PERIOD + 1_000;
        assert_eq!(c.wait_until(after, FREQ), None);
        // The next good sample, one refresh later, is taken.
        c.observe(sample(11, 104, t + 2 * PERIOD));
        assert_eq!(
            c.wait_until(t + 3 * PERIOD - 3_000, FREQ),
            Some(t + 3 * PERIOD + 1_000)
        );
    }

    #[test]
    fn three_samples_in_a_row_at_a_new_rate_are_believed() {
        // The display went from 240 Hz to 120 Hz: after three samples that disagree with the
        // old period, the clock learns the new one.
        let t = 5_000_000;
        let mut c = measured(t);
        let p2 = 2 * PERIOD;
        for k in 1..=3 {
            c.observe(sample(9 + k, 102 + k, t + k as i64 * p2));
        }
        c.observe(sample(13, 106, t + 4 * p2));
        let last = t + 4 * p2;
        assert_eq!(
            c.wait_until(last + p2 - 3_000, FREQ),
            Some(last + p2 + 1_000)
        );
    }

    #[test]
    fn the_period_follows_the_display_rate() {
        // 60 Hz: refreshes 16.67 ms apart, measured over three of them.
        let p = 166_667;
        let t = 9_000_000;
        let mut c = VblankClock::default();
        c.observe(sample(1, 10, t - 3 * p));
        c.observe(sample(4, 13, t));
        assert_eq!(c.wait_until(t + p - 2_000, FREQ), Some(t + p + 1_000));
        assert_eq!(c.wait_until(t + p - 17_000, FREQ), None);
    }

    #[test]
    fn stale_or_reset_samples_wait_for_nothing() {
        let t = 5_000_000;
        let c = measured(t);
        // More than a second after the last sample.
        let later = t + 300 * PERIOD;
        assert_eq!(c.wait_until(later - 3_000, FREQ), None);
        // Counts that went back (the statistics were reset) start afresh.
        let mut r = measured(t);
        r.observe(sample(3, 50, t + PERIOD));
        assert_eq!(r.wait_until(t + 2 * PERIOD - 3_000, FREQ), None);
        // Samples too far apart measure nothing.
        let mut f = VblankClock::default();
        f.observe(sample(1, 10, t - 500 * PERIOD));
        f.observe(sample(2, 510, t));
        assert_eq!(f.wait_until(t + PERIOD - 3_000, FREQ), None);
        // A time before the last sample's refresh.
        assert_eq!(c.wait_until(t - 3_000, FREQ), None);
    }

    #[test]
    fn refreshes_clearly_longer_than_the_monitor_s_rate_make_a_variable_display() {
        use std::time::Duration;
        // Feeds `c` samples `(refreshes, ticks)` after the last at (`r`, `q`).
        fn feed(c: &mut VblankClock, r: &mut u32, q: &mut i64, steps: &[(u32, i64)]) {
            for &(refreshes, ticks) in steps {
                *r += refreshes;
                *q += ticks;
                c.observe(sample(*r, *r, *q));
            }
        }
        let (mut r, mut q) = (100, 5_000_000);
        let mut c = VblankClock::default();
        assert!(c.needs_rate());
        c.set_rate(Some(240.0), FREQ);
        assert!(!c.needs_rate());
        c.observe(sample(r, r, q));
        // A fixed 240 Hz display: samples that jitter (one 6 % long), a count that jumped
        // within a refresh, frames a refresh or two apart. Still fixed: the guard still waits
        // and moves still leave the frame for its signal.
        let fixed = [
            (1, 41_900),
            (2, 83_000),
            (1, 44_200),
            // Up by 2 within one refresh, then a sample whose count had caught up.
            (2, 41_000),
            (0, 42_300),
            (2, 2 * PERIOD),
            (1, PERIOD),
        ];
        feed(&mut c, &mut r, &mut q, &fixed);
        assert!(!c.variable());
        assert_eq!(
            c.wait_until(q + PERIOD - 3_000, FREQ),
            Some(q + PERIOD + 1_000)
        );
        assert!(!c.input_frame_due(None));
        // Variable refresh: a refresh per frame, 9.4 ms apart. Two such samples are not
        // enough; the third is.
        feed(&mut c, &mut r, &mut q, &[(1, 94_000), (1, 93_000)]);
        assert!(!c.variable());
        feed(&mut c, &mut r, &mut q, &[(1, 95_000)]);
        assert!(c.variable());
        // No refresh to wait for; a move presents, but no sooner than a 240 Hz refresh
        // after the last frame.
        assert_eq!(c.wait_until(q + PERIOD - 3_000, FREQ), None);
        assert!(c.input_frame_due(None));
        assert!(c.input_frame_due(Some(Duration::from_micros(4_200))));
        assert!(!c.input_frame_due(Some(Duration::from_micros(4_000))));
        // Back at the monitor's own rate for three samples: fixed again.
        feed(&mut c, &mut r, &mut q, &[(1, PERIOD), (1, PERIOD)]);
        assert!(c.variable());
        feed(&mut c, &mut r, &mut q, &[(1, PERIOD)]);
        assert!(!c.variable());
        // Without the monitor's rate nothing is taken for variable; nor after samples too
        // far apart, which start afresh.
        let mut unknown = VblankClock::default();
        unknown.set_rate(None, FREQ);
        let (mut r2, mut q2) = (10, 1_000_000);
        unknown.observe(sample(r2, r2, q2));
        feed(&mut unknown, &mut r2, &mut q2, &[(1, 94_000); 4]);
        assert!(!unknown.variable() && !unknown.input_frame_due(None));
        feed(&mut c, &mut r, &mut q, &[(1, 94_000); 3]);
        assert!(c.variable());
        feed(&mut c, &mut r, &mut q, &[(400, 400 * PERIOD)]);
        assert!(!c.variable());
    }
}
