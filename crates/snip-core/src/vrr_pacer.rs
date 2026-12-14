//! Automatic variable-refresh-rate (VRR) pacing for windowed DirectComposition swap chains
//! (currently the editor; reusable by any paced window).
//!
//! Over a visible VRR game (e.g. a 60 fps menu behind a smaller editor window), DWM leaves
//! FreeSync/G-Sync active on the display even when our window holds foreground. Calling
//! `Present(1)` and waiting on the swap chain's frame-latency waitable object then stalls on
//! stretched VRR vblanks (~11-16 ms on a 240 Hz display, throttling drags and animations to
//! ~60-88 Hz).
//!
//! On an ordinary fixed-rate desktop, `frame_waitable` wakes every nominal refresh period
//! (`<= 1.35 * nominal_period`), so this pacer stays completely passive: zero `GetFrameStatistics`
//! or DWM statistics queries per frame, zero waitable timers allocated, and 100% `Present(1)`.
//!
//! When a deferred frame wait stretches past `STRETCH_WAIT_FACTOR * nominal_period`, the pacer
//! confirms VRR from the display's actual refresh period (`IDXGISwapChain::GetFrameStatistics`
//! or `DCompositionGetTargetStatistics`), rejecting isolated CPU scheduler stalls on fixed-rate
//! monitors. While VRR is confirmed, changed frames present immediately (`SyncInterval = 0`)
//! rate-limited to one nominal refresh period by a lazily created high-resolution [`LatchTimer`],
//! and disarm completely whenever the window settles (zero idle wakeups, zero idle presents).

use std::time::{Duration, Instant};

use snip_render::SwapSample;
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};

use crate::compositor_stats::DetailedCounts;
use crate::late_latch::{self, LatchTimer};

/// A deferred wait longer than this multiple of the monitor's nominal refresh period triggers
/// display-refresh confirmation (5.63 ms at 240 Hz; 22.5 ms at 60 Hz).
const STRETCH_WAIT_FACTOR: f64 = 1.35;

/// A measured display refresh period longer than this multiple of the monitor's nominal period
/// confirms VRR stretching (4.79 ms at 240 Hz; 19.17 ms at 60 Hz).
const VRR_PERIOD_FACTOR: f64 = 1.15;

/// A measured idle refresh period at or below this multiple of the monitor's nominal period
/// confirms the display has returned to fixed-rate refresh.
const FIXED_PERIOD_FACTOR: f64 = 1.05;

/// Maximum refreshes across two confirmation samples before treating the sample as stale.
const MAX_CONFIRM_REFRESHES: u32 = 240;

/// Minimum refreshes across an idle stretch before trusting its average rate to clear VRR.
const MIN_IDLE_REFRESHES: u32 = 4;

/// Idle gap without presents after which the next interaction re-checks whether VRR is still
/// active, so closing a game behind an open window cleanly returns it to `Present(1)`.
pub(crate) const VRR_IDLE_RECHECK: Duration = Duration::from_millis(150);

/// Previous sample captured on a stretched wake while confirming VRR.
#[derive(Debug, Clone, Copy)]
struct StretchProbe {
    sample: Option<SwapSample>,
    comp: Option<DetailedCounts>,
}

/// Snapshot captured once when an active VRR interaction settles, used on the next interaction
/// after [`VRR_IDLE_RECHECK`] to tell whether the display returned to fixed rate while idle.
#[derive(Debug, Clone, Copy)]
struct IdleSnap {
    comp: DetailedCounts,
}

