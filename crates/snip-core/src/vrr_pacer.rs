//! Adaptive variable-refresh-rate (VRR) pacing for windowed DirectComposition swap chains
//! (currently the editor; reusable by any paced window).
//!
//! Over a VRR display (FreeSync/G-Sync idling below its maximum refresh rate, or an unoccluded
//! full-screen VRR game behind a smaller window), DWM stretches idle vblanks well past the
//! monitor's nominal refresh period. Calling `Present(1)` and waiting on the swap chain's
//! frame-latency waitable object on input after an idle gap then stalls behind that stretched
//! vblank (~11-20 ms on a 240 Hz display).
//!
//! On an ordinary fixed-rate desktop, `frame_waitable` wakes every nominal refresh period
//! (`<= 1.35 * nominal_period`), so this pacer stays completely passive: zero `GetFrameStatistics`
//! or DWM statistics queries per frame, zero extra timers, and 100% `Present(1)`.
//!
//! When a deferred frame wait stretches past `STRETCH_WAIT_FACTOR * nominal_period`, the pacer
//! confirms VRR from the display's actual refresh period (`IDXGISwapChain::GetFrameStatistics`
//! or `DCompositionGetTargetStatistics`), rejecting isolated CPU scheduler stalls on fixed-rate
//! monitors. While VRR is confirmed:
//! - Input-driven changed frames arriving past the VRR input interval (`max(nominal_period,
//!   MIN_VRR_DRAG_INTERVAL)`) present immediately (`SyncInterval = 0`) so fresh input bypasses
//!   stretched VRR vblanks and avoids building a DWM `FLIP_SEQUENTIAL` presentation queue.
//! - Rapid drag moves arriving inside that interval coalesce onto a lazy one-shot waitable timer
//!   (still presenting `SyncInterval = 0` at `<= ~137 Hz`) instead of falling onto
//!   `frame_waitable` with `SyncInterval = 1`: interleaving `Present(0)` and `Present(1)` on a
//!   `FLIP_SEQUENTIAL` swap chain leaks waitable semaphore credits and builds a 40-56 frame
//!   (>300 ms) DWM backlog when DWM is capped by an unoccluded VRR game.
//! - Continuous non-drag animations (zoom glide, toolbar/button fades) stay paced by
//!   `frame_waitable` (`SyncInterval = 1`), matching DWM's actual scanout without spinning a
//!   240 Hz timer or dropping overwritten frames.
//! - Zero idle wakeups, zero idle timers, and zero idle presents once the window settles.

use std::time::{Duration, Instant};

use snip_render::SwapSample;
use snip_win::DisplayTargetKey;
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

/// Minimum interval between `SyncInterval = 0` VRR drag presents (7.3 ms = ~137 Hz ceiling on
/// 240+ Hz displays). Lets 125 Hz (8.0 ms) mouse input present immediately with zero timer
/// overhead while keeping 250-8000 Hz drags below the ~200+ Hz threshold that contends with
/// DWM over an unoccluded VRR game (60-120 Hz monitors still honor their longer `nominal_period`).
const MIN_VRR_DRAG_INTERVAL: Duration = Duration::from_micros(7_300);

/// Shortest wait armed on the lazy drag cooldown timer (below this, present directly).
const MIN_COOLDOWN_SLEEP: Duration = Duration::from_micros(250);

/// A measured idle refresh period at or below this multiple of the monitor's nominal period
/// confirms the display has returned to fixed-rate refresh.
const FIXED_PERIOD_FACTOR: f64 = 1.05;

/// Maximum refreshes across a confirmation, periodic [`FIXED_RESAMPLE`], or backoff comparison
/// window before treating the saved sample as stale (covers 250-500 ms spans even on 500-1000 Hz
/// panels).
const MAX_RESAMPLE_REFRESHES: u32 = 512;

/// Minimum refreshes across an idle stretch before trusting its average rate to clear VRR.
const MIN_IDLE_REFRESHES: u32 = 4;

/// Idle gap without presents after which the next interaction re-checks whether VRR is still
/// active, so closing a game behind an open window cleanly returns it to fixed-rate pacing.
pub(crate) const VRR_IDLE_RECHECK: Duration = Duration::from_millis(150);

/// How often an actively throttling VRR drag re-checks compositor target statistics so a
/// mid-drag return to fixed nominal refresh (e.g. a borderless game exiting without a display
/// mode change or a 150 ms idle pause) lifts the 137 Hz throttle within a bounded time.
pub(crate) const VRR_ACTIVE_RECHECK: Duration = Duration::from_millis(250);

/// Consecutive nominal-rate [`VRR_ACTIVE_RECHECK`] windows required to clear VRR mid-drag
/// (2 x 250 ms = 500 ms sustained nominal refresh).
const ACTIVE_FIXED_STREAK: u8 = 2;

/// How often an active fixed-rate backoff takes a refresh statistics sample during a slow input
/// stream (~4 requests/s while backed off), bounding VRR confirmation for in-band switches and
/// slow ramps without losing fixed-desktop savings.
const FIXED_RESAMPLE: Duration = Duration::from_millis(250);

/// Maximum baseline sample age trusted for a nominal confirmation outside periodic resampling
/// (pre-backoff confirmation and `BackoffProbe::Confirm`). Exceeds one [`PROBE_BUDGET_REFILL`]
/// (143 ms) plus normal wake spacing so drained-bucket recovery never livelocks.
const CONFIRM_MAX_SPAN: Duration = Duration::from_millis(180);

/// Floor for the measured QPC span cap on reserved nominal confirmations, tolerating normal
/// short-interval compositor timestamp lag while keeping delayed-sample dilution below the
/// 330 ms confirmation bound (`< 328.93 ms` for wall age `L <= 142 ms`).
const CONFIRM_QPC_MIN_SPAN: Duration = Duration::from_millis(150);

/// Slack above wall-clock age `L` allowed for a reserved nominal confirmation's measured QPC span
/// (`clamp(L + 8 ms, 150 ms, 180 ms)`). Couples measured dilution to earned token-bucket credit
/// so a delayed pre-switch sample cannot dilute more VRR time than the limiter earned (peak
/// worst case at `L = 143 ms`: `dt <= 151 ms` => `< 329.11 ms <= 330 ms` from first wake).
const CONFIRM_QPC_WALL_SLACK: Duration = Duration::from_millis(8);

/// Maximum baseline sample age and measured QPC span trusted for a nominal periodic
/// [`FIXED_RESAMPLE`], `Jump`, or `SustainedShift` probe inside backoff. Covers a full
/// [`FIXED_RESAMPLE`] interval plus wake rounding while bounding VRR dilution to `< 55.1 ms`.
const RESAMPLE_MAX_SPAN: Duration = Duration::from_millis(300);

/// Consecutive nominal-rate stretch probe intervals required before engaging fixed-rate backoff,
/// preventing a single 1-refresh DWM jitter frame at the start of a VRR drag from locking out
/// VRR detection.
const FIXED_CONFIRM_STREAK: u8 = 2;

/// Consecutive fast nominal-rate wakes (`<= STRETCH_WAIT_FACTOR * nominal`) required to clear a
/// pre-backoff [`StretchProbe`] or cancel an already-pending `BackoffProbe::Confirm`. An
/// isolated fast wake between consecutive successful probes (such as alternating `[16, 5.7]` ms
/// VRR waits whose short wait measures `<= 5.625 ms` after paint-timestamp offset) keeps the
/// confirmation baseline eligible, whereas a baseline spanning both a fast wake and a
/// rate-limited (skipped) stretched wake requires a fresh delta.
const FAST_INTERRUPT_STREAK: u8 = 2;

/// Immediate backoff-break ratio: break immediately when wake spacing rises above
/// `hi * 6 / 5` (+20%) or drops below `lo * 4 / 5` (-20%) relative to the confirmed baseline
/// range `[lo, hi]`, so sudden VRR switches (such as `8 -> 11 ms` or `6 -> 7.4 ms`) probe on
/// wake 1 and confirm VRR on wake 2.
const BACKOFF_IMMEDIATE_NUM_HI: u128 = 6;
const BACKOFF_IMMEDIATE_NUM_LO: u128 = 4;
const BACKOFF_IMMEDIATE_DEN: u128 = 5;

/// Minimum margin around the confirmed spacing range `[lo, hi]` before counting a wake toward a
/// sustained same-side shift.
const BACKOFF_SHIFT_MIN_MARGIN: Duration = Duration::from_micros(500);

/// Relative margin around `[lo, hi]` (6% of midrange), paired with
/// [`BACKOFF_SHIFT_MIN_MARGIN`] as `max(0.5 ms, 6% of midrange)`.
const BACKOFF_SHIFT_MARGIN_PCT: u128 = 6;

/// Consecutive wakes outside `(lo - margin, hi + margin)` on the same side required to break
/// fixed-rate backoff, catching sustained moderate shifts (such as `8 -> 9.5 ms`) and slow
/// ramps while resetting on isolated spikes or alternating jitter.
const BACKOFF_SHIFT_STREAK: u8 = 3;
const _: () = assert!(BACKOFF_SHIFT_STREAK >= 2);

/// Maximum number of recent stretched waits kept in the fixed-rate backoff ring so `[lo, hi]`
/// follows ongoing jitter and expires old extremes within one [`FIXED_RESAMPLE`] period.
const BACKOFF_WINDOW_CAP: usize = 16;

/// Standalone fixed-rate probe limiter refill interval (`143 ms`):
/// - `6 * 143 ms = 858 ms <= 1000 ms < 1001 ms = 7 * 143 ms`, so combined with
///   [`PROBE_BUDGET_BURST`] = 6 every closed 1 s window allows at most [`PROBE_MAX_PER_SEC`] = 12
///   statistics requests regardless of waits, snapshots, idle gaps, or resets.
/// - Two full refills take `2 * 143 ms = 286 ms`, guaranteeing that even from zero credit after a
///   false alarm plus display invalidation, every sustained VRR switch confirms within 330 ms.
const PROBE_BUDGET_REFILL: Duration = Duration::from_millis(143);

/// Maximum burst capacity of [`ProbeRateLimiter`] (in tokens). Covers 3 initial fixed-rate
/// confirmation probes plus immediate wake-2 VRR switch or stale-spike recovery (`3 + 3 = 6`).
const PROBE_BUDGET_BURST: u32 = 6;