/// Per-window VRR detector and cooldown pacer.
pub(crate) struct VrrPacer {
    /// Cached monitor handle (`HMONITOR` as raw integer) for cheap monitor-change checks.
    monitor: isize,
    /// Whether `nominal_period` has been queried for the current display/monitor.
    nominal_checked: bool,
    /// Monitor's nominal refresh period from `EnumDisplaySettingsW`; `None` if unknown.
    nominal_period: Option<Duration>,
    /// Earliest moment a currently deferred frame was demanded (input or animation continuation).
    demand_at: Option<Instant>,
    /// Timestamp of the last presented frame's completion.
    last_present_at: Option<Instant>,
    /// Start timestamp of the last presented frame's paint, for drift-free cooldown pacing.
    last_paint_start: Option<Instant>,
    /// Prior stretched-wait sample awaiting confirmation on the next stretched wake.
    stretch_probe: Option<StretchProbe>,
    /// Confirmed VRR mode: changed frames use rate-limited `SyncInterval = 0` with cooldown.
    vrr_active: bool,
    /// Snapshot captured when the last VRR burst settled (for idle return-to-fixed checks).
    idle_snap: Option<IdleSnap>,
    /// High-resolution cooldown timer; created lazily only when VRR activates.
    timer: Option<LatchTimer>,
    /// Deadline currently armed on `timer`, when a deferred VRR frame is waiting for cooldown.
    cooldown_until: Option<Instant>,
    /// For tests without a real OS timer wakeup: overrides `cooldown_until` handle presence
    /// while still using a real `LatchTimer` when available.
    #[cfg(test)]
    test_period_locked: bool,
}

impl Default for VrrPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl VrrPacer {
    /// Creates an inactive pacer. Allocates no OS handles and makes no syscalls.
    pub(crate) fn new() -> Self {
        Self {
            monitor: 0,
            nominal_checked: false,
            nominal_period: None,
            demand_at: None,
            last_present_at: None,
            last_paint_start: None,
            stretch_probe: None,
            vrr_active: false,
            idle_snap: None,
            timer: None,
            cooldown_until: None,
            #[cfg(test)]
            test_period_locked: false,
        }
    }

    /// Whether VRR immediate pacing is currently active.
    pub(crate) fn is_vrr_active(&self) -> bool {
        self.vrr_active
    }

    /// Cached nominal refresh period, if known.
    #[cfg(test)]
    pub(crate) fn nominal_period(&self) -> Option<Duration> {
        self.nominal_period
    }

    /// Looks up and caches the nominal refresh period for `hwnd`'s monitor once per display
    /// configuration. No-op once cached.
    pub(crate) fn ensure_nominal(&mut self, hwnd: HWND) {
        if self.nominal_checked {
            return;
        }
        self.nominal_checked = true;
        // SAFETY: plain query on our window.
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        self.monitor = mon.0 as isize;
        self.nominal_period = late_latch::monitor_hz(hwnd)
            .filter(|&hz| hz > 0.0)
            .map(|hz| Duration::from_secs_f64(1.0 / hz));
    }

    /// Display mode or DPI changed: forgets the cached refresh rate and clears VRR state so
    /// the new display mode is measured afresh.
    pub(crate) fn invalidate_display(&mut self) {
        #[cfg(test)]
        if self.test_period_locked {
            self.vrr_active = false;
            self.stretch_probe = None;
            self.idle_snap = None;
            self.demand_at = None;
            self.disarm_cooldown();
            return;
        }
        self.monitor = 0;
        self.nominal_checked = false;
        self.nominal_period = None;
        self.vrr_active = false;
        self.stretch_probe = None;
        self.idle_snap = None;
        self.demand_at = None;
        self.disarm_cooldown();
    }

    /// Checks whether `hwnd` moved onto a different monitor (e.g. from a 240 Hz VRR monitor
    /// to a 60 Hz fixed monitor of the same DPI) and invalidates cached state only when it did.
    pub(crate) fn check_monitor_changed(&mut self, hwnd: HWND) {
        if !self.nominal_checked {
            return;
        }
        // SAFETY: plain handle lookup on our window.
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize;
        if mon != self.monitor {
            self.invalidate_display();
        }
    }

    /// Resets transient session timing after swap-chain recovery.
    pub(crate) fn reset_session(&mut self) {
        self.demand_at = None;
        self.last_present_at = None;
        self.last_paint_start = None;
        self.stretch_probe = None;
        self.vrr_active = false;
        self.idle_snap = None;
        self.disarm_cooldown();
    }