/// Reserved floor of [`ProbeRateLimiter`] (in tokens). Ordinary backoff probes (`Resample`,
/// `Jump`, `SustainedShift`) may only spend down to this floor; switch-confirmation probes
/// (`BackoffProbe::Confirm` and pre-backoff probes) may spend the reserved token down to zero.
const PROBE_BUDGET_RESERVE: u32 = 1;

/// Exact provable upper bound on fixed-rate stretch-probe statistics requests (`on_signal_wake`
/// returning `true`) in any closed 1-second window across every input sequence.
#[cfg(test)]
const PROBE_MAX_PER_SEC: u32 =
    PROBE_BUDGET_BURST + (1_000_000_000u128 / PROBE_BUDGET_REFILL.as_nanos()) as u32;

const _: () = {
    let cost_ns = PROBE_BUDGET_REFILL.as_nanos();
    let max_per_sec = PROBE_BUDGET_BURST as u128 + (1_000_000_000u128 / cost_ns);
    assert!(cost_ns > 0);
    assert!(PROBE_BUDGET_RESERVE >= 1);
    assert!(PROBE_BUDGET_BURST >= PROBE_BUDGET_RESERVE + 2);
    assert!(FIXED_RESAMPLE.as_nanos() >= cost_ns);
    assert!(CONFIRM_QPC_MIN_SPAN.as_nanos() >= cost_ns);
    assert!(CONFIRM_QPC_MIN_SPAN.as_nanos() <= CONFIRM_MAX_SPAN.as_nanos());
    assert!(max_per_sec == 12);
    // Proof check: (max_per_sec + 1) requests exceed full initial burst + 1 s of continuous refill.
    assert!(cost_ns * (max_per_sec + 1) > cost_ns * (PROBE_BUDGET_BURST as u128) + 1_000_000_000);
};

/// Direction of an out-of-band wake spacing excursion during fixed-rate backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShiftSide {
    Below,
    Above,
}

/// Reason a backoff-originated sample was requested in [`VrrPacer::on_signal_wake`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackoffProbe {
    /// Periodic [`FIXED_RESAMPLE`] check due: compare against `last_sample` and relearn
    /// `[lo, hi]` from the bounded recent-waits window.
    Resample,
    /// Immediate jump check (outside +/-20% bounds, or wake immediately after a nominal jump
    /// that is still outside the band).
    Jump,
    /// Sustained same-side shift (`BACKOFF_SHIFT_STREAK` consecutive wakes outside margin).
    SustainedShift,
    /// Follow-up confirmation after an inconclusive (ambiguous/unavailable) or wake-1 stretched
    /// backoff probe.
    Confirm,
}

/// Single-wake follow-up state carried inside [`FixedBackoffState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FollowUp {
    /// Normal backed-off state.
    None,
    /// Previous wake was a single nominal jump probe against an older baseline: if the very
    /// next wake is also outside the band, probe it (ordinary budget permitting) for a crisp
    /// 1-wake delta so diluted wake-1 VRR switches still confirm on wake 2.
    NominalJump,
    /// Previous backoff probe was stretched (short span), ambiguous (`> 1.05x`), or inconclusive
    /// (stale/too-old baseline): probe on the next stretched wake using the reserved floor so
    /// confirmation runs immediately without waiting for an ordinary refill.
    Confirm,
}

/// Fixed-capacity ring of recent stretched wakes `(timestamp, waited)` while backed off.
#[derive(Debug, Clone, Copy)]
struct RecentWaits {
    entries: [(Instant, Duration); BACKOFF_WINDOW_CAP],
    len: usize,
    head: usize,
}

impl RecentWaits {
    fn new(now: Instant) -> Self {
        Self {
            entries: [(now, Duration::ZERO); BACKOFF_WINDOW_CAP],
            len: 0,
            head: 0,
        }
    }

    fn push(&mut self, at: Instant, waited: Duration) {
        self.entries[self.head] = (at, waited);
        self.head = (self.head + 1) % BACKOFF_WINDOW_CAP;
        if self.len < BACKOFF_WINDOW_CAP {
            self.len += 1;
        }
    }

    /// Collects waits whose age at `now` is within one [`FIXED_RESAMPLE`] period.
    fn collect_active(&self, now: Instant) -> ([Duration; BACKOFF_WINDOW_CAP], usize) {
        let mut buf = [Duration::ZERO; BACKOFF_WINDOW_CAP];
        let mut n = 0usize;
        for &(at, w) in &self.entries[..self.len] {
            if now.saturating_duration_since(at) <= FIXED_RESAMPLE {
                buf[n] = w;
                n += 1;
            }
        }
        (buf, n)
    }

    /// Trimmed range from the active recent window: drops a single low and high outlier when at
    /// least 4 waits are present (`[2nd_min, 2nd_max]`), so isolated spikes never widen `[lo, hi]`
    /// while recurring jitter stays covered and old extremes expire within one resample period.
    fn window_range(&self, now: Instant) -> Option<(Duration, Duration)> {
        let (mut buf, n) = self.collect_active(now);
        if n == 0 {
            return None;
        }
        buf[..n].sort_unstable();
        if n >= 4 {
            Some((buf[1], buf[n - 2]))
        } else {
            Some((buf[0], buf[n - 1]))
        }
    }

    /// Full `[min, max]` of waits in the active recent window (used once `>= 2` out-of-band
    /// nominal wakes are observed inside the window to cover alternating/recurring jitter fast).
    fn window_full_range(&self, now: Instant) -> Option<(Duration, Duration)> {
        let (buf, n) = self.collect_active(now);
        if n == 0 {
            return None;
        }
        let mut lo = buf[0];
        let mut hi = buf[0];
        for &w in &buf[1..n] {
            lo = lo.min(w);
            hi = hi.max(w);
        }
        Some((lo, hi))
    }

    fn count_outside(&self, now: Instant, pred: impl Fn(Duration) -> bool) -> usize {
        let mut count = 0usize;
        for &(at, w) in &self.entries[..self.len] {
            if now.saturating_duration_since(at) <= FIXED_RESAMPLE && pred(w) {
                count += 1;
            }
        }
        count
    }
}

/// Spending tier for [`ProbeRateLimiter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeTier {
    /// Ordinary backoff probes (`Resample`, `Jump`, `SustainedShift`): may only spend down to
    /// the reserved floor (`credit_ns >= reserve_ns + cost_ns`), guaranteeing that a follow-up
    /// `Confirm` always has immediate reserved credit.
    Ordinary,
    /// Switch-confirmation probes (`BackoffProbe::Confirm` and pre-backoff probes): may spend
    /// into the reserved floor (`credit_ns >= cost_ns`, never below zero).
    Reserved,
}

/// Standalone, exact integer-nanosecond token bucket bounding every fixed-rate stretch-probe
/// statistics request (`VrrPacer::on_signal_wake`). Completely separate from detection state:
/// no reset path (idle gaps, display invalidation, session recovery, VRR transitions, or backoff
/// rebuilds) ever clears or refills it outside elapsed monotonic time.
#[derive(Debug, Clone, Copy)]
struct ProbeRateLimiter {
    /// Available credit in nanoseconds (`0..=cap_ns()`), where 1 request costs
    /// `PROBE_BUDGET_REFILL.as_nanos()`.
    credit_ns: u128,
    last_refill: Instant,
}

impl ProbeRateLimiter {
    const fn cost_ns() -> u128 {
        PROBE_BUDGET_REFILL.as_nanos()
    }

    const fn cap_ns() -> u128 {
        Self::cost_ns().saturating_mul(PROBE_BUDGET_BURST as u128)
    }

    const fn reserve_ns() -> u128 {
        Self::cost_ns().saturating_mul(PROBE_BUDGET_RESERVE as u128)
    }

    fn new(now: Instant) -> Self {
        Self {
            credit_ns: Self::cap_ns(),
            last_refill: now,
        }
    }

    fn try_take(&mut self, now: Instant, tier: ProbeTier) -> bool {
        let elapsed_ns = now.saturating_duration_since(self.last_refill).as_nanos();
        if elapsed_ns > 0 {
            self.credit_ns = self
                .credit_ns
                .saturating_add(elapsed_ns)
                .min(Self::cap_ns());
            self.last_refill = now;
        }
        let cost = Self::cost_ns();
        let min_required = match tier {
            ProbeTier::Ordinary => Self::reserve_ns().saturating_add(cost),
            ProbeTier::Reserved => cost,
        };
        if self.credit_ns >= min_required {
            self.credit_ns -= cost;
            true
        } else {
            false
        }
    }
}

/// Active fixed-rate backoff state: holds the periodic [`FIXED_RESAMPLE`] and window-relearn
/// deadlines, the learned spacing range `[lo, hi]` derived from [`RecentWaits`], the baseline
/// statistics sample, the consecutive same-side shift counter, and the single-wake [`FollowUp`]
/// / `pending_probe` state. Rate limiting lives separately in [`VrrPacer::probe_limiter`].
#[derive(Debug, Clone, Copy)]
struct FixedBackoffState {
    next_resample: Instant,
    next_relearn: Instant,
    range: Option<(Duration, Duration)>,
    recent: RecentWaits,
    last_sample: StretchProbe,
    /// Set when a fast nominal-rate wake (`<= STRETCH_WAIT_FACTOR * nominal`) occurs after an
    /// unconfirmed `last_sample`, when a run of at least [`FAST_INTERRUPT_STREAK`] consecutive
    /// fast wakes cancels `FollowUp::Confirm`, or when a `FollowUp::Confirm` baseline spans both a
    /// fast wake and a rate-limited (skipped) probe, marking `[last_sample, cur]` as interrupted so
    /// a prior VRR burst cannot falsely trigger VRR after returning to fixed rate.
    sample_interrupted: bool,
    shift_side: Option<ShiftSide>,
    shift_streak: u8,
    follow_up: FollowUp,
    pending_probe: Option<BackoffProbe>,
}

impl FixedBackoffState {
    fn new(
        now: Instant,
        first_confirm: Option<(Instant, Duration)>,
        second_confirm: Option<Duration>,
        last_sample: StretchProbe,
    ) -> Self {
        let mut recent = RecentWaits::new(now);
        if let Some((at, w)) = first_confirm {
            recent.push(at, w);
        }
        if let Some(w) = second_confirm {
            recent.push(now, w);
        }
        let range = recent.window_range(now);
        Self {
            next_resample: now + FIXED_RESAMPLE,
            next_relearn: now + FIXED_RESAMPLE,
            range,
            recent,
            last_sample,
            sample_interrupted: false,
            shift_side: None,
            shift_streak: 0,
            follow_up: FollowUp::None,
            pending_probe: None,
        }
    }