    /// Records that a new frame is demanded at `now` (kept as the earliest demand since the
    /// last present). Zero syscalls.
    pub(crate) fn note_demand(&mut self, now: Instant) {
        self.demand_at.get_or_insert(now);
    }

    /// Called when `frame_waitable` signals on the fixed-rate path (`!vrr_active`).
    /// Returns `true` only when the wait stretched past [`STRETCH_WAIT_FACTOR`] times the
    /// monitor's nominal period, meaning the caller should sample display statistics and call
    /// [`Self::observe_stretch`]. Returns `false` with zero syscalls on fixed-rate desktops.
    pub(crate) fn on_signal_wake(&mut self, now: Instant) -> bool {
        let Some(period) = self.nominal_period else {
            self.stretch_probe = None;
            return false;
        };
        let wait_from = match (self.demand_at, self.last_present_at) {
            (Some(d), Some(p)) => Some(d.max(p)),
            (a, b) => a.or(b),
        };
        let Some(from) = wait_from else {
            return false;
        };
        let waited = now.saturating_duration_since(from);
        if waited.as_secs_f64() > period.as_secs_f64() * STRETCH_WAIT_FACTOR {
            true
        } else {
            self.stretch_probe = None;
            false
        }
    }

    /// Evaluates display statistics sampled after a stretched `frame_waitable` wake.
    /// Confirms VRR only when the actual display refresh period exceeds [`VRR_PERIOD_FACTOR`]
    /// times nominal, rejecting isolated CPU stalls on fixed-rate monitors.
    pub(crate) fn observe_stretch(
        &mut self,
        sample: Option<SwapSample>,
        comp: Option<DetailedCounts>,
        qpc_freq: i64,
    ) -> bool {
        if self.vrr_active {
            return true;
        }
        let Some(period) = self.nominal_period else {
            return false;
        };
        if qpc_freq <= 0 {
            return false;
        }
        let nominal_ticks = qpc_freq as f64 * period.as_secs_f64();
        let threshold = nominal_ticks * VRR_PERIOD_FACTOR;

        // Instant confirmation if DWM target stats directly report a stretched vblank duration.
        if let Some(c) = comp
            && c.vblank_duration > 0
            && (c.vblank_duration as f64) > threshold
        {
            self.vrr_active = true;
            self.stretch_probe = None;
            return true;
        }

        // Cross-frame confirmation against the previous stretched wake's swap/compositor sample.
        if let Some(prev) = self.stretch_probe {
            let swap_stretched = prev.sample.zip(sample).is_some_and(|(a, b)| {
                measured_ticks_from_swap(a, b).is_some_and(|ticks| ticks > threshold)
            });
            let comp_stretched = prev.comp.zip(comp).is_some_and(|(a, b)| {
                measured_ticks_from_comp(a, b, 1, MAX_CONFIRM_REFRESHES)
                    .is_some_and(|ticks| ticks > threshold)
            });
            if swap_stretched || comp_stretched {
                self.vrr_active = true;
                self.stretch_probe = None;
                return true;
            }
        }

        self.stretch_probe = Some(StretchProbe { sample, comp });
        false
    }

    /// Whether an active VRR pacer has been idle long enough (`>= VRR_IDLE_RECHECK`) that the
    /// caller should sample `compositor_stats::detailed_counts()` and call
    /// [`Self::finish_idle_recheck`] before starting a new burst.
    pub(crate) fn needs_idle_recheck(&self, now: Instant) -> bool {
        self.vrr_active
            && self
                .last_present_at
                .is_some_and(|t| now.saturating_duration_since(t) >= VRR_IDLE_RECHECK)
    }