    fn set_sample(&mut self, sample: StretchProbe) {
        self.last_sample = sample;
        self.sample_interrupted = false;
    }

    fn reset_shift(&mut self) {
        self.shift_side = None;
        self.shift_streak = 0;
    }

    /// Classifies `waited` against `(lo - margin, hi + margin)` consistently on both sides:
    /// equality at either margin counts as outside (`>= hi + margin` -> `Above`,
    /// `<= lo - margin` -> `Below`).
    fn band_side(&self, waited: Duration) -> Option<ShiftSide> {
        let (lo, hi) = self.range?;
        let waited_ns = waited.as_nanos();
        let lo_ns = lo.as_nanos();
        let hi_ns = hi.as_nanos();
        let mid_ns = lo_ns.saturating_add(hi_ns) / 2;
        let margin_ns = (mid_ns.saturating_mul(BACKOFF_SHIFT_MARGIN_PCT) / 100)
            .max(BACKOFF_SHIFT_MIN_MARGIN.as_nanos());
        if waited_ns >= hi_ns.saturating_add(margin_ns) {
            Some(ShiftSide::Above)
        } else if waited_ns <= lo_ns.saturating_sub(margin_ns) {
            Some(ShiftSide::Below)
        } else {
            None
        }
    }

    fn in_band(&self, waited: Duration) -> bool {
        self.range.is_some() && self.band_side(waited).is_none()
    }

    fn immediate_jump_side(&self, waited: Duration) -> Option<ShiftSide> {
        let (lo, hi) = self.range?;
        let waited_ns = waited.as_nanos();
        let lo_ns = lo.as_nanos();
        let hi_ns = hi.as_nanos();
        if waited_ns.saturating_mul(BACKOFF_IMMEDIATE_DEN)
            > hi_ns.saturating_mul(BACKOFF_IMMEDIATE_NUM_HI)
        {
            Some(ShiftSide::Above)
        } else if waited_ns.saturating_mul(BACKOFF_IMMEDIATE_DEN)
            < lo_ns.saturating_mul(BACKOFF_IMMEDIATE_NUM_LO)
        {
            Some(ShiftSide::Below)
        } else {
            None
        }
    }

    fn evaluate(&mut self, now: Instant, waited: Duration) -> Option<BackoffProbe> {
        self.pending_probe = None;
        self.recent.push(now, waited);

        let side = self.band_side(waited);
        let immediate = self.immediate_jump_side(waited);

        match side {
            Some(s) if self.shift_side == Some(s) => {
                self.shift_streak = self.shift_streak.saturating_add(1);
            }
            Some(s) => {
                self.shift_side = Some(s);
                self.shift_streak = 1;
            }
            None => {
                self.reset_shift();
            }
        }

        let want = if self.follow_up == FollowUp::Confirm {
            Some(BackoffProbe::Confirm)
        } else if now >= self.next_resample {
            Some(BackoffProbe::Resample)
        } else if immediate.is_some() || (self.follow_up == FollowUp::NominalJump && side.is_some())
        {
            Some(BackoffProbe::Jump)
        } else if self.shift_streak >= BACKOFF_SHIFT_STREAK {
            Some(BackoffProbe::SustainedShift)
        } else {
            None
        };

        if side.is_none() && self.follow_up == FollowUp::NominalJump {
            self.follow_up = FollowUp::None;
        }

        want
    }
}

/// Previous sample captured on a stretched wake while confirming VRR.
#[derive(Debug, Clone, Copy)]
struct StretchProbe {
    at: Instant,
    sample: Option<SwapSample>,
    comp: Option<DetailedCounts>,
    /// A fast nominal-rate wake (`<= STRETCH_WAIT_FACTOR * nominal`) occurred after this sample
    /// was captured.
    saw_fast_wake: bool,
    /// A stretched wake's probe was denied by [`ProbeRateLimiter`] after this sample was captured.
    saw_skipped_probe: bool,
}

impl StretchProbe {
    fn new(at: Instant, sample: Option<SwapSample>, comp: Option<DetailedCounts>) -> Self {
        Self {
            at,
            sample,
            comp,
            saw_fast_wake: false,
            saw_skipped_probe: false,
        }
    }

    /// True when the interval from this baseline spans both a fast nominal-rate wake and a
    /// rate-limited (skipped) stretched wake, so a stretched average could mix an unprobed past
    /// VRR burst with a later return to fixed rate.
    fn spans_fast_and_skipped(self) -> bool {
        self.saw_fast_wake && self.saw_skipped_probe
    }
}

/// Classification of a refresh interval between two [`StretchProbe`] samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleVerdict {
    /// Measured refresh period strictly exceeded `VRR_PERIOD_FACTOR * nominal`.
    Stretched,
    /// Measured refresh period fell in `(FIXED_PERIOD_FACTOR, VRR_PERIOD_FACTOR] * nominal`.
    Ambiguous,
    /// Measured refresh period was `<= FIXED_PERIOD_FACTOR * nominal` within the trusted span.
    Nominal,
    /// No advancing refresh delta, or baseline span exceeded the trusted nominal window.
    Unavailable,
}

/// Per-window VRR detector and input-after-gap immediate-present gate.
pub(crate) struct VrrPacer {
    /// Cached monitor handle (`HMONITOR` as raw integer) for cheap monitor-change checks.
    monitor: isize,
    /// Cached hardware display-path key for matching `DCompositionGetTargetStatistics` to this
    /// window's monitor; refreshed only when `monitor` or the display configuration changes.
    target_key: Option<DisplayTargetKey>,
    /// Whether `nominal_period` has been queried for the current display/monitor.
    nominal_checked: bool,
    /// Monitor's nominal refresh period from `EnumDisplaySettingsW`; `None` if unknown.
    nominal_period: Option<Duration>,
    /// Timestamp of the last presented frame's completion.
    last_present_at: Option<Instant>,
    /// Prior stretched-wait sample awaiting confirmation on the next stretched wake.
    stretch_probe: Option<StretchProbe>,
    /// Consecutive fast nominal-rate wakes (`<= STRETCH_WAIT_FACTOR * nominal`). Only a run of at
    /// least [`FAST_INTERRUPT_STREAK`] consecutive fast wakes clears `stretch_probe` or cancels a
    /// pending `FollowUp::Confirm`.
    fast_wake_streak: u8,
    /// Suppresses repeat stretch probes once display statistics confirm fixed nominal refresh on
    /// a slower input stream (e.g. 125 Hz drag at 240 Hz), taking a periodic [`FIXED_RESAMPLE`]
    /// sample every 250 ms and relearning `[lo, hi]` from recent waits.
    fixed_backoff: Option<FixedBackoffState>,
    /// Standalone rate limiter bounding every fixed-rate stretch-probe request across all
    /// detection state, idle gaps, display invalidations, session recoveries, VRR transitions, and
    /// backoff rebuilds. Lazily initialized on the first stretched probe (never touched on steady
    /// fixed 240 Hz) and never reset.
    probe_limiter: Option<ProbeRateLimiter>,
    /// Consecutive nominal-rate intervals seen during stretch probing before engaging backoff.
    fixed_confirm_streak: u8,
    /// First confirmed nominal wake `(timestamp, waited)` of the current confirmation streak
    /// (excluding the unconfirmed pre-streak seed gap), used to seed [`RecentWaits`] and `[lo, hi]`.
    first_confirm_wait: Option<(Instant, Duration)>,
    /// Wake spacing of the most recent stretched signal wake awaiting `observe_stretch`.
    last_probe_waited: Option<Duration>,
    /// Confirmed VRR mode: input-driven changed frames use `SyncInterval = 0` rate-limited to
    /// `vrr_input_interval()`, coalescing faster drag moves onto a lazy one-shot timer; non-drag
    /// animations stay paced by `frame_waitable` (`SyncInterval = 1`).
    vrr_active: bool,
    /// Snapshot captured when the last VRR burst settled (for idle return-to-fixed checks).
    idle_snap: Option<DetailedCounts>,
    /// Last time an active VRR drag re-checked compositor refresh statistics.
    active_recheck_at: Option<Instant>,
    /// Prior compositor snapshot for periodic mid-drag return-to-fixed checks.
    active_snap: Option<DetailedCounts>,
    /// Prior swap-chain snapshot fallback for periodic mid-drag checks when per-target
    /// compositor statistics for this window's monitor are unavailable.
    active_swap_snap: Option<SwapSample>,
    /// Consecutive [`VRR_ACTIVE_RECHECK`] windows measured at nominal refresh rate.
    active_fixed_streak: u8,
    /// Lazy one-shot waitable timer used only to flush a coalesced VRR drag move when input
    /// arrives faster than `vrr_input_interval()`. Never allocated on fixed-rate desktops.
    drag_timer: Option<LatchTimer>,
    /// Locks `nominal_period` across display invalidations in deterministic unit tests.
    #[cfg(test)]
    test_period_locked: bool,
}

impl VrrPacer {
    /// Creates an inactive pacer. Allocates no OS handles and makes no syscalls.
    pub(crate) fn new() -> Self {
        Self {
            monitor: 0,
            target_key: None,
            nominal_checked: false,
            nominal_period: None,
            last_present_at: None,
            stretch_probe: None,
            fast_wake_streak: 0,
            fixed_backoff: None,
            probe_limiter: None,
            fixed_confirm_streak: 0,
            first_confirm_wait: None,
            last_probe_waited: None,
            vrr_active: false,
            idle_snap: None,
            active_recheck_at: None,
            active_snap: None,
            active_swap_snap: None,
            active_fixed_streak: 0,
            drag_timer: None,
            #[cfg(test)]
            test_period_locked: false,
        }
    }

    /// Whether VRR mode is currently active.
    pub(crate) fn is_vrr_active(&self) -> bool {
        self.vrr_active
    }

    /// Cached hardware display-path key for this window's monitor, if resolved.
    pub(crate) fn target_key(&self) -> Option<DisplayTargetKey> {
        self.target_key
    }