    /// Updates `vrr_active` after an idle gap using fresh compositor target statistics.
    /// Clears `vrr_active` cleanly when the display ran at fixed nominal refresh while idle.
    pub(crate) fn finish_idle_recheck(&mut self, comp: Option<DetailedCounts>, qpc_freq: i64) {
        if !self.vrr_active {
            return;
        }
        let Some(period) = self.nominal_period else {
            self.vrr_active = false;
            self.idle_snap = None;
            self.disarm_cooldown();
            return;
        };
        if qpc_freq <= 0 {
            return;
        }
        let nominal_ticks = qpc_freq as f64 * period.as_secs_f64();
        let Some(now_comp) = comp else {
            return;
        };
        if now_comp.vblank_duration > 0
            && (now_comp.vblank_duration as f64) > nominal_ticks * VRR_PERIOD_FACTOR
        {
            self.idle_snap = Some(IdleSnap { comp: now_comp });
            return;
        }
        if let Some(prev) = self.idle_snap
            && let Some(measured) =
                measured_ticks_from_comp(prev.comp, now_comp, MIN_IDLE_REFRESHES, u32::MAX / 2)
        {
            if measured <= nominal_ticks * FIXED_PERIOD_FACTOR {
                self.vrr_active = false;
                self.stretch_probe = None;
                self.idle_snap = None;
                self.disarm_cooldown();
            } else {
                self.idle_snap = Some(IdleSnap { comp: now_comp });
            }
        } else {
            // No prior idle snapshot to compare against: probe once via fixed-rate path so a
            // closed game never leaves VRR latched indefinitely.
            self.vrr_active = false;
            self.stretch_probe = None;
            self.idle_snap = None;
            self.disarm_cooldown();
        }
    }

    /// Captures a single compositor snapshot once an active VRR burst settles (mouse release,
    /// wheel settle, or animation end), never on every frame.
    pub(crate) fn note_burst_settled(&mut self, comp: Option<DetailedCounts>) {
        if self.vrr_active
            && let Some(comp) = comp
        {
            self.idle_snap = Some(IdleSnap { comp });
        }
    }

    /// Earliest instant at which the next immediate present is allowed under the one-period
    /// cooldown: targets `last_paint_start + nominal_period` so normal paint cost does not drag
    /// cadence below the monitor's refresh rate, while guaranteeing at least 85% of a period
    /// after `last_present_at` so a slow frame cannot cause back-to-back double-presents.
    pub(crate) fn cooldown_deadline(&self) -> Option<Instant> {
        let period = self.nominal_period?;
        let present = self.last_present_at?;
        let min_gap = period.mul_f64(0.85);
        let floor = present + min_gap;
        let target = self.last_paint_start.unwrap_or(present) + period;
        Some(target.max(floor))
    }

    /// Whether enough time (`>= nominal_period`) has passed since the last present to allow
    /// an immediate `SyncInterval = 0` present right now.
    pub(crate) fn cooldown_elapsed(&self, now: Instant) -> bool {
        self.cooldown_deadline().is_none_or(|due| now >= due)
    }

    /// Arms the lazily created high-resolution cooldown timer for `last_present_at + period`
    /// (or `now + period` if no prior present). Returns `true` if armed.
    pub(crate) fn arm_cooldown(&mut self, now: Instant) -> bool {
        let Some(period) = self.nominal_period else {
            return false;
        };
        let due = self.cooldown_deadline().unwrap_or(now + period);
        if self.timer.is_none() {
            self.timer = LatchTimer::new();
        }
        let Some(timer) = self.timer.as_mut() else {
            return false;
        };
        timer.arm(due);
        self.cooldown_until = timer.armed();
        self.cooldown_until.is_some()
    }

    /// Disarms any pending cooldown timer (used when idle or leaving VRR).
    pub(crate) fn disarm_cooldown(&mut self) {
        self.cooldown_until = None;
        if let Some(timer) = self.timer.as_mut() {
            timer.disarm();
        }
    }

    /// Handle of the armed cooldown timer, if a deferred VRR frame is waiting on cooldown.
    pub(crate) fn cooldown_handle(&self) -> Option<HANDLE> {
        self.cooldown_until?;
        self.timer.as_ref().map(LatchTimer::handle)
    }