    /// Looks up and caches the nominal refresh period and display target key for `hwnd`'s
    /// monitor once per display configuration. No-op once cached.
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
        self.target_key = snip_win::display_target_for_monitor(self.monitor);
    }

    /// Activates VRR mode and clears fixed-rate probing/backoff and active-recheck state.
    /// Does not touch [`Self::probe_limiter`].
    fn activate_vrr(&mut self) {
        self.vrr_active = true;
        self.stretch_probe = None;
        self.clear_fixed_backoff();
        self.active_recheck_at = None;
        self.active_snap = None;
        self.active_swap_snap = None;
        self.active_fixed_streak = 0;
    }

    /// Clears confirmed VRR state and disarms any pending drag cooldown timer.
    /// Does not touch [`Self::probe_limiter`].
    fn clear_vrr(&mut self) {
        self.disarm_cooldown();
        self.vrr_active = false;
        self.stretch_probe = None;
        self.fast_wake_streak = 0;
        self.idle_snap = None;
        self.active_recheck_at = None;
        self.active_snap = None;
        self.active_swap_snap = None;
        self.active_fixed_streak = 0;
    }

    /// Display mode or DPI changed: forgets the cached refresh rate and clears VRR state so
    /// the new display mode is measured afresh.
    pub(crate) fn invalidate_display(&mut self) {
        self.clear_vrr();
        self.clear_fixed_backoff();
        #[cfg(test)]
        if self.test_period_locked {
            return;
        }
        self.monitor = 0;
        self.target_key = None;
        self.nominal_checked = false;
        self.nominal_period = None;
    }

    /// Resets in-progress fixed-rate confirmation tracking without clearing an active backoff.
    fn reset_fixed_confirm(&mut self) {
        self.fixed_confirm_streak = 0;
        self.first_confirm_wait = None;
        self.last_probe_waited = None;
    }

    /// Clears the fixed-rate probe backoff (e.g. on window activation, when a VRR game may
    /// have just appeared behind the editor) without touching [`Self::probe_limiter`]. Zero
    /// syscalls.
    pub(crate) fn clear_fixed_backoff(&mut self) {
        self.fixed_backoff = None;
        self.stretch_probe = None;
        self.fast_wake_streak = 0;
        self.reset_fixed_confirm();
    }

    /// Draws one token from the standalone [`ProbeRateLimiter`], lazily initializing it on the
    /// very first stretched probe. Never touched on steady fixed 240 Hz, and never reset.
    fn take_probe_budget(&mut self, now: Instant, tier: ProbeTier) -> bool {
        let limiter = self
            .probe_limiter
            .get_or_insert_with(|| ProbeRateLimiter::new(now));
        limiter.try_take(now, tier)
    }

    /// Checks whether `hwnd` moved onto a different monitor (e.g. from a 240 Hz VRR monitor
    /// to a 60 Hz fixed monitor of the same DPI) and invalidates cached state only when it did.
    pub(crate) fn check_monitor_changed(&mut self, hwnd: HWND) {
        #[cfg(test)]
        if self.test_period_locked {
            return;
        }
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
        self.clear_vrr();
        self.last_present_at = None;
        self.clear_fixed_backoff();
    }

    /// Called when `frame_waitable` signals on the fixed-rate path (`!vrr_active`), reusing
    /// the loop's wake timestamp `now`. Returns `true` only when the gap since the previous
    /// present falls in `(STRETCH_WAIT_FACTOR * nominal_period, VRR_IDLE_RECHECK)` and we are
    /// either not backed off or due for a [`FIXED_RESAMPLE`] / spacing-break check, meaning the
    /// caller should sample display statistics and call [`Self::observe_stretch`]. Zero extra
    /// clock reads, zero range arithmetic, and zero syscalls on fixed-rate desktops.
    pub(crate) fn on_signal_wake(&mut self, now: Instant) -> bool {
        let Some(period) = self.nominal_period else {
            self.stretch_probe = None;
            self.fast_wake_streak = 0;
            return false;
        };
        let Some(from) = self.last_present_at else {
            return false;
        };
        let waited = now.saturating_duration_since(from);
        if waited >= VRR_IDLE_RECHECK {
            self.clear_fixed_backoff();
            return false;
        }
        if waited.as_secs_f64() <= period.as_secs_f64() * STRETCH_WAIT_FACTOR {
            self.fast_wake_streak = self.fast_wake_streak.saturating_add(1);
            self.reset_fixed_confirm();
            if self.fast_wake_streak >= FAST_INTERRUPT_STREAK {
                self.stretch_probe = None;
            } else if let Some(probe) = self.stretch_probe.as_mut() {
                probe.saw_fast_wake = true;
                if probe.spans_fast_and_skipped() {
                    self.stretch_probe = None;
                }
            }
            if let Some(backoff) = self.fixed_backoff.as_mut() {
                backoff.pending_probe = None;
                backoff.reset_shift();
                if backoff.follow_up == FollowUp::NominalJump {
                    backoff.follow_up = FollowUp::None;
                }
                if backoff.follow_up == FollowUp::Confirm {
                    if self.fast_wake_streak >= FAST_INTERRUPT_STREAK {
                        backoff.follow_up = FollowUp::None;
                        backoff.sample_interrupted = true;
                    } else {
                        backoff.last_sample.saw_fast_wake = true;
                        if backoff.last_sample.spans_fast_and_skipped() {
                            backoff.sample_interrupted = true;
                        }
                    }
                } else {
                    backoff.sample_interrupted = true;
                }
            }
            return false;
        }
        self.fast_wake_streak = 0;
        if let Some(mut backoff) = self.fixed_backoff.take() {
            let Some(probe) = backoff.evaluate(now, waited) else {
                self.fixed_backoff = Some(backoff);
                self.stretch_probe = None;
                return false;
            };
            let tier = if probe == BackoffProbe::Confirm {
                ProbeTier::Reserved
            } else {
                ProbeTier::Ordinary
            };
            if !self.take_probe_budget(now, tier) {
                // Budget exhausted: out-of-range wakes already updated `recent` and `shift_streak`,
                // and `Confirm` / `next_resample` remain pending until credit refills.
                if backoff.follow_up == FollowUp::NominalJump {
                    backoff.follow_up = FollowUp::None;
                }
                backoff.last_sample.saw_skipped_probe = true;
                if backoff.last_sample.spans_fast_and_skipped() {
                    backoff.sample_interrupted = true;
                }
                self.fixed_backoff = Some(backoff);
                self.stretch_probe = None;
                return false;
            }
            backoff.pending_probe = Some(probe);
            self.fixed_backoff = Some(backoff);
            self.last_probe_waited = Some(waited);
            return true;
        }
        if !self.take_probe_budget(now, ProbeTier::Reserved) {
            if let Some(probe) = self.stretch_probe.as_mut() {
                probe.saw_skipped_probe = true;
                if probe.spans_fast_and_skipped() {
                    self.stretch_probe = None;
                }
            }
            return false;
        }
        self.last_probe_waited = Some(waited);
        true
    }

    /// Evaluates display statistics sampled after a stretched `frame_waitable` wake at `now`.
    /// Confirms VRR only when the actual display refresh period exceeds [`VRR_PERIOD_FACTOR`]
    /// times nominal, rejecting isolated CPU stalls and slow input streams on fixed-rate
    /// monitors (and backing off with periodic [`FIXED_RESAMPLE`] checks once fixed nominal
    /// refresh is confirmed).
    pub(crate) fn observe_stretch(
        &mut self,
        now: Instant,
        sample: Option<SwapSample>,
        comp: Option<DetailedCounts>,
        qpc_freq: i64,
    ) -> bool {
        let current_waited = self.last_probe_waited.take();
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
        let fixed_ceiling = nominal_ticks * FIXED_PERIOD_FACTOR;
        let cur = StretchProbe::new(now, sample, comp);

        // Instant confirmation if DWM target stats directly report a stretched vblank duration.
        if let Some(c) = comp
            && c.vblank_duration > 0
            && (c.vblank_duration as f64) > threshold
        {
            self.activate_vrr();
            return true;
        }

        // Backoff-originated probe (Resample, Jump, SustainedShift, or Confirm).
        if let Some(mut backoff) = self.fixed_backoff.take() {
            let Some(probe_kind) = backoff.pending_probe.take() else {
                self.fixed_backoff = Some(backoff);
                return false;
            };
            let (max_nominal_span, max_qpc_span) = if probe_kind == BackoffProbe::Confirm {
                let wall_age = now.saturating_duration_since(backoff.last_sample.at);
                (CONFIRM_MAX_SPAN, confirm_max_qpc_span(wall_age))
            } else {
                (RESAMPLE_MAX_SPAN, RESAMPLE_MAX_SPAN)
            };
            let verdict = measure_interval(
                backoff.last_sample,
                cur,
                now,
                max_nominal_span,
                max_qpc_span,
                threshold,
                fixed_ceiling,
                qpc_freq,
            );
            // If fast nominal-rate wakes occurred after `last_sample`, do not trust a stretched
            // average across that interruption (a past VRR burst before the fast wakes could
            // bias the average); require a fresh delta while preserving the learned band.
            let verdict = if backoff.sample_interrupted && verdict == SampleVerdict::Stretched {
                SampleVerdict::Unavailable
            } else {
                verdict
            };

            match probe_kind {
                BackoffProbe::Resample => match verdict {
                    SampleVerdict::Stretched => {
                        self.activate_vrr();
                        return true;
                    }
                    SampleVerdict::Nominal => {
                        if let Some(r) = backoff.recent.window_range(now) {
                            backoff.range = Some(r);
                        }
                        let is_immediate_jump = current_waited
                            .is_some_and(|w| backoff.immediate_jump_side(w).is_some());
                        if is_immediate_jump || current_waited.is_some_and(|w| backoff.in_band(w)) {
                            backoff.reset_shift();
                        }
                        backoff.set_sample(cur);
                        backoff.next_resample = now + FIXED_RESAMPLE;
                        backoff.next_relearn = now + FIXED_RESAMPLE;
                        backoff.follow_up = if is_immediate_jump {
                            FollowUp::NominalJump
                        } else {
                            FollowUp::None
                        };
                        self.fixed_backoff = Some(backoff);
                        self.stretch_probe = None;
                        return false;
                    }
                    SampleVerdict::Ambiguous | SampleVerdict::Unavailable => {
                        backoff.set_sample(cur);
                        backoff.follow_up = FollowUp::Confirm;
                        backoff.reset_shift();
                        self.fixed_backoff = Some(backoff);
                        self.stretch_probe = None;
                        return false;
                    }
                },
                BackoffProbe::Jump => {
                    let was_follow_up = backoff.follow_up == FollowUp::NominalJump;
                    let long_span =
                        now.saturating_duration_since(backoff.last_sample.at) >= FIXED_RESAMPLE / 2;
                    match verdict {
                        SampleVerdict::Stretched => {
                            if was_follow_up || long_span {
                                self.activate_vrr();
                                return true;
                            }
                            backoff.set_sample(cur);
                            backoff.follow_up = FollowUp::Confirm;
                            backoff.reset_shift();
                            self.fixed_backoff = Some(backoff);
                            self.stretch_probe = None;
                            return false;
                        }
                        SampleVerdict::Nominal => {
                            let outside = backoff.recent.count_outside(now, |w| {
                                backoff.band_side(w).is_some()
                                    || backoff.immediate_jump_side(w).is_some()
                            });
                            if outside >= 2 {
                                // Prefer the trimmed [2nd_min, 2nd_max] range whenever it already
                                // covers this wake so a single expiring old extreme is not dragged
                                // along; fall back to full [min, max] for fresh opposite-side
                                // alternating pairs (e.g. [7.25, 7.25, 5.76, 8.74]).
                                let trimmed = backoff.recent.window_range(now);
                                let covers_current = trimmed
                                    .zip(current_waited)
                                    .is_some_and(|((lo, hi), w)| w >= lo && w <= hi);
                                backoff.range = if covers_current {
                                    trimmed
                                } else {
                                    backoff.recent.window_full_range(now)
                                };
                                backoff.next_relearn = now + FIXED_RESAMPLE;
                                backoff.follow_up = FollowUp::None;
                            } else {
                                if now >= backoff.next_relearn {
                                    if let Some(r) = backoff.recent.window_range(now) {
                                        backoff.range = Some(r);
                                    }
                                    backoff.next_relearn = now + FIXED_RESAMPLE;
                                }
                                backoff.follow_up = FollowUp::NominalJump;
                            }
                            backoff.reset_shift();
                            backoff.set_sample(cur);
                            backoff.next_resample = now + FIXED_RESAMPLE;
                            self.fixed_backoff = Some(backoff);
                            self.stretch_probe = None;
                            return false;
                        }
                        SampleVerdict::Ambiguous | SampleVerdict::Unavailable => {
                            backoff.set_sample(cur);
                            backoff.follow_up = FollowUp::Confirm;
                            backoff.reset_shift();
                            self.fixed_backoff = Some(backoff);
                            self.stretch_probe = None;
                            return false;
                        }
                    }
                }
                BackoffProbe::SustainedShift => match verdict {
                    SampleVerdict::Stretched => {
                        self.activate_vrr();
                        return true;
                    }
                    SampleVerdict::Nominal => {
                        if let Some(r) = backoff.recent.window_range(now) {
                            backoff.range = Some(r);
                        }
                        backoff.set_sample(cur);
                        backoff.next_resample = now + FIXED_RESAMPLE;
                        backoff.next_relearn = now + FIXED_RESAMPLE;
                        backoff.reset_shift();
                        backoff.follow_up = FollowUp::None;
                        self.fixed_backoff = Some(backoff);
                        self.stretch_probe = None;
                        return false;
                    }
                    SampleVerdict::Ambiguous | SampleVerdict::Unavailable => {
                        backoff.set_sample(cur);
                        backoff.follow_up = FollowUp::Confirm;
                        backoff.reset_shift();
                        self.fixed_backoff = Some(backoff);
                        self.stretch_probe = None;
                        return false;
                    }
                },
                BackoffProbe::Confirm => match verdict {
                    SampleVerdict::Stretched => {
                        self.activate_vrr();
                        return true;
                    }
                    SampleVerdict::Nominal => {
                        if current_waited.is_some_and(|w| backoff.in_band(w)) {
                            if now >= backoff.next_relearn
                                || now.saturating_duration_since(backoff.last_sample.at)
                                    >= FIXED_RESAMPLE / 2
                            {
                                if let Some(r) = backoff.recent.window_range(now) {
                                    backoff.range = Some(r);
                                }
                                backoff.next_relearn = now + FIXED_RESAMPLE;
                            }
                            backoff.set_sample(cur);
                            backoff.next_resample = now + FIXED_RESAMPLE;
                            backoff.reset_shift();
                            backoff.follow_up = FollowUp::None;
                            self.fixed_backoff = Some(backoff);
                            self.stretch_probe = None;
                            return false;
                        }
                        // Outside the prior band with nominal stats after an inconclusive probe:
                        // drop the stale band and count this interval toward confirming the new
                        // steady rate.
                        self.reset_fixed_confirm();
                        self.first_confirm_wait = current_waited.map(|w| (now, w));
                        self.fixed_confirm_streak = 1;
                        self.stretch_probe = Some(cur);
                        return false;
                    }
                    SampleVerdict::Ambiguous => {
                        backoff.set_sample(cur);
                        backoff.follow_up = FollowUp::Confirm;
                        backoff.reset_shift();
                        self.fixed_backoff = Some(backoff);
                        self.stretch_probe = None;
                        return false;
                    }
                    SampleVerdict::Unavailable => {
                        self.reset_fixed_confirm();
                        self.stretch_probe = Some(cur);
                        return false;
                    }
                },
            }
        }

        // Cross-frame confirmation against the previous stretched wake's swap/compositor sample.
        if let Some(prev) = self.stretch_probe {
            let wall_age = now.saturating_duration_since(prev.at);
            let verdict = measure_interval(
                prev,
                cur,
                now,
                CONFIRM_MAX_SPAN,
                confirm_max_qpc_span(wall_age),
                threshold,
                fixed_ceiling,
                qpc_freq,
            );
            match verdict {
                SampleVerdict::Stretched => {
                    self.activate_vrr();
                    return true;
                }
                SampleVerdict::Nominal => {
                    self.fixed_confirm_streak = self.fixed_confirm_streak.saturating_add(1);
                    if self.fixed_confirm_streak >= FIXED_CONFIRM_STREAK {
                        let first = self.first_confirm_wait.take().filter(|&(at, _)| {
                            now.saturating_duration_since(at) < FIXED_RESAMPLE / 2
                        });
                        self.fixed_backoff =
                            Some(FixedBackoffState::new(now, first, current_waited, cur));
                        self.reset_fixed_confirm();
                        self.stretch_probe = None;
                        return false;
                    }
                    if self.first_confirm_wait.is_none() {
                        self.first_confirm_wait = current_waited.map(|w| (now, w));
                    }
                }
                SampleVerdict::Ambiguous | SampleVerdict::Unavailable => {
                    self.reset_fixed_confirm();
                }
            }
        }

        self.stretch_probe = Some(cur);
        false
    }

    /// Whether an active VRR pacer has been idle long enough (`>= VRR_IDLE_RECHECK`) that the
    /// caller should sample per-target compositor statistics and call
    /// [`Self::finish_idle_recheck`] before starting a new burst.
    pub(crate) fn needs_idle_recheck(&self, now: Instant) -> bool {
        self.vrr_active
            && self
                .last_present_at
                .is_some_and(|t| now.saturating_duration_since(t) >= VRR_IDLE_RECHECK)
    }

    /// Updates `vrr_active` after an idle gap using fresh per-target compositor statistics.
    /// Clears `vrr_active` cleanly when the display ran at fixed nominal refresh while idle or
    /// when per-target compositor statistics are unavailable (so the next burst re-probes via
    /// window-specific swap-chain statistics rather than staying latched).
    pub(crate) fn finish_idle_recheck(
        &mut self,
        now: Instant,
        comp: Option<DetailedCounts>,
        qpc_freq: i64,
    ) {
        if !self.vrr_active {
            return;
        }
        let Some(period) = self.nominal_period else {
            self.clear_vrr();
            return;
        };
        if qpc_freq <= 0 {
            return;
        }
        let nominal_ticks = qpc_freq as f64 * period.as_secs_f64();
        let Some(now_comp) = comp else {
            self.clear_vrr();
            return;
        };
        if now_comp.vblank_duration > 0
            && (now_comp.vblank_duration as f64) > nominal_ticks * VRR_PERIOD_FACTOR
        {
            self.idle_snap = Some(now_comp);
            self.active_recheck_at = Some(now);
            self.active_snap = Some(now_comp);
            self.active_swap_snap = None;
            self.active_fixed_streak = 0;
            return;
        }
        if let Some(prev) = self.idle_snap
            && let Some(measured) =
                measured_ticks_from_comp(prev, now_comp, MIN_IDLE_REFRESHES, u32::MAX / 2)
        {
            if measured <= nominal_ticks * FIXED_PERIOD_FACTOR {
                self.clear_vrr();
            } else {
                self.idle_snap = Some(now_comp);
                self.active_recheck_at = Some(now);
                self.active_snap = Some(now_comp);
                self.active_swap_snap = None;
                self.active_fixed_streak = 0;
            }
        } else {
            // No prior idle snapshot to compare against: probe once via fixed-rate path so a
            // closed game never leaves VRR latched indefinitely.
            self.clear_vrr();
        }
    }

    /// Whether an actively throttling VRR pacer should sample per-target refresh statistics
    /// (falling back to swap-chain statistics when per-target compositor counts are unavailable)
    /// and call [`Self::finish_active_recheck`] to detect a mid-drag return to nominal refresh.
    pub(crate) fn needs_active_recheck(&self, now: Instant) -> bool {
        self.vrr_active
            && self.nominal_period.is_some()
            && self
                .active_recheck_at
                .is_none_or(|at| now.saturating_duration_since(at) >= VRR_ACTIVE_RECHECK)
    }

    /// Evaluates periodic refresh statistics during active VRR drag throttling, preferring
    /// compositor target statistics matched to this window's monitor and falling back to
    /// window-specific [`SwapSample`] statistics when per-target counts are unavailable. Clears
    /// VRR after [`ACTIVE_FIXED_STREAK`] consecutive windows of sustained nominal refresh so
    /// exiting a VRR game mid-drag never leaves the 137 Hz throttle stuck indefinitely.
    pub(crate) fn finish_active_recheck(
        &mut self,
        now: Instant,
        sample: Option<SwapSample>,
        comp: Option<DetailedCounts>,
        qpc_freq: i64,
    ) {
        if !self.vrr_active {
            return;
        }
        self.active_recheck_at = Some(now);
        let Some(period) = self.nominal_period else {
            self.clear_vrr();
            return;
        };
        if qpc_freq <= 0 {
            return;
        }
        let nominal_ticks = qpc_freq as f64 * period.as_secs_f64();
        // Require the measured refresh span to cover at least half of VRR_ACTIVE_RECHECK
        // so a brief burst of nominal refreshes followed by a long VRR stall cannot clear VRR.
        let min_span_ticks = (qpc_freq as f64 * (VRR_ACTIVE_RECHECK.as_secs_f64() * 0.5)) as u64;
        let measured = if let Some(now_comp) = comp {
            self.active_swap_snap = None;
            let long_vblank = now_comp.vblank_duration > 0
                && (now_comp.vblank_duration as f64) > nominal_ticks * VRR_PERIOD_FACTOR;
            self.active_snap
                .replace(now_comp)
                .filter(|_| !long_vblank)
                .and_then(|prev| {
                    measured_comp_interval(prev, now_comp, MIN_IDLE_REFRESHES, u32::MAX / 2)
                })
        } else {
            // Per-target compositor statistics unavailable for this window's monitor: fall back to
            // window-specific swap-chain frame statistics rather than sampling another display.
            self.active_snap = None;
            std::mem::replace(&mut self.active_swap_snap, sample)
                .zip(sample)
                .and_then(|(prev, now_swap)| {
                    measured_swap_interval(prev, now_swap, MIN_IDLE_REFRESHES, u32::MAX / 2)
                })
        };
        if !measured.is_some_and(|(ticks, span)| {
            span >= min_span_ticks && ticks <= nominal_ticks * FIXED_PERIOD_FACTOR
        }) {
            self.active_fixed_streak = 0;
            return;
        }
        self.active_fixed_streak = self.active_fixed_streak.saturating_add(1);
        if self.active_fixed_streak >= ACTIVE_FIXED_STREAK {
            self.clear_vrr();
        }
    }

    /// Captures a single compositor snapshot once an active VRR burst settles (mouse release,
    /// wheel settle, or animation end), never on every frame.
    pub(crate) fn note_burst_settled(&mut self, comp: Option<DetailedCounts>) {
        if self.vrr_active
            && let Some(comp) = comp
        {
            self.idle_snap = Some(comp);
        }
    }

    /// Minimum interval between `SyncInterval = 0` VRR input presents: at least
    /// [`MIN_VRR_DRAG_INTERVAL`] (7.3 ms, ~137 Hz cap on 240+ Hz displays) and at least the
    /// monitor's nominal refresh period (e.g. 16.67 ms at 60 Hz, 8.33 ms at 120 Hz).
    pub(crate) fn vrr_input_interval(&self) -> Option<Duration> {
        self.nominal_period.map(|p| p.max(MIN_VRR_DRAG_INTERVAL))
    }

    /// Whether an input-driven changed frame at `now` should present immediately
    /// (`SyncInterval = 0`) instead of waiting: requires confirmed VRR, a known nominal refresh
    /// period, and a known gap since the previous completed present of at least
    /// [`Self::vrr_input_interval`] (or within [`MIN_COOLDOWN_SLEEP`] of it).
    pub(crate) fn input_immediate_due(&self, now: Instant) -> bool {
        if !self.vrr_active {
            return false;
        }
        let (Some(interval), Some(last)) = (self.vrr_input_interval(), self.last_present_at) else {
            return false;
        };
        let elapsed = now.saturating_duration_since(last);
        elapsed.saturating_add(MIN_COOLDOWN_SLEEP) >= interval
    }

    /// Arms the lazy one-shot drag cooldown timer when a VRR drag move arrives inside
    /// [`Self::vrr_input_interval`]. No-op if already armed (so high-rate mouse streams incur
    /// zero extra timer syscalls while waiting). Returns the waitable timer handle if armed.
    pub(crate) fn arm_drag_cooldown(&mut self, now: Instant) -> Option<HANDLE> {
        if !self.vrr_active {
            return None;
        }
        if let Some(t) = &self.drag_timer
            && t.armed().is_some()
        {
            return Some(t.handle());
        }
        let interval = self.vrr_input_interval()?;
        let base = self.last_present_at.unwrap_or(now);
        let at = (base + interval).max(now + MIN_COOLDOWN_SLEEP);
        if self.drag_timer.is_none() {
            self.drag_timer = LatchTimer::new();
        }
        let t = self.drag_timer.as_mut()?;
        t.arm(at);
        t.armed().map(|_| t.handle())
    }

    /// Disarms the VRR drag cooldown timer if currently armed.
    pub(crate) fn disarm_cooldown(&mut self) {
        if let Some(t) = &mut self.drag_timer {
            t.disarm();
        }
    }

    /// Waitable handle of the drag cooldown timer while it is armed, else `None`.
    pub(crate) fn cooldown_handle(&self) -> Option<HANDLE> {
        self.drag_timer
            .as_ref()
            .filter(|t| t.armed().is_some())
            .map(LatchTimer::handle)
    }

    /// Whether the armed drag cooldown timer's deadline is reached (within
    /// [`late_latch::DUE_SLACK`]), for deadline-aware timeout fallbacks.
    pub(crate) fn cooldown_due(&self, now: Instant) -> bool {
        self.drag_timer
            .as_ref()
            .and_then(LatchTimer::armed)
            .is_some_and(|at| at <= now + late_latch::DUE_SLACK)
    }

    /// Armed deadline of the drag cooldown timer, if currently armed.
    #[cfg(test)]
    pub(crate) fn cooldown_deadline(&self) -> Option<Instant> {
        self.drag_timer.as_ref().and_then(LatchTimer::armed)
    }

    /// Marks the drag cooldown timer as having fired (its wait consumed the signal).
    pub(crate) fn take_cooldown(&mut self) {
        if let Some(t) = &mut self.drag_timer {
            t.fired();
        }
    }

    /// Records a completed present at `present_done` and disarms any pending drag cooldown timer.
    /// Idle gaps discard detection history without touching [`Self::probe_limiter`].
    pub(crate) fn note_present(&mut self, present_done: Instant) {
        if let Some(prev) = self.last_present_at
            && present_done.saturating_duration_since(prev) >= VRR_IDLE_RECHECK
        {
            self.clear_fixed_backoff();
        }
        self.disarm_cooldown();
        self.last_present_at = Some(present_done);
    }

    /// Locks the nominal period for deterministic unit tests regardless of host display rate.
    #[cfg(test)]
    pub(crate) fn set_nominal_for_test(&mut self, period: Option<Duration>) {
        self.nominal_checked = true;
        self.nominal_period = period;
        self.test_period_locked = true;
    }
}

/// Caps the measured QPC span trusted for a reserved nominal confirmation (`Confirm` or
/// pre-backoff) against wall-clock age `L`: `clamp(L + 8 ms, 150 ms, 180 ms)`.
fn confirm_max_qpc_span(wall_age: Duration) -> Duration {
    wall_age
        .saturating_add(CONFIRM_QPC_WALL_SLACK)
        .clamp(CONFIRM_QPC_MIN_SPAN, CONFIRM_MAX_SPAN)
}

/// Classifies a stretch-probe interval `(prev, cur)` against `threshold` and `fixed_ceiling`.
/// Stretched and ambiguous verdicts apply across the full `[1, MAX_RESAMPLE_REFRESHES]` span;
/// a `Nominal` verdict additionally requires wall-clock age `<= max_nominal_span` and measured
/// QPC span `<= max_qpc_span` so stale, dormant, or delayed baselines cannot dilute a fresh VRR
/// switch past the confirmation bound.
#[expect(
    clippy::too_many_arguments,
    reason = "wall time and QPC need separate age limits"
)]
fn measure_interval(
    prev: StretchProbe,
    cur: StretchProbe,
    now: Instant,
    max_nominal_span: Duration,
    max_qpc_span: Duration,
    threshold: f64,
    fixed_ceiling: f64,
    qpc_freq: i64,
) -> SampleVerdict {
    let swap_meas = prev
        .sample
        .zip(cur.sample)
        .and_then(|(a, b)| measured_swap_interval(a, b, 1, MAX_RESAMPLE_REFRESHES));
    let comp_meas = prev
        .comp
        .zip(cur.comp)
        .and_then(|(a, b)| measured_comp_interval(a, b, 1, MAX_RESAMPLE_REFRESHES));
    if swap_meas.is_some_and(|(ticks, _)| ticks > threshold)
        || comp_meas.is_some_and(|(ticks, _)| ticks > threshold)
    {
        return SampleVerdict::Stretched;
    }
    if swap_meas.is_some_and(|(ticks, _)| ticks > fixed_ceiling)
        || comp_meas.is_some_and(|(ticks, _)| ticks > fixed_ceiling)
    {
        return SampleVerdict::Ambiguous;
    }
    if swap_meas.is_none() && comp_meas.is_none() {
        return SampleVerdict::Unavailable;
    }
    let max_span_ticks = (qpc_freq as f64 * max_qpc_span.as_secs_f64()) as u64;
    let wall_ok = now.saturating_duration_since(prev.at) <= max_nominal_span;
    let swap_ok = swap_meas.is_none_or(|(_, dt)| dt <= max_span_ticks);
    let comp_ok = comp_meas.is_none_or(|(_, dt)| dt <= max_span_ticks);
    if wall_ok && swap_ok && comp_ok {
        SampleVerdict::Nominal
    } else {
        SampleVerdict::Unavailable
    }
}