    /// Whether an armed cooldown deadline has arrived (within [`late_latch::DUE_SLACK`]).
    pub(crate) fn cooldown_due(&self, now: Instant) -> bool {
        self.cooldown_until
            .is_some_and(|due| now + late_latch::DUE_SLACK >= due)
    }

    /// Clears armed state after the event loop took the cooldown timer's signal.
    pub(crate) fn on_cooldown_fired(&mut self) {
        self.cooldown_until = None;
        if let Some(timer) = self.timer.as_mut() {
            timer.fired();
        }
    }

    /// Records a completed present (painted starting at `paint_start`, presented at
    /// `present_done`), clearing pending demand and any armed cooldown.
    pub(crate) fn note_present(&mut self, paint_start: Instant, present_done: Instant) {
        self.last_paint_start = Some(paint_start);
        self.last_present_at = Some(present_done);
        self.demand_at = None;
        self.disarm_cooldown();
    }

    /// Locks the nominal period for deterministic unit tests regardless of host display rate.
    #[cfg(test)]
    pub(crate) fn set_nominal_for_test(&mut self, period: Option<Duration>) {
        self.nominal_checked = true;
        self.nominal_period = period;
        self.test_period_locked = true;
    }

    /// Whether the OS `LatchTimer` has been allocated yet (for desktop zero-overhead tests).
    #[cfg(test)]
    pub(crate) fn has_timer(&self) -> bool {
        self.timer.is_some()
    }
}

/// Measured QPC ticks per display refresh from two swap-chain statistics samples.
fn measured_ticks_from_swap(prev: SwapSample, now: SwapSample) -> Option<f64> {
    let dr = now
        .sync_refresh_count
        .checked_sub(prev.sync_refresh_count)?;
    if dr == 0 || dr > MAX_CONFIRM_REFRESHES || now.sync_qpc <= prev.sync_qpc {
        return None;
    }
    Some((now.sync_qpc - prev.sync_qpc) as f64 / f64::from(dr))
}