/// Measured `(ticks_per_refresh, total_qpc_ticks)` from two swap-chain statistics samples within
/// `[min_refreshes, max_refreshes]`.
fn measured_swap_interval(
    prev: SwapSample,
    now: SwapSample,
    min_refreshes: u32,
    max_refreshes: u32,
) -> Option<(f64, u64)> {
    let dr = now
        .sync_refresh_count
        .checked_sub(prev.sync_refresh_count)?;
    if dr < min_refreshes || dr > max_refreshes || now.sync_qpc <= prev.sync_qpc {
        return None;
    }
    let dt = now.sync_qpc.checked_sub(prev.sync_qpc)? as u64;
    Some((dt as f64 / f64::from(dr), dt))
}

/// Measured `(ticks_per_refresh, total_qpc_ticks)` from two compositor target statistics snapshots.
fn measured_comp_interval(
    prev: DetailedCounts,
    now: DetailedCounts,
    min_refreshes: u32,
    max_refreshes: u32,
) -> Option<(f64, u64)> {
    let dr = now.refreshes.wrapping_sub(prev.refreshes);
    if dr < min_refreshes || dr > max_refreshes {
        return None;
    }
    let dt = now.presented_time.checked_sub(prev.presented_time)?;
    if dt == 0 {
        return None;
    }
    Some((dt as f64 / f64::from(dr), dt))
}

/// Measured QPC ticks per display refresh from two compositor target statistics snapshots.
fn measured_ticks_from_comp(
    prev: DetailedCounts,
    now: DetailedCounts,
    min_refreshes: u32,
    max_refreshes: u32,
) -> Option<f64> {
    measured_comp_interval(prev, now, min_refreshes, max_refreshes).map(|(ticks, _)| ticks)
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

    // A synthetic 240 Hz compositor. An 8 ms delay can cover two fixed refreshes
    // or a single stretched one, so each wake supplies its refresh count separately.
    struct Compositor {
        pacer: VrrPacer,
        now: Instant,
        refreshes: u32,
        ticks: u64,
        probes: u32,
    }

    impl Compositor {
        fn new(ticks: u64) -> Self {
            let mut pacer = VrrPacer::new();
            pacer.set_nominal_for_test(Some(P240));
            let now = Instant::now();
            pacer.note_present(now);
            Self {
                pacer,
                now,
                refreshes: 0,
                ticks,
                probes: 0,
            }
        }

        fn advance(&mut self, wait: Duration, refreshes: u32, ticks: u64) -> DetailedCounts {
            self.now += wait;
            self.refreshes = self.refreshes.wrapping_add(refreshes);
            self.ticks += ticks;
            let r = self.refreshes;
            comp(u64::from(r), r, P240_TICKS as u64, self.ticks)
        }

        // None means no statistics were requested. A probe returns whether it confirmed VRR.
        fn present(&mut self, sample: DetailedCounts) -> Option<bool> {
            let result = self.pacer.on_signal_wake(self.now).then(|| {
                self.probes += 1;
                self.pacer
                    .observe_stretch(self.now, None, Some(sample), FREQ)
            });
            self.pacer.note_present(self.now);
            result
        }

        fn wake(&mut self, wait: Duration, refreshes: u32, ticks: u64) -> Option<bool> {
            let sample = self.advance(wait, refreshes, ticks);
            self.present(sample)
        }

        fn fixed(&mut self, wait_us: u64, refreshes: u32) -> Option<bool> {
            self.wake(
                Duration::from_micros(wait_us),
                refreshes,
                u64::from(refreshes) * P240_TICKS as u64,
            )
        }

        #[track_caller]
        fn confirmed(ticks: u64, waits_us: [u64; 3], name: &str) -> Self {
            let mut display = Self::new(ticks);
            for (i, wait_us) in waits_us.into_iter().enumerate() {
                assert_eq!(
                    display.fixed(wait_us, 2),
                    Some(false),
                    "{name}: confirmation wake {i} ({wait_us} us) must probe and stay fixed-rate"
                );
            }
            assert_eq!(display.probes, 3, "{name}: expected 3 confirm probes");
            display
        }

        // One refresh per wake at 10 MHz QPC. Report the first confirmation, counting from 1.
        fn switch_to_vrr(
            &mut self,
            waits_us: impl IntoIterator<Item = u64>,
        ) -> Option<(u32, Duration)> {
            let start = self.now;
            for (index, us) in waits_us.into_iter().enumerate() {
                if self.wake(Duration::from_micros(us), 1, us * 10) == Some(true) {
                    return Some((index as u32 + 1, self.now.saturating_duration_since(start)));
                }
            }
            None
        }
    }

    #[test]
    fn stretched_vrr_gates_immediate_presents_to_known_gaps_and_clears_on_fixed_idle() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let t0 = Instant::now();
        p.note_present(t0);

        // Two consecutive 11.3 ms stretched waits with matching SwapSample refresh intervals.
        let t1 = t0 + Duration::from_micros(11_300);
        assert!(p.on_signal_wake(t1));
        assert!(!p.observe_stretch(
            t1,
            Some(swap(1, 50, 5_000_000)),
            Some(comp(50, 50, P240_TICKS as u64, 5_000_000)),
            FREQ,
        ));
        p.note_present(t1);

        let t2 = t1 + Duration::from_micros(11_300);
        assert!(p.on_signal_wake(t2));
        assert!(p.observe_stretch(
            t2,
            Some(swap(2, 51, 5_000_000 + 113_000)),
            Some(comp(51, 51, P240_TICKS as u64, 5_000_000 + 113_000)),
            FREQ,
        ));
        assert!(p.is_vrr_active());
        p.note_present(t2);

        // Fast drag input inside 7.3 ms (< MIN_VRR_DRAG_INTERVAL) coalesces on the lazy
        // cooldown timer rather than interleaving sync_interval=1; 125 Hz (8 ms) presents directly.
        assert!(!p.input_immediate_due(t2 + Duration::from_millis(2)));
        assert!(!p.input_immediate_due(t2 + P240));
        assert!(!p.input_immediate_due(t2 + Duration::from_millis(6)));
        assert!(p.cooldown_handle().is_none());
        let h = p.arm_drag_cooldown(t2 + Duration::from_millis(4));
        assert!(h.is_some());
        assert_eq!(p.cooldown_handle(), h);
        assert!(p.input_immediate_due(t2 + Duration::from_millis(8)));
        p.disarm_cooldown();
        assert!(p.cooldown_handle().is_none());

        // Settle snapshot at 60 Hz idle -> stays VRR after 200 ms idle.
        p.note_burst_settled(Some(comp(60, 60, P240_TICKS as u64, 6_000_000)));
        let after_idle = t2 + Duration::from_millis(200);
        assert!(p.needs_idle_recheck(after_idle));
        p.finish_idle_recheck(
            after_idle,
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
            after_idle + Duration::from_millis(200),
            Some(comp(
                120,
                120,
                P240_TICKS as u64,
                6_000_000 + 12 * P60_TICKS as u64 + 48 * P240_TICKS as u64,
            )),
            FREQ,
        );
        assert!(!p.is_vrr_active(), "returned to fixed 240 Hz");
        assert!(!p.input_immediate_due(after_idle + Duration::from_millis(20)));
    }

    #[test]
    fn active_recheck_clears_vrr_mid_drag_after_sustained_nominal_refresh_and_rejects_transients() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let t0 = Instant::now();
        assert!(p.observe_stretch(
            t0,
            None,
            Some(comp(1, 1, P60_TICKS as u64, 1_000_000)),
            FREQ
        ));
        p.note_present(t0);

        // First active recheck seeds the baseline immediately.
        assert!(p.needs_active_recheck(t0));
        let mut pt = 10_000_000u64;
        let mut r = 100u32;
        p.finish_active_recheck(
            t0,
            None,
            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
            FREQ,
        );
        assert!(p.is_vrr_active());
        assert!(!p.needs_active_recheck(t0 + Duration::from_millis(200)));

        // Continuous presents every 8 ms never hit the 150 ms idle threshold.
        let t1 = t0 + VRR_ACTIVE_RECHECK;
        p.note_present(t1 - Duration::from_millis(8));
        assert!(!p.needs_idle_recheck(t1));
        assert!(p.needs_active_recheck(t1));

        // Window 1: sparse burst (4 refreshes in 16.7 ms across a 250 ms wait) must be rejected.
        r += 4;
        pt += 4 * P240_TICKS as u64;
        p.finish_active_recheck(
            t1,
            None,
            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
            FREQ,
        );
        assert!(
            p.is_vrr_active(),
            "sparse compositor span must not clear VRR"
        );

        // Window 2: single 250 ms nominal window builds streak = 1, still VRR.
        let t2 = t1 + VRR_ACTIVE_RECHECK;
        r += 60;
        pt += 60 * P240_TICKS as u64;
        p.finish_active_recheck(
            t2,
            None,
            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
            FREQ,
        );
        assert!(
            p.is_vrr_active(),
            "single nominal window must not clear VRR yet"
        );

        // Window 3: VRR resumes (60 Hz) -> resets streak to 0.
        let t3 = t2 + VRR_ACTIVE_RECHECK;
        r += 15;
        pt += 15 * P60_TICKS as u64;
        p.finish_active_recheck(
            t3,
            None,
            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
            FREQ,
        );
        assert!(p.is_vrr_active(), "return to 60 Hz resets nominal streak");

        // Window 4 + 5: two consecutive 250 ms sustained 240 Hz windows -> clears VRR & disarms cooldown.
        let _ = p.arm_drag_cooldown(t3 + Duration::from_millis(2));
        assert!(p.cooldown_handle().is_some());
        let t4 = t3 + VRR_ACTIVE_RECHECK;
        r += 60;
        pt += 60 * P240_TICKS as u64;
        p.finish_active_recheck(
            t4,
            None,
            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
            FREQ,
        );
        assert!(p.is_vrr_active(), "1st sustained nominal window");

        let t5 = t4 + VRR_ACTIVE_RECHECK;
        r += 60;
        pt += 60 * P240_TICKS as u64;
        p.finish_active_recheck(
            t5,
            None,
            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
            FREQ,
        );
        assert!(
            !p.is_vrr_active(),
            "2nd sustained nominal window clears VRR mid-drag"
        );
        assert!(
            p.cooldown_handle().is_none(),
            "clearing VRR disarms active cooldown"
        );
    }

    /// VRR must follow the editor's monitor regardless of target order. If its
    /// compositor statistics are missing, window swap samples must keep VRR active
    /// while stretched and clear it after two sustained 240 Hz windows.
    #[test]
    fn multi_monitor_reversed_targets_and_unavailable_target_swap_fallback() {
        use crate::compositor_stats::detailed_counts_from_targets;
        use windows::Win32::Foundation::LUID;
        use windows::Win32::Graphics::DirectComposition::{
            COMPOSITION_STATS, COMPOSITION_TARGET_ID, COMPOSITION_TARGET_STATS,
        };

        let key_fixed = DisplayTargetKey {
            adapter_low: 0x2001,
            adapter_high: 0,
            vid_pn_source_id: 0,
            vid_pn_target_id: 100,
        };
        let key_vrr = DisplayTargetKey {
            adapter_low: 0x2001,
            adapter_high: 0,
            vid_pn_source_id: 1,
            vid_pn_target_id: 200,
        };
        let mk_id = |src: u32, tgt: u32, uid: u32| COMPOSITION_TARGET_ID {
            displayAdapterLuid: LUID {
                LowPart: 0x2001,
                HighPart: 0,
            },
            renderAdapterLuid: LUID {
                LowPart: 0x2001,
                HighPart: 0,
            },
            vidPnSourceId: src,
            vidPnTargetId: tgt,
            uniqueId: uid,
        };
        let t_fixed = mk_id(0, 100, 1);
        let t_vrr = mk_id(1, 200, 2);
        let p88_ticks = 113_636u64;

        // Part 1: both targets present in forward [T1, T2] and reversed [T2, T1] order.
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let mut now = Instant::now();
        p.note_present(now);

        let mut r_fixed = 100u32;
        let mut pt_fixed = 10_000_000u64;
        let mut r_vrr = 100u32;
        let mut pt_vrr = 10_000_000u64;
        let mut s_ref = 100u32;
        let mut s_qpc = 10_000_000i64;

        let read_for = |r_f: u32, pt_f: u64, r_v: u32, pt_v: u64| {
            move |id: &COMPOSITION_TARGET_ID| {
                let (r, pt) = if id.vidPnTargetId == 100 {
                    (r_f, pt_f)
                } else {
                    (r_v, pt_v)
                };
                Some(COMPOSITION_TARGET_STATS {
                    vblankDuration: P240_TICKS as u64,
                    presentedStats: COMPOSITION_STATS {
                        presentCount: r,
                        refreshCount: r,
                        virtualRefreshCount: r,
                        time: pt,
                    },
                    ..Default::default()
                })
            }
        };

        // Two stretched wakes on Target 2 confirm VRR while Target 1 runs at fixed 240 Hz.
        for (i, ids) in [[t_fixed, t_vrr], [t_vrr, t_fixed]].into_iter().enumerate() {
            now += Duration::from_micros(11_400);
            r_fixed += 3;
            pt_fixed += 3 * P240_TICKS as u64;
            r_vrr += 1;
            pt_vrr += p88_ticks;
            s_ref += 1;
            s_qpc += p88_ticks as i64;
            assert!(p.on_signal_wake(now));
            let comp = detailed_counts_from_targets(
                u64::from(r_vrr),
                &ids,
                key_vrr,
                read_for(r_fixed, pt_fixed, r_vrr, pt_vrr),
            );
            let confirmed =
                p.observe_stretch(now, Some(swap(i as u32 + 1, s_ref, s_qpc)), comp, FREQ);
            assert_eq!(confirmed, i == 1);
            p.note_present(now);
        }
        assert!(p.is_vrr_active());

        // Four consecutive 250 ms active rechecks alternating forward and reversed target order:
        // Target 1 advances at fixed 240 Hz (60 refreshes/250 ms), Target 2 stays at 88 Hz (22
        // refreshes/250 ms). Target-matched counts must keep VRR active throughout.
        for step in 0..4u32 {
            now += VRR_ACTIVE_RECHECK;
            r_fixed += 60;
            pt_fixed += 60 * P240_TICKS as u64;
            r_vrr += 22;
            pt_vrr += 22 * p88_ticks;
            let ids = if step % 2 == 0 {
                [t_fixed, t_vrr]
            } else {
                [t_vrr, t_fixed]
            };
            let comp = detailed_counts_from_targets(
                u64::from(r_vrr),
                &ids,
                key_vrr,
                read_for(r_fixed, pt_fixed, r_vrr, pt_vrr),
            );
            let comp_fixed = detailed_counts_from_targets(
                u64::from(r_fixed),
                &ids,
                key_fixed,
                read_for(r_fixed, pt_fixed, r_vrr, pt_vrr),
            );
            assert_eq!(comp_fixed.map(|c| c.refreshes), Some(r_fixed));
            assert_eq!(comp.map(|c| c.refreshes), Some(r_vrr));
            p.finish_active_recheck(now, None, comp, FREQ);
            assert!(
                p.is_vrr_active(),
                "fixed Target 1 must never clear VRR on stretched Target 2 (step {step})"
            );
        }

        // Part 2: Target 2 is missing from DComposition targets (`[t_fixed]` only -> `comp = None`).
        // Active recheck falls back to window-specific SwapSample: stays VRR while stretched,
        // rejects sparse span and single nominal window, then clears after two 240 Hz windows.
        let missing_comp = detailed_counts_from_targets(
            u64::from(r_fixed),
            &[t_fixed],
            key_vrr,
            read_for(r_fixed, pt_fixed, r_vrr, pt_vrr),
        );
        assert!(
            missing_comp.is_none(),
            "missing target must yield None, not T1"
        );

        // Seed swap baseline + 2 stretched 88 Hz swap windows -> must stay VRR.
        let mut p2 = VrrPacer::new();
        p2.set_nominal_for_test(Some(P240));
        let mut t = Instant::now();
        p2.note_present(t);
        t += Duration::from_micros(11_400);
        assert!(p2.on_signal_wake(t));
        assert!(!p2.observe_stretch(t, Some(swap(1, 100, 10_000_000)), None, FREQ));
        p2.note_present(t);
        t += Duration::from_micros(11_400);
        assert!(p2.on_signal_wake(t));
        assert!(p2.observe_stretch(
            t,
            Some(swap(2, 101, 10_000_000 + p88_ticks as i64)),
            None,
            FREQ,
        ));
        assert!(p2.is_vrr_active());

        let mut sr = 101u32;
        let mut sq = 10_000_000i64 + p88_ticks as i64;
        // Seed active swap snapshot.
        p2.finish_active_recheck(t, Some(swap(3, sr, sq)), None, FREQ);
        // Stretched 88 Hz window -> stays VRR.
        t += VRR_ACTIVE_RECHECK;
        sr += 22;
        sq += 22 * p88_ticks as i64;
        p2.finish_active_recheck(t, Some(swap(25, sr, sq)), None, FREQ);
        assert!(p2.is_vrr_active(), "stretched SwapSample keeps VRR active");

        // Sparse 240 Hz burst (4 refreshes in 16.7 ms) -> rejected.
        t += VRR_ACTIVE_RECHECK;
        sr += 4;
        sq += 4 * P240_TICKS;
        p2.finish_active_recheck(t, Some(swap(29, sr, sq)), None, FREQ);
        assert!(
            p2.is_vrr_active(),
            "sparse SwapSample span must not clear VRR"
        );

        // Single sustained 240 Hz window -> streak = 1, still VRR.
        t += VRR_ACTIVE_RECHECK;
        sr += 60;
        sq += 60 * P240_TICKS;
        p2.finish_active_recheck(t, Some(swap(89, sr, sq)), None, FREQ);
        assert!(
            p2.is_vrr_active(),
            "single 240 Hz SwapSample window keeps VRR"
        );

        // Second consecutive sustained 240 Hz window -> clears VRR cleanly without comp stats.
        t += VRR_ACTIVE_RECHECK;
        sr += 60;
        sq += 60 * P240_TICKS;
        p2.finish_active_recheck(t, Some(swap(149, sr, sq)), None, FREQ);
        assert!(
            !p2.is_vrr_active(),
            "two consecutive 240 Hz SwapSample windows must clear VRR when per-target comp stats are unavailable"
        );
    }

    #[test]
    fn fixed_rate_backoff_ignores_spikes_but_detects_a_sustained_switch() {
        for (name, wakes, spike) in [("steady", 117, false), ("one spike", 100, true)] {
            let mut display = Compositor::confirmed(1_000_000, [8_000; 3], name);
            for i in 0..wakes {
                let wait = if spike && i == 10 { 9500 } else { 8000 };
                assert_ne!(display.fixed(wait, 2), Some(true), "{name}: wake {i}");
            }
            assert!(!display.pacer.is_vrr_active(), "{name}");
            assert!(display.probes <= 6, "{name}: {} probes", display.probes);
        }
        let mut display = Compositor::confirmed(1_000_000, [8_000; 3], "8 to 11 ms");
        let (wake, elapsed) = display.switch_to_vrr([11_000; 150]).unwrap();
        assert!(
            wake <= 2 && elapsed <= Duration::from_millis(30),
            "{wake} {elapsed:?}"
        );
        assert!(display.probes <= 5);
        assert!(display.pacer.is_vrr_active());

        let mut fast = Compositor::new(1_000_000);
        for _ in 0..120 {
            assert_eq!(fast.fixed(4167, 1), None);
        }
        assert!(!fast.pacer.is_vrr_active());
        assert!(fast.pacer.fixed_backoff.is_none());
        assert!(fast.pacer.probe_limiter.is_none());

        // The first sample of each new burst still describes the previous one.
        let mut p_stale = VrrPacer::new();
        p_stale.set_nominal_for_test(Some(P240));
        let t_stale0 = Instant::now();
        let mut t_stale = t_stale0;
        p_stale.note_present(t_stale);
        let mut stale_reqs = 0u32;
        let mut prev_snap: Option<DetailedCounts> = None;
        for idx in 0..99u32 {
            let group = idx / 3;
            let wait_ms = if group.is_multiple_of(2) { 8 } else { 11 };
            t_stale += Duration::from_millis(wait_ms);
            let elapsed_ticks = t_stale.saturating_duration_since(t_stale0).as_micros() as u64 * 10;
            let fresh_r = (elapsed_ticks / P240_TICKS as u64) as u32;
            let fresh_snap = comp(
                u64::from(fresh_r),
                fresh_r,
                P240_TICKS as u64,
                1_000_000 + u64::from(fresh_r) * P240_TICKS as u64,
            );
            if p_stale.on_signal_wake(t_stale) {
                stale_reqs += 1;
                let snap = if idx >= 3 && idx.is_multiple_of(3) {
                    prev_snap.unwrap_or(fresh_snap)
                } else {
                    fresh_snap
                };
                prev_snap = Some(snap);
                assert!(
                    !p_stale.observe_stretch(t_stale, None, Some(snap), FREQ),
                    "stale-group fixed-rate wake {idx} must not activate VRR"
                );
            }
            p_stale.note_present(t_stale);
        }
        assert!(!p_stale.is_vrr_active());
        assert!(
            stale_reqs <= PROBE_MAX_PER_SEC,
            "stale samples sent {stale_reqs} probes in 936 ms"
        );
    }
}