/// Measured QPC ticks per display refresh from two compositor target statistics snapshots.
fn measured_ticks_from_comp(
    prev: DetailedCounts,
    now: DetailedCounts,
    min_refreshes: u32,
    max_refreshes: u32,
) -> Option<f64> {
    let dr = now.refreshes.wrapping_sub(prev.refreshes);
    if dr < min_refreshes || dr > max_refreshes {
        return None;
    }
    let dt = now.presented_time.checked_sub(prev.presented_time)?;
    if dt == 0 {
        return None;
    }
    Some(dt as f64 / f64::from(dr))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQ: i64 = 10_000_000;
    const P240: Duration = Duration::from_nanos(4_166_667);
    const P240_TICKS: i64 = 41_667;
    const P60_TICKS: i64 = 166_667;

    fn swap(present: u32, refresh: u32, qpc: i64) -> SwapSample {
        SwapSample {
            present_count: present,
            present_refresh_count: refresh,
            sync_refresh_count: refresh,
            sync_qpc: qpc,
        }
    }

    fn comp(frame: u64, refreshes: u32, vblank: u64, presented_time: u64) -> DetailedCounts {
        DetailedCounts {
            frame,
            presents: refreshes,
            refreshes,
            vblank_duration: vblank,
            presented_time,
        }
    }

    #[test]
    fn fixed_rate_desktop_never_activates_vrr_or_allocates_timer() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        assert_eq!(p.nominal_period(), Some(P240));
        let t0 = Instant::now();
        p.note_present(t0, t0);
        // Steady 240 Hz wakes: on_signal_wake never asks to sample statistics.
        for i in 1..=20u64 {
            let wake = t0 + Duration::from_micros(i * 4_167);
            p.note_demand(t0 + Duration::from_micros((i - 1) * 4_167));
            assert!(!p.on_signal_wake(wake), "frame {i} should stay fixed-rate");
            p.note_present(wake, wake);
        }
        assert!(!p.is_vrr_active());
        assert!(!p.has_timer(), "desktop must allocate no LatchTimer");

        // Even an isolated 12 ms CPU stall on a fixed 240 Hz monitor is rejected by Stage 2.
        let base = t0 + Duration::from_millis(100);
        p.note_present(base, base);
        p.note_demand(base);
        let stalled = base + Duration::from_millis(12);
        assert!(p.on_signal_wake(stalled));
        assert!(!p.observe_stretch(
            Some(swap(10, 100, 1_000_000)),
            Some(comp(100, 100, P240_TICKS as u64, 1_000_000)),
            FREQ,
        ));
        // Second stall, still 240 Hz actual display refreshes -> still rejected.
        let base2 = stalled + Duration::from_millis(1);
        p.note_present(base2, base2);
        p.note_demand(base2);
        let stalled2 = base2 + Duration::from_millis(12);
        assert!(p.on_signal_wake(stalled2));
        assert!(!p.observe_stretch(
            Some(swap(13, 103, 1_000_000 + 3 * P240_TICKS)),
            Some(comp(
                103,
                103,
                P240_TICKS as u64,
                1_000_000 + 3 * P240_TICKS as u64
            )),
            FREQ,
        ));
        assert!(!p.is_vrr_active());
        assert!(!p.has_timer());
    }

    #[test]
    fn stretched_vrr_refreshes_activate_vrr_and_idle_return_clears_it() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        assert_eq!(p.nominal_period(), Some(P240));
        let t0 = Instant::now();
        p.note_present(t0, t0);
        p.note_demand(t0);

        // Two consecutive 11.3 ms stretched waits with matching SwapSample refresh intervals.
        let t1 = t0 + Duration::from_micros(11_300);
        assert!(p.on_signal_wake(t1));
        assert!(!p.observe_stretch(
            Some(swap(1, 50, 5_000_000)),
            Some(comp(50, 50, P240_TICKS as u64, 5_000_000)),
            FREQ,
        ));
        p.note_present(t1, t1);
        p.note_demand(t1);

        let t2 = t1 + Duration::from_micros(11_300);
        assert!(p.on_signal_wake(t2));
        assert!(p.observe_stretch(
            Some(swap(2, 51, 5_000_000 + 113_000)),
            Some(comp(51, 51, P240_TICKS as u64, 5_000_000 + 113_000)),
            FREQ,
        ));
        assert!(p.is_vrr_active());
        p.note_present(t2, t2);

        // Cooldown enforces >= 1 nominal period between immediate presents.
        assert!(!p.cooldown_elapsed(t2 + Duration::from_millis(2)));
        assert!(p.cooldown_elapsed(t2 + P240));
        assert!(p.arm_cooldown(t2 + Duration::from_millis(2)));
        assert!(p.cooldown_handle().is_some());
        p.disarm_cooldown();
        assert!(p.cooldown_handle().is_none());

        // Settle snapshot at 60 Hz idle -> stays VRR after 200 ms idle.
        p.note_burst_settled(Some(comp(60, 60, P240_TICKS as u64, 6_000_000)));
        let after_idle = t2 + Duration::from_millis(200);
        assert!(p.needs_idle_recheck(after_idle));
        p.finish_idle_recheck(
            Some(comp(
                72,
                72,
                P240_TICKS as u64,
                6_000_000 + 12 * P60_TICKS as u64,
            )),
            FREQ,
        );
        assert!(p.is_vrr_active(), "still 60 Hz while game visible");

        // Now game closes: 48 refreshes at 240 Hz over 200 ms -> clears VRR cleanly.
        p.finish_idle_recheck(
            Some(comp(
                120,
                120,
                P240_TICKS as u64,
                6_000_000 + 12 * P60_TICKS as u64 + 48 * P240_TICKS as u64,
            )),
            FREQ,
        );
        assert!(!p.is_vrr_active(), "returned to fixed 240 Hz");
        assert!(p.cooldown_handle().is_none());
    }
}
