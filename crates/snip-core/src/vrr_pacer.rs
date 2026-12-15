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
    /// Set whenever a fast nominal-rate wake (`<= STRETCH_WAIT_FACTOR * nominal`) occurs after
    /// `last_sample`, marking `[last_sample, cur]` as crossing a fast-wake interruption so a
    /// prior VRR burst cannot falsely trigger VRR after the display has returned to fixed rate.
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

/// Snapshot captured once when an active VRR interaction settles, used on the next interaction
/// after [`VRR_IDLE_RECHECK`] to tell whether the display returned to fixed rate while idle.
#[derive(Debug, Clone, Copy)]
struct IdleSnap {
    comp: DetailedCounts,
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
    idle_snap: Option<IdleSnap>,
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
            target_key: None,
            nominal_checked: false,
            nominal_period: None,
            last_present_at: None,
            stretch_probe: None,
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

    /// Cached nominal refresh period, if known.
    #[cfg(test)]
    pub(crate) fn nominal_period(&self) -> Option<Duration> {
        self.nominal_period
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
            self.reset_fixed_confirm();
            self.stretch_probe = None;
            if let Some(backoff) = self.fixed_backoff.as_mut() {
                backoff.pending_probe = None;
                backoff.reset_shift();
                backoff.follow_up = FollowUp::None;
                backoff.sample_interrupted = true;
            }
            return false;
        }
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
        let cur = StretchProbe {
            at: now,
            sample,
            comp,
        };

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
            self.idle_snap = Some(IdleSnap { comp: now_comp });
            self.active_recheck_at = Some(now);
            self.active_snap = Some(now_comp);
            self.active_swap_snap = None;
            self.active_fixed_streak = 0;
            return;
        }
        if let Some(prev) = self.idle_snap
            && let Some(measured) =
                measured_ticks_from_comp(prev.comp, now_comp, MIN_IDLE_REFRESHES, u32::MAX / 2)
        {
            if measured <= nominal_ticks * FIXED_PERIOD_FACTOR {
                self.clear_vrr();
            } else {
                self.idle_snap = Some(IdleSnap { comp: now_comp });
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
        if let Some(now_comp) = comp {
            self.active_swap_snap = None;
            if now_comp.vblank_duration > 0
                && (now_comp.vblank_duration as f64) > nominal_ticks * VRR_PERIOD_FACTOR
            {
                self.active_snap = Some(now_comp);
                self.active_fixed_streak = 0;
                return;
            }
            let Some(prev) = self.active_snap.replace(now_comp) else {
                self.active_fixed_streak = 0;
                return;
            };
            let span_ok = now_comp
                .presented_time
                .checked_sub(prev.presented_time)
                .is_some_and(|dt| dt >= min_span_ticks);
            let is_fixed = span_ok
                && measured_ticks_from_comp(prev, now_comp, MIN_IDLE_REFRESHES, u32::MAX / 2)
                    .is_some_and(|measured| measured <= nominal_ticks * FIXED_PERIOD_FACTOR);
            if is_fixed {
                self.active_fixed_streak = self.active_fixed_streak.saturating_add(1);
                if self.active_fixed_streak >= ACTIVE_FIXED_STREAK {
                    self.clear_vrr();
                }
            } else {
                self.active_fixed_streak = 0;
            }
            return;
        }
        // Per-target compositor statistics unavailable for this window's monitor: fall back to
        // window-specific swap-chain frame statistics rather than sampling another display.
        self.active_snap = None;
        let Some(now_swap) = sample else {
            self.active_swap_snap = None;
            self.active_fixed_streak = 0;
            return;
        };
        let Some(prev) = self.active_swap_snap.replace(now_swap) else {
            self.active_fixed_streak = 0;
            return;
        };
        let span_ok = now_swap
            .sync_qpc
            .checked_sub(prev.sync_qpc)
            .is_some_and(|dt| dt >= min_span_ticks as i64);
        let is_fixed = span_ok
            && measured_ticks_from_swap_range(prev, now_swap, MIN_IDLE_REFRESHES, u32::MAX / 2)
                .is_some_and(|measured| measured <= nominal_ticks * FIXED_PERIOD_FACTOR);
        if is_fixed {
            self.active_fixed_streak = self.active_fixed_streak.saturating_add(1);
            if self.active_fixed_streak >= ACTIVE_FIXED_STREAK {
                self.clear_vrr();
            }
        } else {
            self.active_fixed_streak = 0;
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
#[allow(clippy::too_many_arguments)]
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
    let dt = (now.sync_qpc - prev.sync_qpc) as u64;
    Some((dt as f64 / f64::from(dr), dt))
}

/// Measured QPC ticks per display refresh from two swap-chain statistics samples within
/// `[min_refreshes, max_refreshes]`.
fn measured_ticks_from_swap_range(
    prev: SwapSample,
    now: SwapSample,
    min_refreshes: u32,
    max_refreshes: u32,
) -> Option<f64> {
    measured_swap_interval(prev, now, min_refreshes, max_refreshes).map(|(ticks, _)| ticks)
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

    #[test]
    fn fixed_rate_desktop_never_activates_vrr_or_allows_immediate_presents() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        assert_eq!(p.nominal_period(), Some(P240));
        let t0 = Instant::now();
        p.note_present(t0);
        // Steady 240 Hz wakes: on_signal_wake never asks to sample statistics.
        for i in 1..=20u64 {
            let wake = t0 + Duration::from_micros(i * 4_167);
            assert!(!p.on_signal_wake(wake), "frame {i} should stay fixed-rate");
            assert!(!p.input_immediate_due(wake + Duration::from_millis(20)));
            p.note_present(wake);
        }
        assert!(!p.is_vrr_active());

        // Even an isolated 12 ms CPU stall on a fixed 240 Hz monitor is rejected by Stage 2.
        let base = t0 + Duration::from_millis(100);
        p.note_present(base);
        let stalled = base + Duration::from_millis(12);
        assert!(p.on_signal_wake(stalled));
        assert!(!p.observe_stretch(
            stalled,
            Some(swap(10, 100, 1_000_000)),
            Some(comp(100, 100, P240_TICKS as u64, 1_000_000)),
            FREQ,
        ));
        // Second stall, still 240 Hz actual display refreshes -> still rejected.
        let base2 = stalled + Duration::from_millis(1);
        p.note_present(base2);
        let stalled2 = base2 + Duration::from_millis(12);
        assert!(p.on_signal_wake(stalled2));
        assert!(!p.observe_stretch(
            stalled2,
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
    }

    #[test]
    fn stretched_vrr_gates_immediate_presents_to_known_gaps_and_clears_on_fixed_idle() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        assert_eq!(p.nominal_period(), Some(P240));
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
    fn immediate_present_requires_known_period_and_known_prior_present() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let now = Instant::now();
        assert!(p.observe_stretch(
            now,
            None,
            Some(comp(1, 1, P60_TICKS as u64, 1_000_000)),
            FREQ
        ));
        // No prior present recorded yet -> must stay vblank-paced.
        assert!(!p.input_immediate_due(now + Duration::from_millis(20)));

        let mut unknown = VrrPacer::new();
        unknown.set_nominal_for_test(None);
        unknown.note_present(now);
        assert!(!unknown.input_immediate_due(now + Duration::from_millis(20)));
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

    /// Failing-first test: without calling any per-demand clock read (`note_demand_lazy`),
    /// steady 240 Hz frames and post-idle wakes (`>= VRR_IDLE_RECHECK`) must never request
    /// display statistics, and once fixed 240 Hz is confirmed on a slower stream (e.g. 125 Hz
    /// mouse moves), subsequent wakes back off instead of polling statistics every frame.
    #[test]
    fn fixed_rate_desktop_idle_gaps_and_slow_streams_avoid_redundant_stretch_probes() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let t0 = Instant::now();
        p.note_present(t0);

        // 1. Steady 240 Hz frames without any `note_demand` call never ask for stretch stats.
        for i in 1..=10u64 {
            let wake = t0 + Duration::from_micros(i * 4_167);
            assert!(
                !p.on_signal_wake(wake),
                "steady 240 Hz frame {i} must not probe"
            );
            p.note_present(wake);
        }

        // 2. A 500 ms idle pause followed by a signal wake is an idle gap, not a VRR stretch.
        let after_idle = t0 + Duration::from_millis(600);
        assert!(
            !p.on_signal_wake(after_idle),
            "post-idle wake (>= VRR_IDLE_RECHECK) must not trigger a stretch probe"
        );
        p.note_present(after_idle);

        // 3. A 125 Hz drag (8 ms gaps) on a fixed 240 Hz desktop confirms fixed 240 Hz across
        //    two consecutive nominal intervals (three wakes), then backs off instead of polling
        //    stats on every 8 ms move.
        let w1 = after_idle + Duration::from_millis(8);
        assert!(p.on_signal_wake(w1));
        assert!(!p.observe_stretch(
            w1,
            Some(swap(10, 100, 1_000_000)),
            Some(comp(100, 100, P240_TICKS as u64, 1_000_000)),
            FREQ,
        ));
        p.note_present(w1);

        let w2 = w1 + Duration::from_millis(8);
        assert!(p.on_signal_wake(w2));
        assert!(!p.observe_stretch(
            w2,
            Some(swap(12, 102, 1_000_000 + 2 * P240_TICKS)),
            Some(comp(
                102,
                102,
                P240_TICKS as u64,
                1_000_000 + 2 * P240_TICKS as u64,
            )),
            FREQ,
        ));
        p.note_present(w2);

        let w3 = w2 + Duration::from_millis(8);
        assert!(p.on_signal_wake(w3));
        assert!(!p.observe_stretch(
            w3,
            Some(swap(14, 104, 1_000_000 + 4 * P240_TICKS)),
            Some(comp(
                104,
                104,
                P240_TICKS as u64,
                1_000_000 + 4 * P240_TICKS as u64,
            )),
            FREQ,
        ));
        p.note_present(w3);

        // Next 8 ms wakes on the confirmed fixed 240 Hz desktop must skip probing.
        for k in 1..=10u64 {
            let wk = w3 + Duration::from_millis(k * 8);
            assert!(
                !p.on_signal_wake(wk),
                "confirmed fixed 240 Hz desktop must back off stretch probing on 125 Hz move {k}"
            );
            p.note_present(wk);
        }

        // Clearing backoff (e.g. WM_ACTIVATE after switching to a VRR game) re-enables probing immediately.
        p.clear_fixed_backoff();
        let after_activate = w3 + Duration::from_millis(88);
        assert!(
            p.on_signal_wake(after_activate),
            "clear_fixed_backoff must allow immediate probing after activation"
        );
    }

    /// Failing-first test: a single 1-refresh nominal jitter sample at the start of a VRR drag
    /// (observed in live Deadlock Esc Run 3 frames 5->6) must not engage `FIXED_PROBE_BACKOFF`
    /// and suppress VRR detection for the rest of the stroke.
    #[test]
    fn single_nominal_jitter_frame_does_not_lock_out_vrr_detection() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let t0 = Instant::now();
        p.note_present(t0);

        // Frame 5: stretched wake, baseline comp sample.
        let t1 = t0 + Duration::from_micros(11_260);
        assert!(p.on_signal_wake(t1));
        assert!(!p.observe_stretch(
            t1,
            None,
            Some(comp(100, 100, P240_TICKS as u64, 5_000_000)),
            FREQ,
        ));
        p.note_present(t1);

        // Frame 6: stretched wake, single-refresh 4.17 ms DWM jitter sample -> must NOT engage
        // fixed-rate backoff from a single observation.
        let t2 = t1 + Duration::from_micros(11_180);
        assert!(p.on_signal_wake(t2));
        assert!(!p.observe_stretch(
            t2,
            None,
            Some(comp(
                101,
                101,
                P240_TICKS as u64,
                5_000_000 + P240_TICKS as u64
            )),
            FREQ,
        ));
        p.note_present(t2);

        // Frame 7: next 10.9 ms VRR wake must still be probed and immediately confirm VRR!
        let t3 = t2 + Duration::from_micros(10_900);
        assert!(
            p.on_signal_wake(t3),
            "single nominal jitter frame must not engage fixed-rate backoff"
        );
        assert!(
            p.observe_stretch(
                t3,
                None,
                Some(comp(
                    102,
                    102,
                    P240_TICKS as u64,
                    5_000_000 + P240_TICKS as u64 + 109_000
                )),
                FREQ,
            ),
            "VRR must confirm on the immediately following stretched refresh"
        );
        assert!(p.is_vrr_active());
    }

    /// Failing-first test (Astra switch repro): after confirming fixed 240 Hz on three 8 ms
    /// wakes, a background game begins stretching refresh to 11 ms without activation, monitor,
    /// or mode changes — and without clearing backoff by hand. The material change in wake
    /// spacing must break fixed-rate backoff immediately rather than losing ~90 wakes (1 s),
    /// and an idle boundary inside the backoff window must also reset backoff before the idle
    /// guard.
    #[test]
    fn fixed_rate_backoff_breaks_on_spacing_change_and_resets_across_idle() {
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let t0 = Instant::now();
        p.note_present(t0);

        // Seed and confirm fixed 240 Hz across three 8 ms wakes (refreshes 2, 4, 6; 83,334 ticks
        // apart at 10 MHz -> 41,667 ticks/refresh = 240 Hz).
        let mut now = t0;
        let mut r = 0u32;
        let mut pt = 1_000_000u64;
        for _ in 0..3 {
            now += Duration::from_millis(8);
            r += 2;
            pt += 83_334;
            assert!(p.on_signal_wake(now));
            assert!(!p.observe_stretch(
                now,
                None,
                Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                FREQ,
            ));
            p.note_present(now);
        }

        // Steady 8 ms wakes inside the 1 s backoff still skip probing (jitter-free fixed desktop).
        for k in 1..=5u32 {
            now += Duration::from_millis(8);
            assert!(
                !p.on_signal_wake(now),
                "steady 8 ms fixed-rate wake {k} must stay backed off"
            );
            p.note_present(now);
        }

        // Background game starts stretching refresh to 11 ms without activation, monitor, or mode
        // changes, and without manually calling `clear_fixed_backoff`.
        let mut confirmed_at_wake = None;
        for wake_idx in 1..=90u32 {
            now += Duration::from_millis(11);
            r += 1;
            pt += 110_000;
            if p.on_signal_wake(now)
                && p.observe_stretch(
                    now,
                    None,
                    Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                    FREQ,
                )
            {
                confirmed_at_wake = Some(wake_idx);
                p.note_present(now);
                break;
            }
            p.note_present(now);
        }
        assert_eq!(
            confirmed_at_wake,
            Some(2),
            "material shift from 8 ms to 11 ms wakes must break backoff on wake 1 and confirm VRR on wake 2; got {confirmed_at_wake:?}"
        );
        assert!(p.is_vrr_active());

        // Part 2: an idle boundary (>= VRR_IDLE_RECHECK) inside the 1 s backoff window must reset
        // backoff BEFORE the idle guard returns false, so subsequent same-spacing 8 ms wakes probe
        // fresh instead of staying suppressed for the rest of the second.
        let mut p_idle = VrrPacer::new();
        p_idle.set_nominal_for_test(Some(P240));
        let mut t = Instant::now();
        p_idle.note_present(t);
        let mut ri = 0u32;
        let mut pti = 2_000_000u64;
        for _ in 0..3 {
            t += Duration::from_millis(8);
            ri += 2;
            pti += 83_334;
            assert!(p_idle.on_signal_wake(t));
            assert!(!p_idle.observe_stretch(
                t,
                None,
                Some(comp(u64::from(ri), ri, P240_TICKS as u64, pti)),
                FREQ,
            ));
            p_idle.note_present(t);
        }
        // Still inside backoff before idle.
        t += Duration::from_millis(8);
        assert!(!p_idle.on_signal_wake(t));
        p_idle.note_present(t);

        // Idle gap of 200 ms (< 1 s backoff, >= 150 ms VRR_IDLE_RECHECK): idle guard returns
        // false on the post-idle wake itself, while resetting backoff so the next 8 ms wake probes.
        t += Duration::from_millis(200);
        assert!(
            !p_idle.on_signal_wake(t),
            "idle guard must still skip probing on the post-idle wake itself"
        );
        p_idle.note_present(t);
        t += Duration::from_millis(8);
        assert!(
            p_idle.on_signal_wake(t),
            "idle boundary inside backoff must reset backoff for subsequent wakes"
        );

        // Part 3: an idle gap where the first post-idle frame presents synchronously via
        // `note_present` (bypassing `on_signal_wake`) must also clear backoff.
        let mut p_sync = VrrPacer::new();
        p_sync.set_nominal_for_test(Some(P240));
        let mut ts = Instant::now();
        p_sync.note_present(ts);
        let mut rs = 0u32;
        let mut pts = 3_000_000u64;
        for _ in 0..3 {
            ts += Duration::from_millis(8);
            rs += 2;
            pts += 83_334;
            assert!(p_sync.on_signal_wake(ts));
            assert!(!p_sync.observe_stretch(
                ts,
                None,
                Some(comp(u64::from(rs), rs, P240_TICKS as u64, pts)),
                FREQ,
            ));
            p_sync.note_present(ts);
        }
        // First post-idle frame presents directly via schedule() -> note_present().
        ts += Duration::from_millis(200);
        p_sync.note_present(ts);
        ts += Duration::from_millis(8);
        assert!(
            p_sync.on_signal_wake(ts),
            "post-idle direct present via note_present must clear fixed-rate backoff"
        );
    }

    /// Failing-first test (Astra jitter repro): ordinary ~1 ms wake-spacing jitter around 125 Hz
    /// (alternating 7 ms and 9 ms wakes in both phases: 7/9 and 9/7, plus a faster 5.76/8.74 ms
    /// jittered stream) on a fixed 240 Hz display must keep fixed-rate backoff intact across 120
    /// wakes with only the 3 initial confirmation statistics requests instead of breaking backoff
    /// on every cycle, while still breaking backoff on wake 1 and confirming VRR on wake 2 if
    /// wakes shift to 11 ms inside the backoff window.
    #[test]
    fn fixed_rate_backoff_survives_alternating_spacing_jitter_and_still_catches_vrr_switch() {
        for (phase_name, first_us, second_us) in [
            ("7/9", 7_000u64, 9_000u64),
            ("9/7", 9_000u64, 7_000u64),
            ("5.76/8.74", 5_760u64, 8_740u64),
        ] {
            let mut p = VrrPacer::new();
            p.set_nominal_for_test(Some(P240));
            let mut now = Instant::now();
            p.note_present(now);

            let mut r = 0u32;
            let mut pt = 1_000_000u64;
            let mut stats_requests = 0u32;
            for i in 0..120u32 {
                let wait_us = if i % 2 == 0 { first_us } else { second_us };
                now += Duration::from_micros(wait_us);
                r += 2;
                pt += 83_334;
                if p.on_signal_wake(now) {
                    stats_requests += 1;
                    assert!(
                        !p.observe_stretch(
                            now,
                            None,
                            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                            FREQ,
                        ),
                        "phase {phase_name} wake {i} must stay fixed-rate"
                    );
                }
                p.note_present(now);
            }
            assert!(!p.is_vrr_active(), "phase {phase_name}: VRR must stay off");
            assert!(
                stats_requests <= 6,
                "phase {phase_name}: 120 alternating {first_us}/{second_us} us wakes must stay within 6 stats requests (3 confirm + 3 periodic 250 ms resamples), got {stats_requests}"
            );

            // Still inside the 1 s backoff window (870-960 ms elapsed since wake 0; backoff
            // started around 20-25 ms -> expires at 1020-1025 ms): switching to 11 ms stretched
            // wakes must still break backoff on wake 1 and confirm VRR on wake 2.
            let mut confirmed_at_wake = None;
            for wake_idx in 1..=10u32 {
                now += Duration::from_millis(11);
                r += 1;
                pt += 110_000;
                if p.on_signal_wake(now)
                    && p.observe_stretch(
                        now,
                        None,
                        Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                        FREQ,
                    )
                {
                    confirmed_at_wake = Some(wake_idx);
                    p.note_present(now);
                    break;
                }
                p.note_present(now);
            }
            assert_eq!(
                confirmed_at_wake,
                Some(2),
                "phase {phase_name}: switching to 11 ms inside backoff must confirm VRR on wake 2, got {confirmed_at_wake:?}"
            );
            assert!(p.is_vrr_active());
        }
    }

    /// Multi-monitor test (Astra repro + reversed target order + swap-chain fallback):
    /// With two 240 Hz displays — Target 1 running at fixed 240 Hz and Target 2 stretched to
    /// ~88 Hz VRR — an editor on Target 2 must keep VRR active regardless of whether DWM lists
    /// targets as `[T1, T2]` or reversed `[T2, T1]`. When per-target compositor statistics for
    /// Target 2 are unavailable (`None`), active rechecks must fall back to window-specific
    /// `SwapSample` measurements (staying VRR while stretched and clearing after two sustained
    /// 240 Hz windows once the game exits).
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

    /// Failing-first table-driven test for fixed-rate backoff break rules, periodic resampling,
    /// margin symmetry, and statistics budgets, run through the real `VrrPacer` at 240 Hz /
    /// 10 MHz QPC (with nominal vblank duration so VRR confirmation must come from actual
    /// cross-frame refresh deltas).
    #[test]
    fn fixed_rate_backoff_break_table() {
        enum Followup {
            StayFixed {
                wakes: u32,
                wait_us: fn(u32) -> u64,
                max_stats_requests: u32,
                then_switch_11ms: bool,
            },
            SwitchVrr {
                max_wakes: u32,
                wait_us: fn(u32) -> u64,
                max_confirm_wake: u32,
                max_confirm_ms: Option<u64>,
                max_stats_requests: u32,
            },
        }

        struct Case {
            name: &'static str,
            confirm_us: [u64; 3],
            followup: Followup,
        }

        let cases = [
            Case {
                name: "steady 8 ms (120 wakes)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::StayFixed {
                    wakes: 117,
                    wait_us: |_| 8_000,
                    max_stats_requests: 6,
                    then_switch_11ms: false,
                },
            },
            Case {
                name: "jitter 7/9 (120 wakes) + 11 ms switch",
                confirm_us: [7_000, 9_000, 7_000],
                followup: Followup::StayFixed {
                    wakes: 117,
                    wait_us: |i| if i % 2 == 0 { 9_000 } else { 7_000 },
                    max_stats_requests: 6,
                    then_switch_11ms: true,
                },
            },
            Case {
                name: "jitter 9/7 (120 wakes) + 11 ms switch",
                confirm_us: [9_000, 7_000, 9_000],
                followup: Followup::StayFixed {
                    wakes: 117,
                    wait_us: |i| if i % 2 == 0 { 7_000 } else { 9_000 },
                    max_stats_requests: 6,
                    then_switch_11ms: true,
                },
            },
            Case {
                name: "jitter 5.76/8.74 (120 wakes) + 11 ms switch",
                confirm_us: [5_760, 8_740, 5_760],
                followup: Followup::StayFixed {
                    wakes: 117,
                    wait_us: |i| if i % 2 == 0 { 8_740 } else { 5_760 },
                    max_stats_requests: 6,
                    then_switch_11ms: true,
                },
            },
            Case {
                name: "single 9.5 ms spike within steady 8 ms",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::StayFixed {
                    wakes: 100,
                    wait_us: |i| if i == 10 { 9_500 } else { 8_000 },
                    max_stats_requests: 6,
                    then_switch_11ms: false,
                },
            },
            Case {
                name: "repeated isolated spikes within steady 8 ms (inside-band resets streak)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::StayFixed {
                    wakes: 100,
                    wait_us: |i| match i {
                        5 | 15 | 25 | 35 => 9_500,
                        45 | 55 | 65 | 75 => 6_800,
                        _ => 8_000,
                    },
                    max_stats_requests: 6,
                    then_switch_11ms: false,
                },
            },
            Case {
                name: "alternating 7/9 ms outside steady 8 ms band (side flip resets streak)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::StayFixed {
                    wakes: 100,
                    wait_us: |i| if i % 2 == 0 { 7_000 } else { 9_000 },
                    max_stats_requests: 6,
                    then_switch_11ms: false,
                },
            },
            Case {
                // Zero-based overall indices 10, 30, 50, 70, 90, 110 are followup i = 7, 27, 47,
                // 67, 87, 107 (3 confirm + 117 followup = 120 wakes). Exact lower bound while
                // keeping wake-2 detection on every >= +20% jump is 3 confirm + 6 spikes = 9.
                name: "120 wakes at 8 ms with 10.5 ms spikes at 10,30,50,70,90,110 + 11 ms switch",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::StayFixed {
                    wakes: 117,
                    wait_us: |i| match i + 3 {
                        10 | 30 | 50 | 70 | 90 | 110 => 10_500,
                        _ => 8_000,
                    },
                    max_stats_requests: 9,
                    then_switch_11ms: true,
                },
            },
            Case {
                name: "sustained fixed speed shift 8 -> 11 ms (120 wakes, re-learns [11, 11])",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::StayFixed {
                    wakes: 117,
                    wait_us: |_| 11_000,
                    max_stats_requests: 11,
                    then_switch_11ms: false,
                },
            },
            Case {
                // Astra round-5 repro: steady 7.25 ms prefix followed by alternating 5.76/8.74 ms
                // (both crossing +/-20% of 7.25 ms on opposite sides) must widen [lo, hi] instead
                // of probing on every wake (123 requests -> <= 8), with no false VRR and wake-2
                // confirmation on a subsequent 11 ms VRR switch.
                name: "steady 7.25 ms prefix then alternating 5.76/8.74 (120 wakes) + 11 ms switch",
                confirm_us: [7_250, 7_250, 7_250],
                followup: Followup::StayFixed {
                    wakes: 120,
                    wait_us: |i| if i % 2 == 0 { 5_760 } else { 8_740 },
                    max_stats_requests: 8,
                    then_switch_11ms: true,
                },
            },
            Case {
                name: "steady 7.25 ms prefix then alternating 8.74/5.76 (120 wakes) + 11 ms switch",
                confirm_us: [7_250, 7_250, 7_250],
                followup: Followup::StayFixed {
                    wakes: 120,
                    wait_us: |i| if i % 2 == 0 { 8_740 } else { 5_760 },
                    max_stats_requests: 8,
                    then_switch_11ms: true,
                },
            },
            Case {
                // Steady 7 ms prefix then alternating 9/7: 9 ms crosses +20% (8.4 ms) while 7 ms
                // stays in-band; repeating nominal jump after 1 in-band wake must widen to [7, 9].
                name: "steady 7 ms prefix then alternating 9/7 (120 wakes) + 11 ms switch",
                confirm_us: [7_000, 7_000, 7_000],
                followup: Followup::StayFixed {
                    wakes: 120,
                    wait_us: |i| if i % 2 == 0 { 9_000 } else { 7_000 },
                    max_stats_requests: 8,
                    then_switch_11ms: true,
                },
            },
            Case {
                // Steady 9 ms prefix then alternating 7/9: 7 ms crosses -20% (7.2 ms) while 9 ms
                // stays in-band; repeating nominal jump after 1 in-band wake must widen to [7, 9].
                name: "steady 9 ms prefix then alternating 7/9 (120 wakes) + 11 ms switch",
                confirm_us: [9_000, 9_000, 9_000],
                followup: Followup::StayFixed {
                    wakes: 120,
                    wait_us: |i| if i % 2 == 0 { 7_000 } else { 9_000 },
                    max_stats_requests: 8,
                    then_switch_11ms: true,
                },
            },
            Case {
                // 7/9 prefix then alternating 5.5/11.0: 5.5 ms hits the fast-wake early exit
                // (<= 1.35x nominal = 5.625 ms) while 11.0 ms crosses +20% of 9 ms; retaining
                // recent_jump across 1 fast wake widens to [7, 11.0] within the jitter budget.
                name: "7/9 prefix then alternating 5.5/11.0 (120 wakes)",
                confirm_us: [7_000, 9_000, 7_000],
                followup: Followup::StayFixed {
                    wakes: 120,
                    wait_us: |i| if i % 2 == 0 { 5_500 } else { 11_000 },
                    max_stats_requests: 8,
                    then_switch_11ms: false,
                },
            },
            Case {
                // 7.2/9 prefix then alternating 5.7/11.0: both gaps stay stretched (> 5.625 ms)
                // and cross opposite +/-20% thresholds (< 5.76 ms and > 10.8 ms) of [7.2, 9.0].
                name: "7.2/9 prefix then alternating 5.7/11.0 (120 wakes)",
                confirm_us: [7_200, 9_000, 7_200],
                followup: Followup::StayFixed {
                    wakes: 120,
                    wait_us: |i| if i % 2 == 0 { 5_700 } else { 11_000 },
                    max_stats_requests: 8,
                    then_switch_11ms: false,
                },
            },
            Case {
                // Asymmetric opposite-side jumps: 5.9 ms crosses -20% of 7.5 ms (6.0 ms) and
                // 8.8 ms crosses the upper band margin while last_jump_side is latched.
                name: "steady 7.5 ms prefix then alternating 5.9/8.8 (120 wakes) + 11 ms switch",
                confirm_us: [7_500, 7_500, 7_500],
                followup: Followup::StayFixed {
                    wakes: 120,
                    wait_us: |i| if i % 2 == 0 { 5_900 } else { 8_800 },
                    max_stats_requests: 8,
                    then_switch_11ms: true,
                },
            },
            Case {
                // Astra round-6 Finding 2 (recurring-spike replay): three 8 ms waits then 40
                // cycles of 10.5, 8, 8 ms (120 wakes = 1.06 s) must cover the recurring spike and
                // stay within the ~4/s backed-off statistics budget (was 43 requests / 40 in 1.06 s).
                name: "recurring 10.5,8,8 ms spikes x40 (1.06 s, Astra repro)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::StayFixed {
                    wakes: 120,
                    wait_us: |i| if i % 3 == 0 { 10_500 } else { 8_000 },
                    max_stats_requests: 9,
                    then_switch_11ms: false,
                },
            },
            Case {
                // Astra round-6 Finding 1 (settle replay): 8, 8, 8, 11, 8, 11 ms widens the band,
                // then 95 steady 8 ms waits (760 ms, three resample periods) must shrink [lo, hi]
                // back to [8, 8] so a subsequent 11 ms VRR switch confirms on wake 2 (22 ms)
                // rather than wake 24 (264 ms).
                name: "settle after 8,8,8,11,8,11 then 95 steady 8 ms + 11 ms switch (Astra repro)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::StayFixed {
                    wakes: 98,
                    wait_us: |i| match i {
                        0 | 2 => 11_000,
                        _ => 8_000,
                    },
                    max_stats_requests: 8,
                    then_switch_11ms: true,
                },
            },
            Case {
                name: "8 -> 11 ms sustained (immediate break)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 11_000,
                    max_confirm_wake: 2,
                    max_confirm_ms: Some(30),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "6 -> 7.4 ms sustained (Astra repro)",
                confirm_us: [6_000, 6_000, 6_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 7_400,
                    max_confirm_wake: 2,
                    max_confirm_ms: Some(20),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "6 -> 7.0 ms sustained (below 20% immediate threshold)",
                confirm_us: [6_000, 6_000, 6_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 7_000,
                    max_confirm_wake: 4,
                    max_confirm_ms: Some(35),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "8 -> 9.5 ms sustained (was wake 107)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 9_500,
                    max_confirm_wake: 4,
                    max_confirm_ms: Some(45),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "10 -> 9.0 ms downward sustained shift",
                confirm_us: [10_000, 10_000, 10_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 9_000,
                    max_confirm_wake: 4,
                    max_confirm_ms: Some(45),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "ramp +0.1 ms/wake from 8 to 9.5 ms then holding (was wake 108)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    // Hits upper margin 8.5 ms at wake 5, breaks on wake 7, confirms on wake 8.
                    wait_us: |k| (8_000 + u64::from(k) * 100).min(9_500),
                    max_confirm_wake: 9,
                    max_confirm_ms: Some(85),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "pre-burst 120 ms gap before steady 8 ms -> 11 ms VRR",
                confirm_us: [120_000, 8_000, 8_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 11_000,
                    max_confirm_wake: 2,
                    max_confirm_ms: Some(30),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "pre-burst 120 ms gap before steady 8 ms -> 9.5 ms VRR",
                confirm_us: [120_000, 8_000, 8_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 9_500,
                    max_confirm_wake: 4,
                    max_confirm_ms: Some(45),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "7/9/7 then steady 8.9 ms in-band VRR (Astra repro, bounded <= 300 ms)",
                confirm_us: [7_000, 9_000, 7_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 8_900,
                    max_confirm_wake: 34,
                    max_confirm_ms: Some(300),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "8 ms seed then +5 us/wake ramp held at 8.4 ms (Astra repro, bounded <= 300 ms)",
                confirm_us: [8_000, 8_000, 8_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |k| (8_000 + u64::from(k) * 5).min(8_400),
                    max_confirm_wake: 37,
                    max_confirm_ms: Some(300),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "9.5 ms after 7/9 jitter (upper-margin equality fix)",
                confirm_us: [7_000, 9_000, 7_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 9_500,
                    max_confirm_wake: 4,
                    max_confirm_ms: Some(45),
                    max_stats_requests: 5,
                },
            },
            Case {
                name: "6.5 ms after 7/9 jitter (lower-margin equality symmetry)",
                confirm_us: [7_000, 9_000, 7_000],
                followup: Followup::SwitchVrr {
                    max_wakes: 150,
                    wait_us: |_| 6_500,
                    max_confirm_wake: 4,
                    max_confirm_ms: Some(35),
                    max_stats_requests: 5,
                },
            },
        ];

        for case in cases {
            let mut p = VrrPacer::new();
            p.set_nominal_for_test(Some(P240));
            let mut now = Instant::now();
            p.note_present(now);

            let mut r = 0u32;
            let mut pt = 1_000_000u64;
            let mut stats_requests = 0u32;
            for wait_us in case.confirm_us {
                now += Duration::from_micros(wait_us);
                r += 2;
                pt += 83_334;
                assert!(
                    p.on_signal_wake(now),
                    "{}: confirmation wake must probe",
                    case.name
                );
                stats_requests += 1;
                assert!(
                    !p.observe_stretch(
                        now,
                        None,
                        Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                        FREQ,
                    ),
                    "{}: confirmation wake must stay fixed-rate",
                    case.name
                );
                p.note_present(now);
            }
            assert_eq!(
                stats_requests, 3,
                "{}: expected 3 confirm probes",
                case.name
            );

            match case.followup {
                Followup::StayFixed {
                    wakes,
                    wait_us,
                    max_stats_requests,
                    then_switch_11ms,
                } => {
                    for i in 0..wakes {
                        now += Duration::from_micros(wait_us(i));
                        r += 2;
                        pt += 83_334;
                        if p.on_signal_wake(now) {
                            stats_requests += 1;
                            assert!(
                                !p.observe_stretch(
                                    now,
                                    None,
                                    Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                                    FREQ,
                                ),
                                "{}: fixed wake {i} must not activate VRR",
                                case.name
                            );
                        }
                        p.note_present(now);
                    }
                    assert!(
                        !p.is_vrr_active(),
                        "{}: VRR must remain inactive",
                        case.name
                    );
                    assert!(
                        stats_requests <= max_stats_requests,
                        "{}: expected <= {max_stats_requests} stats requests across {} wakes, got {stats_requests}",
                        case.name,
                        wakes + 3
                    );
                    if then_switch_11ms {
                        let mut confirmed = None;
                        for wake_idx in 1..=40u32 {
                            now += Duration::from_millis(11);
                            r += 1;
                            pt += 110_000;
                            if p.on_signal_wake(now)
                                && p.observe_stretch(
                                    now,
                                    None,
                                    Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                                    FREQ,
                                )
                            {
                                confirmed = Some(wake_idx);
                                p.note_present(now);
                                break;
                            }
                            p.note_present(now);
                        }
                        assert_eq!(
                            confirmed,
                            Some(2),
                            "{}: subsequent 11 ms VRR switch must confirm by wake 2, got {confirmed:?}",
                            case.name
                        );
                        assert!(p.is_vrr_active());
                    }
                }
                Followup::SwitchVrr {
                    max_wakes,
                    wait_us,
                    max_confirm_wake,
                    max_confirm_ms,
                    max_stats_requests,
                } => {
                    let switch_start = now;
                    let mut confirmed = None;
                    let mut confirmed_elapsed = None;
                    for wake_idx in 1..=max_wakes {
                        let w = wait_us(wake_idx);
                        now += Duration::from_micros(w);
                        r += 1;
                        pt += w * 10; // 10 MHz QPC = 10 ticks/us
                        if p.on_signal_wake(now) {
                            stats_requests += 1;
                            if p.observe_stretch(
                                now,
                                None,
                                Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                                FREQ,
                            ) {
                                confirmed = Some(wake_idx);
                                confirmed_elapsed =
                                    Some(now.saturating_duration_since(switch_start));
                                p.note_present(now);
                                break;
                            }
                        }
                        p.note_present(now);
                    }
                    assert!(
                        confirmed.is_some_and(|w| w <= max_confirm_wake),
                        "{}: expected VRR confirmation by wake <= {max_confirm_wake}, got {confirmed:?} (elapsed {confirmed_elapsed:?}, stats {stats_requests})",
                        case.name
                    );
                    if let Some(limit_ms) = max_confirm_ms {
                        assert!(
                            confirmed_elapsed.is_some_and(|d| d <= Duration::from_millis(limit_ms)),
                            "{}: expected VRR confirmation within {limit_ms} ms, got {confirmed_elapsed:?} (wake {confirmed:?})",
                            case.name
                        );
                    }
                    assert!(
                        stats_requests <= max_stats_requests,
                        "{}: expected <= {max_stats_requests} stats requests, got {stats_requests}",
                        case.name
                    );
                    assert!(p.is_vrr_active());
                }
            }
        }

        // Steady fixed 240 Hz control: never enters backoff range arithmetic and never requests
        // statistics across 120 frames.
        let mut p240 = VrrPacer::new();
        p240.set_nominal_for_test(Some(P240));
        let mut now = Instant::now();
        p240.note_present(now);
        let mut reqs = 0u32;
        for _ in 0..120u32 {
            now += Duration::from_micros(4_167);
            if p240.on_signal_wake(now) {
                reqs += 1;
            }
            p240.note_present(now);
        }
        assert_eq!(reqs, 0, "steady fixed 240 Hz must make zero stats requests");
        assert!(
            p240.fixed_backoff.is_none(),
            "steady fixed 240 Hz must never allocate or enter backoff state"
        );
        assert!(
            p240.probe_limiter.is_none(),
            "steady fixed 240 Hz must never touch or initialize the probe rate limiter"
        );
        assert!(!p240.is_vrr_active());

        // Mid-window in-band VRR switch: 220 ms of fixed 8 ms wakes (still inside the first 250 ms
        // resample window), then 8.4 ms stretched VRR. At the 250 ms resample the blended average
        // is ambiguous (between fixed_ceiling and threshold), so backoff breaks and the very next
        // wake confirms VRR (~38 ms after the switch, well within 300 ms).
        let mut p_mid = VrrPacer::new();
        p_mid.set_nominal_for_test(Some(P240));
        let mut t_mid = Instant::now();
        p_mid.note_present(t_mid);
        let mut r_mid = 0u32;
        let mut pt_mid = 1_000_000u64;
        for _ in 0..3 {
            t_mid += Duration::from_millis(8);
            r_mid += 2;
            pt_mid += 83_334;
            assert!(p_mid.on_signal_wake(t_mid));
            assert!(!p_mid.observe_stretch(
                t_mid,
                None,
                Some(comp(u64::from(r_mid), r_mid, P240_TICKS as u64, pt_mid)),
                FREQ,
            ));
            p_mid.note_present(t_mid);
        }
        for _ in 0..27u32 {
            // 27 * 8 ms = 216 ms fixed 240 Hz (within first 250 ms resample window).
            t_mid += Duration::from_millis(8);
            r_mid += 2;
            pt_mid += 83_334;
            assert!(!p_mid.on_signal_wake(t_mid));
            p_mid.note_present(t_mid);
        }
        let switch_at = t_mid;
        let mut mid_confirmed = None;
        for wake_idx in 1..=50u32 {
            t_mid += Duration::from_micros(8_400);
            r_mid += 1;
            pt_mid += 84_000;
            if p_mid.on_signal_wake(t_mid)
                && p_mid.observe_stretch(
                    t_mid,
                    None,
                    Some(comp(u64::from(r_mid), r_mid, P240_TICKS as u64, pt_mid)),
                    FREQ,
                )
            {
                mid_confirmed = Some((wake_idx, t_mid.saturating_duration_since(switch_at)));
                p_mid.note_present(t_mid);
                break;
            }
            p_mid.note_present(t_mid);
        }
        assert!(
            mid_confirmed.is_some_and(|(_, d)| d <= Duration::from_millis(300)),
            "mid-window in-band switch (216 ms fixed then 8.4 ms VRR) must confirm within 300 ms, got {mid_confirmed:?}"
        );
        assert!(p_mid.is_vrr_active());

        // Round 7 Astra Finding 1 repro: repeating 3x 8 ms then 3x 11 ms (99 wakes, 936 ms) with
        // a repeated (stale) compositor snapshot on the first wake of every group after group 0
        // caused Confirm to drop and rebuild backoff every 3 wakes, resetting a backoff-scoped
        // bucket and making 99 requests in 936 ms. With a pacer-owned persistent bucket, total
        // requests across all exits/rebuilds stay within the structural cap (<= 10 in 936 ms).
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
            "Astra Finding 1 repro (3x 8 ms / 3x 11 ms with group-boundary stale snapshots, 936 ms): expected <= {PROBE_MAX_PER_SEC} stats requests across backoff exits/rebuilds, got {stale_reqs}"
        );

        // Round 7 Astra Finding 2 repros: a short-span (< 125 ms) stretched Jump bought late when
        // little credit remains must not wait another full 225 ms refill before confirming VRR
        // (both Astra's exact 8x3, 11x2, 8x10, 14x2 prefix and the persistent-bucket 8x3, 11x2,
        // 8x9, 14x1 drained-credit prefix must confirm 18 ms VRR within 330 ms).
        let short_jump_cases: [(&str, &[u64]); 2] = [
            (
                "Astra Finding 2 repro (8x3, 11x2, 8x10, 14x2 -> 18 ms VRR)",
                &[8, 8, 8, 11, 11, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 14, 14],
            ),
            (
                "drained persistent bucket short stretched jump (8x3, 11x2, 8x9, 14x1 -> 18 ms VRR)",
                &[8, 8, 8, 11, 11, 8, 8, 8, 8, 8, 8, 8, 8, 8, 14],
            ),
        ];
        for (name, fixed_ms) in short_jump_cases {
            let mut p_sj = VrrPacer::new();
            p_sj.set_nominal_for_test(Some(P240));
            let mut t_sj = Instant::now();
            p_sj.note_present(t_sj);
            let mut r_sj = 0u32;
            let mut pt_sj = 1_000_000u64;
            let period_ticks = P240_TICKS as u64;
            for &ms in fixed_ms {
                t_sj += Duration::from_millis(ms);
                let dr = ((ms * 10_000 + period_ticks / 2) / period_ticks).max(1) as u32;
                r_sj = r_sj.wrapping_add(dr);
                pt_sj += u64::from(dr) * period_ticks;
                if p_sj.on_signal_wake(t_sj) {
                    assert!(
                        !p_sj.observe_stretch(
                            t_sj,
                            None,
                            Some(comp(u64::from(r_sj), r_sj, period_ticks, pt_sj)),
                            FREQ,
                        ),
                        "{name}: fixed prefix must not activate VRR"
                    );
                }
                p_sj.note_present(t_sj);
            }
            let sw_at = t_sj;
            let mut confirmed = None;
            for wake_idx in 1..=30u32 {
                t_sj += Duration::from_millis(18);
                r_sj = r_sj.wrapping_add(1);
                pt_sj += 180_000;
                if p_sj.on_signal_wake(t_sj)
                    && p_sj.observe_stretch(
                        t_sj,
                        None,
                        Some(comp(u64::from(r_sj), r_sj, period_ticks, pt_sj)),
                        FREQ,
                    )
                {
                    confirmed = Some((wake_idx, t_sj.saturating_duration_since(sw_at)));
                    p_sj.note_present(t_sj);
                    break;
                }
                p_sj.note_present(t_sj);
            }
            assert!(
                confirmed.is_some_and(|(_, d)| d <= Duration::from_millis(330)),
                "{name}: expected VRR confirmation within 330 ms, got {confirmed:?}"
            );
            assert!(p_sj.is_vrr_active());
        }

        // Round 8 Astra Finding 1 repro: repeating [8, 8, 8, 150] ms five times then [8, 8, 8]
        // (894 ms total) must not refill or reset the rate limiter across VRR_IDLE_RECHECK idle
        // gaps (was 18 requests in 894 ms on adae1f5f).
        let mut p_idle_cap = VrrPacer::new();
        p_idle_cap.set_nominal_for_test(Some(P240));
        let t_ic0 = Instant::now();
        let mut t_ic = t_ic0;
        p_idle_cap.note_present(t_ic);
        let mut idle_cap_reqs = 0u32;
        let mut idle_seq = Vec::with_capacity(23);
        for _ in 0..5 {
            idle_seq.extend_from_slice(&[8u64, 8, 8, 150]);
        }
        idle_seq.extend_from_slice(&[8, 8, 8]);
        for ms in idle_seq {
            t_ic += Duration::from_millis(ms);
            if p_idle_cap.on_signal_wake(t_ic) {
                idle_cap_reqs += 1;
                let elapsed_ticks = t_ic.saturating_duration_since(t_ic0).as_micros() as u64 * 10;
                let r_ic = (elapsed_ticks / P240_TICKS as u64) as u32;
                let snap = comp(
                    u64::from(r_ic),
                    r_ic,
                    P240_TICKS as u64,
                    1_000_000 + u64::from(r_ic) * P240_TICKS as u64,
                );
                assert!(
                    !p_idle_cap.observe_stretch(t_ic, None, Some(snap), FREQ),
                    "Round 8 Finding 1 repro must not activate VRR on fixed 240 Hz"
                );
            }
            p_idle_cap.note_present(t_ic);
        }
        assert!(!p_idle_cap.is_vrr_active());

        // Round 8 Astra Finding 2 repro: replay the false-alarm Confirm path (8x3, 11x2, 8x9,
        // 14x1, transient stretched 18 ms Jump, nominal 18 ms Confirm outside band), then switch
        // immediately to sustained 18 ms VRR (both directly and after invalidate_display). Both
        // must confirm within 330 ms (was wake 24 / 432 ms on adae1f5f).
        let mut finding2_results = Vec::new();
        for invalidate_after_false_alarm in [false, true] {
            let mut p_fa = VrrPacer::new();
            p_fa.set_nominal_for_test(Some(P240));
            let mut t_fa = Instant::now();
            p_fa.note_present(t_fa);
            let mut r_fa = 0u32;
            let mut pt_fa = 1_000_000u64;
            let period_ticks = P240_TICKS as u64;
            for ms in [8u64, 8, 8, 11, 11, 8, 8, 8, 8, 8, 8, 8, 8, 8, 14] {
                t_fa += Duration::from_millis(ms);
                let dr = ((ms * 10_000 + period_ticks / 2) / period_ticks).max(1) as u32;
                r_fa = r_fa.wrapping_add(dr);
                pt_fa += u64::from(dr) * period_ticks;
                if p_fa.on_signal_wake(t_fa) {
                    assert!(!p_fa.observe_stretch(
                        t_fa,
                        None,
                        Some(comp(u64::from(r_fa), r_fa, period_ticks, pt_fa)),
                        FREQ,
                    ));
                }
                p_fa.note_present(t_fa);
            }
            // Wait until the first stretched Jump fires (transient stretched sample), then feed
            // one nominal Confirm (false alarm).
            let mut saw_jump_confirm = false;
            for _ in 0..20 {
                t_fa += Duration::from_millis(18);
                r_fa = r_fa.wrapping_add(1);
                pt_fa += 180_000;
                if p_fa.on_signal_wake(t_fa) {
                    assert!(!p_fa.observe_stretch(
                        t_fa,
                        None,
                        Some(comp(u64::from(r_fa), r_fa, period_ticks, pt_fa)),
                        FREQ,
                    ));
                    p_fa.note_present(t_fa);
                    saw_jump_confirm = true;
                    break;
                }
                p_fa.note_present(t_fa);
            }
            assert!(saw_jump_confirm, "expected transient stretched Jump probe");
            // Nominal Confirm wake (false alarm).
            t_fa += Duration::from_millis(18);
            r_fa = r_fa.wrapping_add(4);
            pt_fa += 4 * period_ticks;
            assert!(
                p_fa.on_signal_wake(t_fa),
                "false-alarm Confirm must probe immediately after stretched Jump"
            );
            assert!(!p_fa.observe_stretch(
                t_fa,
                None,
                Some(comp(u64::from(r_fa), r_fa, period_ticks, pt_fa)),
                FREQ,
            ));
            p_fa.note_present(t_fa);
            if invalidate_after_false_alarm {
                p_fa.invalidate_display();
            }
            // Immediately switch to sustained 18 ms VRR wakes.
            let sw_at = t_fa;
            let mut confirmed = None;
            for wake_idx in 1..=30u32 {
                t_fa += Duration::from_millis(18);
                r_fa = r_fa.wrapping_add(1);
                pt_fa += 180_000;
                if p_fa.on_signal_wake(t_fa)
                    && p_fa.observe_stretch(
                        t_fa,
                        None,
                        Some(comp(u64::from(r_fa), r_fa, period_ticks, pt_fa)),
                        FREQ,
                    )
                {
                    confirmed = Some((wake_idx, t_fa.saturating_duration_since(sw_at)));
                    p_fa.note_present(t_fa);
                    break;
                }
                p_fa.note_present(t_fa);
            }
            finding2_results.push((invalidate_after_false_alarm, confirmed));
            assert!(p_fa.is_vrr_active());
        }
        for (invalidate_after_false_alarm, confirmed) in finding2_results {
            assert!(
                confirmed.is_some_and(|(_, d)| d <= Duration::from_millis(330)),
                "Round 8 Astra Finding 2 repro (invalidate={invalidate_after_false_alarm}): expected VRR confirmation within 330 ms after false alarm, got {confirmed:?}"
            );
        }
        assert!(
            idle_cap_reqs <= PROBE_MAX_PER_SEC,
            "Round 8 Astra Finding 1 repro ([8,8,8,150]x5 + [8,8,8] in 894 ms): expected <= {PROBE_MAX_PER_SEC} stats requests across idle gaps, got {idle_cap_reqs}"
        );

        // Dormant fast-240Hz baseline dilution repro: confirm fixed backoff on [8, 8, 8], run
        // 360 steady fast 240 Hz wakes (~1.5 s, keeping fixed_backoff alive with an ancient
        // last_sample < MAX_RESAMPLE_REFRESHES = 512), then switch to 8 ms VRR. Without the
        // RESAMPLE_MAX_SPAN guard, wake 1's Resample blends 360 fixed + 1 VRR refresh to ~1.003x
        // (nominal!) and postpones detection by 250 ms; with RESAMPLE_MAX_SPAN = 300 ms, the
        // ancient baseline is treated as Unavailable and VRR confirms on wake 2 (16 ms).
        let mut p_dormant = VrrPacer::new();
        p_dormant.set_nominal_for_test(Some(P240));
        let mut t_d = Instant::now();
        p_dormant.note_present(t_d);
        let mut r_d = 0u32;
        let mut pt_d = 1_000_000u64;
        for _ in 0..3 {
            t_d += Duration::from_millis(8);
            r_d += 2;
            pt_d += 2 * P240_TICKS as u64;
            assert!(p_dormant.on_signal_wake(t_d));
            assert!(!p_dormant.observe_stretch(
                t_d,
                None,
                Some(comp(u64::from(r_d), r_d, P240_TICKS as u64, pt_d)),
                FREQ,
            ));
            p_dormant.note_present(t_d);
        }
        for _ in 0..360u32 {
            t_d += P240;
            r_d += 1;
            pt_d += P240_TICKS as u64;
            assert!(!p_dormant.on_signal_wake(t_d));
            p_dormant.note_present(t_d);
        }
        let dormant_sw = t_d;
        let mut dormant_confirmed = None;
        for wake_idx in 1..=40u32 {
            t_d += Duration::from_millis(8);
            r_d += 1;
            pt_d += 80_000;
            if p_dormant.on_signal_wake(t_d)
                && p_dormant.observe_stretch(
                    t_d,
                    None,
                    Some(comp(u64::from(r_d), r_d, P240_TICKS as u64, pt_d)),
                    FREQ,
                )
            {
                dormant_confirmed = Some((wake_idx, t_d.saturating_duration_since(dormant_sw)));
                p_dormant.note_present(t_d);
                break;
            }
            p_dormant.note_present(t_d);
        }
        assert_eq!(
            dormant_confirmed,
            Some((2, Duration::from_millis(16))),
            "ancient baseline after 1.5 s of fast 240 Hz wakes must not dilute an 8 ms VRR switch into a nominal Resample; got {dormant_confirmed:?}"
        );
        assert!(p_dormant.is_vrr_active());

        // Round 9 Astra Finding 1 repro (Medium): a short in-band VRR burst (12 x 8 ms) followed
        // by 48 fast fixed 240 Hz wakes (200 ms) and one 8.3334 ms fixed wake must not falsely
        // activate VRR across the fast-wake interruption (neither with a fresh final snapshot nor
        // with a 2-refresh lagged final snapshot), must preserve the learned [8, 8] ms band, and
        // must still confirm on the very next wake if VRR actually resumes.
        for (lag_refreshes, vrr_after) in [(0u32, false), (2, false), (0, true)] {
            let mut p_burst = VrrPacer::new();
            p_burst.set_nominal_for_test(Some(P240));
            let mut tb = Instant::now();
            p_burst.note_present(tb);
            let mut rb = 0u32;
            let mut ptb = 1_000_000u64;
            let period_ticks = P240_TICKS as u64;
            // 1. Seed backoff with three 8 ms fixed waits (+2 refreshes, +83_334 ticks each).
            for _ in 0..3 {
                tb += Duration::from_millis(8);
                rb += 2;
                ptb += 2 * period_ticks;
                assert!(p_burst.on_signal_wake(tb));
                assert!(!p_burst.observe_stretch(
                    tb,
                    None,
                    Some(comp(u64::from(rb), rb, period_ticks, ptb)),
                    FREQ,
                ));
                p_burst.note_present(tb);
            }
            // 2. Twelve 8 ms in-band VRR waits (+1 refresh, +80_000 ticks each).
            for _ in 0..12 {
                tb += Duration::from_millis(8);
                rb += 1;
                ptb += 80_000;
                assert!(!p_burst.on_signal_wake(tb));
                p_burst.note_present(tb);
            }
            // 3. Return to fixed 240 Hz for 48 fast wakes (+1 refresh, +41_667 ticks each).
            for _ in 0..48 {
                tb += P240;
                rb += 1;
                ptb += period_ticks;
                assert!(!p_burst.on_signal_wake(tb));
                p_burst.note_present(tb);
            }
            // 4. One 8.3334 ms fixed wake (+2 refreshes, +83_334 ticks): Resample crosses the
            //    fast-wake interruption and must require a fresh delta instead of activating VRR.
            tb += P240 * 2;
            rb += 2;
            ptb += 2 * period_ticks;
            assert!(
                p_burst.on_signal_wake(tb),
                "post-burst resample wake must probe"
            );
            let snap_r = rb - lag_refreshes;
            let snap_pt = ptb - u64::from(lag_refreshes) * period_ticks;
            assert!(
                !p_burst.observe_stretch(
                    tb,
                    None,
                    Some(comp(u64::from(snap_r), snap_r, period_ticks, snap_pt)),
                    FREQ,
                ),
                "Round 9 Finding 1 repro (lag={lag_refreshes}): past VRR burst before 48 fast fixed wakes must not falsely activate VRR"
            );
            assert!(!p_burst.is_vrr_active());
            assert_eq!(
                p_burst.fixed_backoff.and_then(|b| b.range),
                Some((Duration::from_millis(8), Duration::from_millis(8))),
                "Round 9 Finding 1 repro (lag={lag_refreshes}): interrupted baseline must preserve learned [8, 8] ms band"
            );
            p_burst.note_present(tb);

            if vrr_after {
                // If VRR genuinely resumes right after the interrupted resample, the Confirm
                // follow-up must still activate on the very next stretched wake.
                tb += Duration::from_millis(8);
                rb += 1;
                ptb += 80_000;
                assert!(p_burst.on_signal_wake(tb));
                assert!(
                    p_burst.observe_stretch(
                        tb,
                        None,
                        Some(comp(u64::from(rb), rb, period_ticks, ptb)),
                        FREQ,
                    ),
                    "fresh VRR wake after interrupted resample must confirm on wake 2"
                );
                assert!(p_burst.is_vrr_active());
            } else {
                // Staying on fixed 240 Hz: the Confirm wake verifies the fresh fixed delta and
                // keeps backoff intact so the following 8 ms wake makes zero probes.
                tb += P240 * 2;
                rb += 2;
                ptb += 2 * period_ticks;
                assert!(p_burst.on_signal_wake(tb));
                let snap_r = rb - lag_refreshes;
                let snap_pt = ptb - u64::from(lag_refreshes) * period_ticks;
                assert!(!p_burst.observe_stretch(
                    tb,
                    None,
                    Some(comp(u64::from(snap_r), snap_r, period_ticks, snap_pt)),
                    FREQ,
                ));
                assert!(!p_burst.is_vrr_active());
                p_burst.note_present(tb);
                tb += Duration::from_millis(8);
                assert!(
                    !p_burst.on_signal_wake(tb),
                    "Round 9 Finding 1 repro (lag={lag_refreshes}): backoff must stay active after fresh fixed Confirm"
                );
            }
        }

        // Round 9 Astra Finding 2 repro (Low): a delayed pre-switch sample (trailing wall time by
        // 36.35 ms) yields dt = 179.35 ms at wall age L = 143 ms (zero credit), diluting 5 x 5.87
        // ms VRR wakes into a nominal confirmation that engages backoff with zero credit and
        // overshoots 330 ms (330.18 ms from first wake) unless the reserved nominal QPC span is
        // bounded against wall age L.
        let mut p_delay = VrrPacer::new();
        p_delay.set_nominal_for_test(Some(P240));
        let t_dl0 = Instant::now();
        let mut t_dl = t_dl0;
        p_delay.note_present(t_dl);
        let period_ticks = P240_TICKS as u64;
        // 1. Six 8 ms waits: no counts on requests 1..=5, (10, 1_438_149) on request 6 at 48 ms.
        for i in 1..=6u32 {
            t_dl += Duration::from_millis(8);
            assert!(p_delay.on_signal_wake(t_dl));
            let c = (i == 6).then(|| comp(10, 10, period_ticks, 1_438_149));
            assert!(!p_delay.observe_stretch(t_dl, None, c, FREQ));
            p_delay.note_present(t_dl);
        }
        // 2. Wait 103 ms (to 151 ms): (27, 2_146_488) -> 1 nominal interval, zero remaining credit.
        t_dl += Duration::from_millis(103);
        assert!(p_delay.on_signal_wake(t_dl));
        assert!(!p_delay.observe_stretch(
            t_dl,
            None,
            Some(comp(27, 27, period_ticks, 2_146_488)),
            FREQ,
        ));
        p_delay.note_present(t_dl);
        // 3. Wait 113.65 ms (to 264.65 ms), no request; switch at (63, 3_646_500).
        t_dl += Duration::from_micros(113_650);
        assert!(!p_delay.on_signal_wake(t_dl));
        p_delay.note_present(t_dl);
        let mut r_dl = 63u32;
        let mut pt_dl = 3_646_500u64;
        let mut first_wake = None;
        let mut delay_confirmed = None;
        let mut vrr_waits_us = Vec::with_capacity(21);
        vrr_waits_us.extend([5_870u64; 5]);
        vrr_waits_us.extend([19_060u64; 15]);
        vrr_waits_us.push(20_800u64);
        for (idx, w_us) in vrr_waits_us.into_iter().enumerate() {
            t_dl += Duration::from_micros(w_us);
            let fw = *first_wake.get_or_insert(t_dl);
            r_dl += 1;
            pt_dl += w_us * 10;
            if p_delay.on_signal_wake(t_dl)
                && p_delay.observe_stretch(
                    t_dl,
                    None,
                    Some(comp(u64::from(r_dl), r_dl, period_ticks, pt_dl)),
                    FREQ,
                )
            {
                delay_confirmed = Some((idx + 1, t_dl.saturating_duration_since(fw)));
                p_delay.note_present(t_dl);
                break;
            }
            p_delay.note_present(t_dl);
        }
        assert!(
            delay_confirmed.is_some_and(|(_, d)| d <= Duration::from_millis(330)),
            "Round 9 Finding 2 repro (delayed pre-switch sample): expected VRR confirmation within 330 ms of first wake, got {delay_confirmed:?}"
        );
        assert!(p_delay.is_vrr_active());
    }

    /// Failing-first test for Fix 2: an immediate jump retains the learned `[lo, hi]` band as
    /// suspended when wake 1 cannot confirm nominal directly, restoring backoff in a single
    /// nominal in-band wake (no new two-interval confirmation), while preserving wake-2 VRR
    /// detection for sustained jumps even when wake 1 is diluted into a 200 ms nominal span,
    /// and discarding the suspended band when the stream stays outside the old band.
    #[test]
    fn fixed_rate_backoff_suspended_jump_restores_in_one_wake_and_preserves_sustained_jump() {
        // Part A: immediate jump with non-advancing counter (dr == 0) suspends [8, 8]; next
        // wake back inside [8, 8] with a nominal sample restores backoff in 1 wake (2 total
        // spike requests, 0 requests on the immediately following 8 ms wake).
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let mut now = Instant::now();
        p.note_present(now);
        let mut r = 0u32;
        let mut pt = 1_000_000u64;
        for _ in 0..3 {
            now += Duration::from_millis(8);
            r += 2;
            pt += 83_334;
            assert!(p.on_signal_wake(now));
            assert!(!p.observe_stretch(
                now,
                None,
                Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                FREQ,
            ));
            p.note_present(now);
        }
        // Spike wake 10.5 ms with stale/non-advancing counter (dr == 0 -> comp_ticks = None).
        now += Duration::from_micros(10_500);
        assert!(p.on_signal_wake(now), "10.5 ms spike must probe");
        assert!(!p.observe_stretch(
            now,
            None,
            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
            FREQ,
        ));
        p.note_present(now);
        // Next wake back inside [8, 8] with nominal delta -> must restore backoff at once!
        now += Duration::from_millis(8);
        r += 2;
        pt += 83_334;
        assert!(
            p.on_signal_wake(now),
            "wake after suspended jump must probe once to verify nominal"
        );
        assert!(!p.observe_stretch(
            now,
            None,
            Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
            FREQ,
        ));
        p.note_present(now);
        // Immediately following 8 ms wake must be backed off (no 2nd confirmation interval!).
        now += Duration::from_millis(8);
        assert!(
            !p.on_signal_wake(now),
            "suspended backoff must restore after 1 in-band nominal wake without rebuilding a 2-interval confirmation"
        );
        p.note_present(now);

        // Part B: suspended backoff must NOT restore if the next wake stays outside [8, 8],
        // even with nominal statistics (genuine stream rate change to 11 ms).
        let mut p_out = VrrPacer::new();
        p_out.set_nominal_for_test(Some(P240));
        let mut t = Instant::now();
        p_out.note_present(t);
        let mut ro = 0u32;
        let mut pto = 2_000_000u64;
        for _ in 0..3 {
            t += Duration::from_millis(8);
            ro += 2;
            pto += 83_334;
            assert!(p_out.on_signal_wake(t));
            assert!(!p_out.observe_stretch(
                t,
                None,
                Some(comp(u64::from(ro), ro, P240_TICKS as u64, pto)),
                FREQ,
            ));
            p_out.note_present(t);
        }
        // Spike wake 10.5 ms with dr == 0 suspends [8, 8].
        t += Duration::from_micros(10_500);
        assert!(p_out.on_signal_wake(t));
        assert!(!p_out.observe_stretch(
            t,
            None,
            Some(comp(u64::from(ro), ro, P240_TICKS as u64, pto)),
            FREQ,
        ));
        p_out.note_present(t);
        // Next wake stays outside [8, 8] at 11 ms with nominal stats -> must NOT restore [8, 8].
        t += Duration::from_millis(11);
        ro += 3;
        pto += 125_001;
        assert!(p_out.on_signal_wake(t));
        assert!(!p_out.observe_stretch(
            t,
            None,
            Some(comp(u64::from(ro), ro, P240_TICKS as u64, pto)),
            FREQ,
        ));
        p_out.note_present(t);
        // Third wake at 11 ms must still probe to finish learning [11, 11], then stay backed off.
        t += Duration::from_millis(11);
        ro += 3;
        pto += 125_001;
        assert!(
            p_out.on_signal_wake(t),
            "outside-band nominal wake must not restore old [8, 8] backoff"
        );
        assert!(!p_out.observe_stretch(
            t,
            None,
            Some(comp(u64::from(ro), ro, P240_TICKS as u64, pto)),
            FREQ,
        ));
        p_out.note_present(t);
        t += Duration::from_millis(11);
        assert!(
            !p_out.on_signal_wake(t),
            "new [11, 11] backoff must engage after confirming the shifted rate"
        );

        // Part C: sustained 8 -> 11 ms VRR switch 200 ms into backoff (so wake 1's delta against
        // last_sample is diluted below fixed_ceiling) must still confirm VRR on wake 2.
        let mut p_dil = VrrPacer::new();
        p_dil.set_nominal_for_test(Some(P240));
        let mut td = Instant::now();
        p_dil.note_present(td);
        let mut rd = 0u32;
        let mut ptd = 3_000_000u64;
        for _ in 0..3 {
            td += Duration::from_millis(8);
            rd += 2;
            ptd += 83_334;
            assert!(p_dil.on_signal_wake(td));
            assert!(!p_dil.observe_stretch(
                td,
                None,
                Some(comp(u64::from(rd), rd, P240_TICKS as u64, ptd)),
                FREQ,
            ));
            p_dil.note_present(td);
        }
        // 25 fixed 8 ms wakes = 200 ms (< 250 ms resample) -> 50 nominal refreshes accumulate.
        for _ in 0..25u32 {
            td += Duration::from_millis(8);
            rd += 2;
            ptd += 83_334;
            assert!(!p_dil.on_signal_wake(td));
            p_dil.note_present(td);
        }
        let mut confirmed = None;
        for wake_idx in 1..=5u32 {
            td += Duration::from_millis(11);
            rd += 1;
            ptd += 110_000;
            if p_dil.on_signal_wake(td)
                && p_dil.observe_stretch(
                    td,
                    None,
                    Some(comp(u64::from(rd), rd, P240_TICKS as u64, ptd)),
                    FREQ,
                )
            {
                confirmed = Some(wake_idx);
                p_dil.note_present(td);
                break;
            }
            p_dil.note_present(td);
        }
        assert_eq!(
            confirmed,
            Some(2),
            "sustained 8 -> 11 ms jump 200 ms into backoff must still confirm on wake 2, got {confirmed:?}"
        );
        assert!(p_dil.is_vrr_active());

        // Part D: opposite-side VRR switch 200 ms into backoff (wake 1 is a diluted 5.76 ms jump
        // followed by a stretched 8.74 ms wake 2) must confirm VRR on wake 2 rather than widening
        // [lo, hi].
        let mut p_opp = VrrPacer::new();
        p_opp.set_nominal_for_test(Some(P240));
        let mut to = Instant::now();
        p_opp.note_present(to);
        let mut r_opp = 0u32;
        let mut pt_opp = 4_000_000u64;
        for _ in 0..3 {
            to += Duration::from_micros(7_250);
            r_opp += 2;
            pt_opp += 83_334;
            assert!(p_opp.on_signal_wake(to));
            assert!(!p_opp.observe_stretch(
                to,
                None,
                Some(comp(u64::from(r_opp), r_opp, P240_TICKS as u64, pt_opp)),
                FREQ,
            ));
            p_opp.note_present(to);
        }
        // 27 fixed 7.25 ms wakes = 195.75 ms (< 250 ms resample) -> 54 nominal refreshes.
        for _ in 0..27u32 {
            to += Duration::from_micros(7_250);
            r_opp += 2;
            pt_opp += 83_334;
            assert!(!p_opp.on_signal_wake(to));
            p_opp.note_present(to);
        }
        let mut opp_confirmed = None;
        for (idx, w_us) in [(1u32, 5_760u64), (2, 8_740), (3, 5_760)] {
            to += Duration::from_micros(w_us);
            r_opp += 1;
            pt_opp += w_us * 10;
            if p_opp.on_signal_wake(to)
                && p_opp.observe_stretch(
                    to,
                    None,
                    Some(comp(u64::from(r_opp), r_opp, P240_TICKS as u64, pt_opp)),
                    FREQ,
                )
            {
                opp_confirmed = Some(idx);
                p_opp.note_present(to);
                break;
            }
            p_opp.note_present(to);
        }
        assert_eq!(
            opp_confirmed,
            Some(2),
            "opposite-side VRR switch 196 ms into backoff must still confirm on wake 2, got {opp_confirmed:?}"
        );
        assert!(p_opp.is_vrr_active());
    }

    /// Seeded, deterministic property-style test verifying both structural bounds across diverse
    /// fixed-rate jitter regimes (uniform, periodic spikes, random walk, block rate shifts, mixed
    /// fast+stretched, near-idle bursts, group-alternating cadences, and near-vblank jitter),
    /// including stale (repeated) compositor snapshots and zero-refresh-delta wakes:
    /// 1. Fixed-rate statistics requests never exceed the persistent token-bucket cap at any wake
    ///    or in any 1-second sliding window across backoff exits and rebuilds, with zero false VRR.
    /// 2. Any random fixed-rate prefix (fresh, stale, or zero-delta) ending in a sustained VRR
    ///    switch (in-band or out-of-band, including drained budgets) confirms within 330 ms.
    /// 3. Any random noisy prefix shrinks `[lo, hi]` back to `[8, 8]` after settling to steady
    ///    8 ms wakes and recovers wake-2 detection for 11 ms VRR switches.
    #[test]
    fn fixed_rate_backoff_property_bounds_hold_across_random_jitter_and_vrr_switches() {
        struct SplitMix64(u64);
        impl SplitMix64 {
            fn next_u64(&mut self) -> u64 {
                self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^ (z >> 31)
            }
            fn range(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
                lo + self.next_u64() % (hi_inclusive - lo + 1)
            }
        }

        #[derive(Clone, Copy)]
        struct FixedWake {
            wait_us: u64,
            stale_snap: bool,
            zero_delta: bool,
        }

        fn gen_fixed_sequence(
            rng: &mut SplitMix64,
            regime: u64,
            len: usize,
            snap_mode: u64,
        ) -> Vec<FixedWake> {
            let mut out = Vec::with_capacity(len);
            let mut group_boundary = false;
            match regime % 8 {
                0 => {
                    // Uniform random stretched waits in [5.7, 18.0] ms.
                    for _ in 0..len {
                        out.push(FixedWake {
                            wait_us: rng.range(5_700, 18_000),
                            stale_snap: false,
                            zero_delta: false,
                        });
                    }
                }
                1 => {
                    // Periodic spikes with period 2..=22 wakes (both inside and outside ring cap).
                    let base = rng.range(6_500, 12_000);
                    let spike = base + rng.range(2_500, 12_000);
                    let period = rng.range(2, 22) as usize;
                    let phase = rng.range(0, period as u64 - 1) as usize;
                    for i in 0..len {
                        let is_spike = i % period == phase;
                        out.push(FixedWake {
                            wait_us: if is_spike { spike } else { base },
                            stale_snap: snap_mode == 2 && is_spike,
                            zero_delta: false,
                        });
                    }
                }
                2 => {
                    // Random walk clamped to [5.7, 25.0] ms.
                    let mut cur = rng.range(6_500, 14_000) as i64;
                    for _ in 0..len {
                        let step = rng.range(0, 3_000) as i64 - 1_500;
                        cur = (cur + step).clamp(5_700, 25_000);
                        out.push(FixedWake {
                            wait_us: cur as u64,
                            stale_snap: false,
                            zero_delta: false,
                        });
                    }
                }
                3 => {
                    // Block rate shifts every 2..=25 wakes (stresses SustainedShift & group stale).
                    let mut rem = 0usize;
                    let mut rate = rng.range(5_700, 22_000);
                    for i in 0..len {
                        let new_block = rem == 0;
                        if new_block {
                            rate = rng.range(5_700, 22_000);
                            rem = rng.range(2, 25) as usize;
                        }
                        rem -= 1;
                        out.push(FixedWake {
                            wait_us: rate,
                            stale_snap: snap_mode == 2 && new_block && i > 0,
                            zero_delta: false,
                        });
                    }
                }
                4 => {
                    // Mixed fast nominal wakes (<= 1.35x) and stretched waits.
                    for _ in 0..len {
                        if rng.range(0, 99) < 35 {
                            out.push(FixedWake {
                                wait_us: rng.range(4_167, 5_600),
                                stale_snap: false,
                                zero_delta: false,
                            });
                        } else {
                            out.push(FixedWake {
                                wait_us: rng.range(5_700, 20_000),
                                stale_snap: false,
                                zero_delta: false,
                            });
                        }
                    }
                }
                5 => {
                    // Bursty near-idle pauses (40..145 ms, just below VRR_IDLE_RECHECK = 150 ms).
                    for _ in 0..len {
                        if rng.range(0, 99) < 12 {
                            out.push(FixedWake {
                                wait_us: rng.range(40_000, 145_000),
                                stale_snap: false,
                                zero_delta: false,
                            });
                        } else {
                            out.push(FixedWake {
                                wait_us: rng.range(6_000, 12_000),
                                stale_snap: false,
                                zero_delta: false,
                            });
                        }
                    }
                }
                6 => {
                    // Group-alternating short blocks (2..=4 wakes per group, generalizing Astra's
                    // 3x 8 ms / 3x 11 ms stale-boundary repro).
                    let a = rng.range(6_000, 9_500);
                    let b = a + rng.range(2_200, 6_000);
                    let group_len = rng.range(2, 4) as usize;
                    for i in 0..len {
                        let grp = i / group_len;
                        let first_in_group = i.is_multiple_of(group_len);
                        group_boundary = first_in_group && grp > 0;
                        out.push(FixedWake {
                            wait_us: if grp.is_multiple_of(2) { a } else { b },
                            stale_snap: snap_mode >= 2 && group_boundary,
                            zero_delta: false,
                        });
                    }
                }
                _ => {
                    // Near-vblank and sub-vblank mixed waits exercising zero-refresh-delta wakes
                    // alongside stretched jumps.
                    for _ in 0..len {
                        let roll = rng.range(0, 99);
                        if roll < 25 {
                            out.push(FixedWake {
                                wait_us: rng.range(2_000, 4_100),
                                stale_snap: false,
                                zero_delta: true,
                            });
                        } else if roll < 50 {
                            out.push(FixedWake {
                                wait_us: rng.range(5_700, 9_000),
                                stale_snap: false,
                                zero_delta: snap_mode >= 1 && rng.range(0, 99) < 30,
                            });
                        } else {
                            out.push(FixedWake {
                                wait_us: rng.range(9_500, 16_000),
                                stale_snap: false,
                                zero_delta: false,
                            });
                        }
                    }
                }
            }
            // Orthogonal stale-snapshot and zero-refresh-delta injection for snap_mode 1..=3.
            // Cap consecutive stale wakes to 2 so the simulated compositor stays realistic rather
            // than freezing its refresh counter for seconds at a time.
            let mut consec_stale = 0u32;
            for w in &mut out {
                if w.stale_snap || w.zero_delta {
                    consec_stale += 1;
                    if consec_stale > 2 {
                        w.stale_snap = false;
                        w.zero_delta = false;
                        consec_stale = 0;
                    }
                    continue;
                }
                let trigger = match snap_mode {
                    1 => rng.range(0, 99) < 12,
                    2 => rng.range(0, 99) < 18,
                    3 => rng.range(0, 99) < 28,
                    _ => false,
                };
                if trigger && consec_stale < 2 {
                    if snap_mode == 1 {
                        w.zero_delta = true;
                    } else {
                        w.stale_snap = true;
                    }
                    consec_stale += 1;
                } else {
                    consec_stale = 0;
                }
            }
            let _ = group_boundary;
            out
        }

        fn advance_fixed(r: &mut u32, pt: &mut u64, wait_us: u64) {
            let period_ticks = P240_TICKS as u64;
            let dr = ((wait_us * 10 + period_ticks / 2) / period_ticks).max(1) as u32;
            *r = r.wrapping_add(dr);
            *pt += u64::from(dr) * period_ticks;
        }

        // Advance compositor counters using floor(elapsed_ticks / 41_667) or rounded ticks,
        // supporting zero-refresh-delta wakes and repeated (stale) snapshots.
        struct FixedClock {
            start: Instant,
            r: u32,
            pt: u64,
            base_pt: u64,
            quantized_floor: bool,
            last_supplied: Option<DetailedCounts>,
            consec_stale_probes: u32,
            max_consec_stale_probes: u32,
        }
        impl FixedClock {
            fn new(
                start: Instant,
                base_pt: u64,
                quantized_floor: bool,
                max_consec_stale_probes: u32,
            ) -> Self {
                Self {
                    start,
                    r: 0,
                    pt: base_pt,
                    base_pt,
                    quantized_floor,
                    last_supplied: None,
                    consec_stale_probes: 0,
                    max_consec_stale_probes,
                }
            }
            fn step(&mut self, now: Instant, wait_us: u64, zero_delta: bool) -> DetailedCounts {
                let period_ticks = P240_TICKS as u64;
                if !zero_delta {
                    if self.quantized_floor {
                        let elapsed_ticks =
                            now.saturating_duration_since(self.start).as_micros() as u64 * 10;
                        let target_r = (elapsed_ticks / period_ticks) as u32;
                        if target_r > self.r {
                            self.r = target_r;
                            self.pt = self.base_pt + u64::from(self.r) * period_ticks;
                        }
                    } else {
                        advance_fixed(&mut self.r, &mut self.pt, wait_us);
                    }
                }
                comp(u64::from(self.r), self.r, period_ticks, self.pt)
            }
            fn snapshot(&mut self, fresh: DetailedCounts, stale_snap: bool) -> DetailedCounts {
                let repeat = stale_snap
                    && self.last_supplied.is_some()
                    && self.consec_stale_probes < self.max_consec_stale_probes;
                let snap = if repeat {
                    self.consec_stale_probes += 1;
                    self.last_supplied.unwrap()
                } else {
                    self.consec_stale_probes = 0;
                    fresh
                };
                self.last_supplied = Some(snap);
                snap
            }
        }

        let max_per_sec_window = PROBE_MAX_PER_SEC as usize;

        // Part 1: 4,000 seeded random fixed-rate jitter sequences (including stale snapshots and
        // zero-refresh-delta wakes) never exceed the persistent token-bucket cap at any wake or in
        // any 1-second sliding window across backoff exits and rebuilds, with zero false VRR.
        let mut part1_rebuilds = 0u32;
        let mut part1_zero_delta_probes = 0u32;
        for seed in 0..4_000u64 {
            let mut rng = SplitMix64(0xA5A5_1234_5678_9000u64.wrapping_add(seed * 17));
            let regime = seed % 8;
            let snap_mode = (seed / 8) % 4;
            let mut p = VrrPacer::new();
            p.set_nominal_for_test(Some(P240));
            let start = Instant::now();
            let mut now = start;
            p.note_present(now);
            let mut clk = FixedClock::new(start, 1_000_000, snap_mode >= 1, u32::MAX);

            let mut total_requests = 0u32;
            let mut first_req_at: Option<Instant> = None;
            let mut req_times: Vec<Instant> = Vec::new();
            let mut win_start = 0usize;
            let mut had_backoff = false;
            let mut dropped_backoff = false;

            // Seed with 3 fixed wakes (varying steady or jittered).
            let seed_a = rng.range(6_000, 11_000);
            let seed_b = if seed % 2 == 0 {
                seed_a
            } else {
                rng.range(6_000, 11_000)
            };
            for wait_us in [seed_a, seed_b, seed_a] {
                now += Duration::from_micros(wait_us);
                let fresh = clk.step(now, wait_us, false);
                if p.on_signal_wake(now) {
                    total_requests += 1;
                    first_req_at.get_or_insert(now);
                    req_times.push(now);
                    let snap = clk.snapshot(fresh, false);
                    assert!(!p.observe_stretch(now, None, Some(snap), FREQ));
                }
                p.note_present(now);
            }
            if p.fixed_backoff.is_some() {
                had_backoff = true;
            }

            let len = rng.range(180, 360) as usize;
            let seq = gen_fixed_sequence(&mut rng, regime, len, snap_mode);

            for (i, wake) in seq.into_iter().enumerate() {
                now += Duration::from_micros(wake.wait_us);
                let prev_r = clk.r;
                let fresh = clk.step(now, wake.wait_us, wake.zero_delta);
                if p.on_signal_wake(now) {
                    total_requests += 1;
                    let first = *first_req_at.get_or_insert(now);
                    req_times.push(now);
                    let snap = clk.snapshot(fresh, wake.stale_snap);
                    if snap.refreshes == prev_r || wake.stale_snap || wake.zero_delta {
                        part1_zero_delta_probes += 1;
                    }
                    assert!(
                        !p.observe_stretch(now, None, Some(snap), FREQ),
                        "seed {seed} (regime {regime}, snap_mode {snap_mode}) wake {i}: fixed-rate sequence must not activate VRR"
                    );
                    while now.saturating_duration_since(req_times[win_start])
                        > Duration::from_secs(1)
                    {
                        win_start += 1;
                    }
                    let in_1s = req_times.len() - win_start;
                    assert!(
                        in_1s <= max_per_sec_window,
                        "seed {seed} (regime {regime}, snap_mode {snap_mode}) wake {i}: {in_1s} fixed-rate requests in <= 1 s exceeds cap {max_per_sec_window}"
                    );
                    let elapsed = now.saturating_duration_since(first);
                    let max_allowed = PROBE_BUDGET_BURST
                        + (elapsed.as_nanos() / PROBE_BUDGET_REFILL.as_nanos()) as u32;
                    assert!(
                        total_requests <= max_allowed,
                        "seed {seed} (regime {regime}, snap_mode {snap_mode}) wake {i}: {total_requests} fixed-rate requests in {elapsed:?} exceeds structural cap {max_allowed}"
                    );
                }
                if p.fixed_backoff.is_some() {
                    if dropped_backoff {
                        part1_rebuilds += 1;
                        dropped_backoff = false;
                    }
                    had_backoff = true;
                } else if had_backoff {
                    dropped_backoff = true;
                }
                p.note_present(now);
            }
            assert!(!p.is_vrr_active());
        }
        assert!(
            part1_rebuilds > 0,
            "Part 1 generator must exercise backoff exits and rebuilds"
        );
        assert!(
            part1_zero_delta_probes > 0,
            "Part 1 generator must exercise stale/zero-refresh-delta probes"
        );

        // Part 2: 4,000 seeded random fixed-rate prefixes (seeds 0..500 keep the exact fresh
        // round-7 generator including Seed 290; seeds 500..4,000 add stale snapshots,
        // zero-refresh-delta wakes, and all 8 regimes) ending in a sustained VRR switch always
        // confirm within 330 ms.
        let max_vrr_confirm = Duration::from_millis(330);
        let mut part2_overdraft_seeds = 0u32;
        for seed in 0..4_000u64 {
            let mut rng = SplitMix64(0xC0DE_BEEF_0000_0000u64.wrapping_add(seed * 31));
            let legacy_fresh = seed < 500;
            let regime = if legacy_fresh { seed % 6 } else { seed % 8 };
            let snap_mode = if legacy_fresh { 0 } else { (seed / 8) % 4 };
            let mut p = VrrPacer::new();
            p.set_nominal_for_test(Some(P240));
            let start = Instant::now();
            let mut now = start;
            p.note_present(now);
            // Cap consecutive repeated probes at 2 (still exercising Jump->Confirm double-stale
            // backoff exits without freezing the simulated compositor for > 1 s right before a
            // VRR switch).
            let mut clk = FixedClock::new(start, 2_000_000, snap_mode >= 1, 2);

            for _ in 0..3 {
                now += Duration::from_millis(8);
                let fresh = clk.step(now, 8_000, false);
                if p.on_signal_wake(now) {
                    let snap = clk.snapshot(fresh, false);
                    assert!(!p.observe_stretch(now, None, Some(snap), FREQ));
                }
                p.note_present(now);
            }

            let prefix_len = rng.range(20, 200) as usize;
            let prefix = gen_fixed_sequence(&mut rng, regime, prefix_len, snap_mode);
            let mut last_stretched = 8_000u64;
            for wake in prefix {
                if wake.wait_us > 5_700 {
                    last_stretched = wake.wait_us;
                }
                now += Duration::from_micros(wake.wait_us);
                let fresh = clk.step(now, wake.wait_us, wake.zero_delta);
                if p.on_signal_wake(now) {
                    let snap = clk.snapshot(fresh, wake.stale_snap);
                    assert!(!p.observe_stretch(now, None, Some(snap), FREQ));
                }
                p.note_present(now);
            }

            // Every 4th seed picks a VRR period matching the prefix's recent stretched wait
            // (clamped to [7, 18] ms) to guarantee in-band VRR switches are heavily exercised.
            let vrr_us = if seed % 4 == 0 {
                last_stretched.clamp(7_000, 18_000)
            } else {
                rng.range(7_000, 18_000)
            };
            let switch_start = now;
            let mut confirmed_elapsed = None;
            let mut r = clk.r;
            let mut pt = clk.pt;
            let mut saw_confirm_follow_up = false;
            for _ in 1..=80u32 {
                now += Duration::from_micros(vrr_us);
                r = r.wrapping_add(1);
                pt += vrr_us * 10;
                if p.on_signal_wake(now) {
                    if p.observe_stretch(
                        now,
                        None,
                        Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                        FREQ,
                    ) {
                        confirmed_elapsed = Some(now.saturating_duration_since(switch_start));
                        p.note_present(now);
                        break;
                    }
                    if p.fixed_backoff
                        .is_some_and(|b| b.follow_up != FollowUp::None)
                    {
                        saw_confirm_follow_up = true;
                    }
                }
                p.note_present(now);
            }
            if saw_confirm_follow_up {
                part2_overdraft_seeds += 1;
            }
            assert!(
                confirmed_elapsed.is_some_and(|d| d <= max_vrr_confirm),
                "seed {seed} (regime {regime}, snap_mode {snap_mode}, vrr={vrr_us} us): expected VRR confirmation within {max_vrr_confirm:?}, got {confirmed_elapsed:?}"
            );
            assert!(p.is_vrr_active());
        }
        assert!(
            part2_overdraft_seeds > 0,
            "Part 2 generator must exercise follow-up VRR confirmations"
        );

        // Part 3: 2,000 seeded random noisy prefixes (including stale snapshots and
        // zero-refresh-delta wakes) followed by steady 8 ms wakes shrink [lo, hi] back to [8, 8]
        // and recover wake-2 11 ms VRR confirmation.
        for seed in 0..2_000u64 {
            let mut rng = SplitMix64(0x5E77_1E00_0000_0000u64.wrapping_add(seed * 53));
            let legacy_fresh = seed < 400;
            let regime = if legacy_fresh { seed % 6 } else { seed % 8 };
            let snap_mode = if legacy_fresh { 0 } else { (seed / 8) % 4 };
            let mut p = VrrPacer::new();
            p.set_nominal_for_test(Some(P240));
            let start = Instant::now();
            let mut now = start;
            p.note_present(now);
            let mut clk = FixedClock::new(start, 3_000_000, snap_mode >= 1, 2);

            for _ in 0..3 {
                now += Duration::from_millis(8);
                let fresh = clk.step(now, 8_000, false);
                if p.on_signal_wake(now) {
                    let snap = clk.snapshot(fresh, false);
                    assert!(!p.observe_stretch(now, None, Some(snap), FREQ));
                }
                p.note_present(now);
            }

            // Arbitrary noisy fixed-rate prefix (may widen [lo, hi], drop backoff, or drain budget).
            let noisy_len = if legacy_fresh {
                rng.range(10, 150) as usize
            } else {
                rng.range(10, 120) as usize
            };
            for wake in gen_fixed_sequence(&mut rng, regime, noisy_len, snap_mode) {
                now += Duration::from_micros(wake.wait_us);
                let fresh = clk.step(now, wake.wait_us, wake.zero_delta);
                if p.on_signal_wake(now) {
                    let snap = clk.snapshot(fresh, wake.stale_snap);
                    assert!(!p.observe_stretch(now, None, Some(snap), FREQ));
                }
                p.note_present(now);
            }

            // Fresh noisy prefixes settle back to [8, 8] within 50 steady 8 ms wakes (400 ms);
            // prefixes ending on a stale-triggered backoff exit with an empty bucket may need two
            // 225 ms budget refills (65 wakes = 520 ms) to rebuild and shrink [lo, hi].
            let settle_wakes = if snap_mode == 0 { 50u32 } else { 65u32 };
            for _ in 0..settle_wakes {
                now += Duration::from_millis(8);
                let fresh = clk.step(now, 8_000, false);
                if p.on_signal_wake(now) {
                    let snap = clk.snapshot(fresh, false);
                    assert!(!p.observe_stretch(now, None, Some(snap), FREQ));
                }
                p.note_present(now);
            }
            assert_eq!(
                p.fixed_backoff.and_then(|b| b.range),
                Some((Duration::from_millis(8), Duration::from_millis(8))),
                "seed {seed} (regime {regime}, snap_mode {snap_mode}): range must shrink back to [8, 8] ms after settling"
            );

            // Continue steady 8 ms wakes long enough for even a drained bucket to recover burst
            // headroom across periodic 250 ms resamples, then switch to 11 ms VRR -> wake 2.
            for _ in 0..720u32 {
                now += Duration::from_millis(8);
                let fresh = clk.step(now, 8_000, false);
                if p.on_signal_wake(now) {
                    let snap = clk.snapshot(fresh, false);
                    assert!(!p.observe_stretch(now, None, Some(snap), FREQ));
                }
                p.note_present(now);
            }
            let mut r = clk.r;
            let mut pt = clk.pt;
            let mut confirmed = None;
            for wake_idx in 1..=10u32 {
                now += Duration::from_millis(11);
                r = r.wrapping_add(1);
                pt += 110_000;
                if p.on_signal_wake(now)
                    && p.observe_stretch(
                        now,
                        None,
                        Some(comp(u64::from(r), r, P240_TICKS as u64, pt)),
                        FREQ,
                    )
                {
                    confirmed = Some(wake_idx);
                    p.note_present(now);
                    break;
                }
                p.note_present(now);
            }
            assert_eq!(
                confirmed,
                Some(2),
                "seed {seed} (regime {regime}, snap_mode {snap_mode}): settled steady 8 ms stream must recover wake-2 11 ms VRR detection, got {confirmed:?}"
            );
            assert!(p.is_vrr_active());
        }
    }

    /// Verifies that the standalone [`ProbeRateLimiter`] reserves one full confirmation token
    /// against ordinary backoff probes, counts every ordinary and reserved request in the hard
    /// cap (`<= PROBE_MAX_PER_SEC = 12` per 1 s), never resets across idle gaps, display
    /// invalidation, session recovery, or VRR transitions, and recovers immediately after a false
    /// alarm so a subsequent sustained VRR switch still confirms well within 330 ms.
    #[test]
    fn probe_rate_limiter_reserve_floor_and_reset_invariance() {
        // 1. Direct ProbeRateLimiter invariants: ordinary probes stop at the reserved floor,
        //    reserved probes can spend the reserve down to zero, a second reserved probe waits
        //    one refill (143 ms), and an ordinary probe waits two refills (286 ms).
        let t0 = Instant::now();
        let mut lim = ProbeRateLimiter::new(t0);
        for _ in 0..(PROBE_BUDGET_BURST - PROBE_BUDGET_RESERVE) {
            assert!(lim.try_take(t0, ProbeTier::Ordinary));
        }
        assert_eq!(lim.credit_ns, ProbeRateLimiter::reserve_ns());
        assert!(
            !lim.try_take(t0, ProbeTier::Ordinary),
            "ordinary probes must stop at the reserved floor"
        );
        assert!(
            lim.try_take(t0, ProbeTier::Reserved),
            "confirmation probe may spend the reserved token"
        );
        assert_eq!(lim.credit_ns, 0);
        assert!(
            !lim.try_take(t0, ProbeTier::Reserved),
            "credit must never go below zero"
        );
        assert!(
            !lim.try_take(t0 + Duration::from_millis(142), ProbeTier::Reserved),
            "reserved probe stays blocked before one full refill"
        );
        assert!(
            lim.try_take(t0 + PROBE_BUDGET_REFILL, ProbeTier::Reserved),
            "one full refill (143 ms) restores the reserved confirmation token"
        );
        assert_eq!(lim.credit_ns, 0);
        assert!(
            !lim.try_take(
                t0 + PROBE_BUDGET_REFILL + Duration::from_millis(285),
                ProbeTier::Ordinary,
            ),
            "ordinary probe requires two full refills from zero to preserve the reserve"
        );
        assert!(
            lim.try_take(t0 + PROBE_BUDGET_REFILL * 3, ProbeTier::Ordinary),
            "after two full refills (286 ms), ordinary probe succeeds leaving the reserve intact"
        );
        assert_eq!(lim.credit_ns, ProbeRateLimiter::reserve_ns());

        // 2. Every reset path (idle gaps in on_signal_wake and note_present, clear_fixed_backoff,
        //    invalidate_display, reset_session, activate_vrr, clear_vrr) must leave the limiter's
        //    credit strictly intact (never granting extra tokens).
        let mut p = VrrPacer::new();
        p.set_nominal_for_test(Some(P240));
        let mut now = Instant::now();
        p.note_present(now);
        let mut r = 0u32;
        let mut pt = 1_000_000u64;
        let period_ticks = P240_TICKS as u64;
        // Drain all burst tokens via invalidate_display + stretched probes in < 50 ms.
        for _ in 0..PROBE_BUDGET_BURST {
            p.invalidate_display();
            now += Duration::from_millis(8);
            r += 2;
            pt += 2 * period_ticks;
            assert!(p.on_signal_wake(now));
            assert!(!p.observe_stretch(
                now,
                None,
                Some(comp(u64::from(r), r, period_ticks, pt)),
                FREQ,
            ));
            p.note_present(now);
        }
        // Limiter is nearly empty (< 1 token); none of the reset paths may restore credit.
        let credit_before = p.probe_limiter.expect("limiter initialized").credit_ns;
        assert!(credit_before < ProbeRateLimiter::cost_ns());
        p.clear_fixed_backoff();
        assert_eq!(p.probe_limiter.unwrap().credit_ns, credit_before);
        p.invalidate_display();
        assert_eq!(p.probe_limiter.unwrap().credit_ns, credit_before);
        p.reset_session();
        assert_eq!(p.probe_limiter.unwrap().credit_ns, credit_before);
        p.activate_vrr();
        assert_eq!(p.probe_limiter.unwrap().credit_ns, credit_before);
        p.clear_vrr();
        assert_eq!(p.probe_limiter.unwrap().credit_ns, credit_before);
        // Immediate wake after all resets must still be blocked by the empty limiter.
        p.note_present(now);
        now += Duration::from_millis(8);
        assert!(
            !p.on_signal_wake(now),
            "resets must never refill the probe rate limiter"
        );
        p.note_present(now);
        // Repeating invalidate_display / reset_session + 8 ms wakes for 1 full second stays
        // strictly within PROBE_MAX_PER_SEC = 12 total requests.
        let win_start = now;
        let mut win_reqs = 0u32;
        for step in 0..125u32 {
            if step % 3 == 0 {
                p.invalidate_display();
            } else if step % 3 == 1 {
                p.reset_session();
                p.note_present(now);
            } else {
                p.clear_fixed_backoff();
            }
            now += Duration::from_millis(8);
            r += 2;
            pt += 2 * period_ticks;
            if now.saturating_duration_since(win_start) > Duration::from_secs(1) {
                break;
            }
            if p.on_signal_wake(now) {
                win_reqs += 1;
                assert!(!p.observe_stretch(
                    now,
                    None,
                    Some(comp(u64::from(r), r, period_ticks, pt)),
                    FREQ,
                ));
            }
            p.note_present(now);
        }
        assert!(
            win_reqs <= PROBE_MAX_PER_SEC,
            "requests across continuous display/session resets in 1 s must stay <= {PROBE_MAX_PER_SEC}, got {win_reqs}"
        );
    }

    /// Deterministic seeded adversarial search (random restarts + hill climbing, zero external
    /// dependencies) actively trying to break both provable bounds and post-settle recovery:
    /// 1. Campaign A maximizes `on_signal_wake` statistics requests in any closed 1 s sliding
    ///    window across mixed waits, stale snapshots, zero-delta wakes, idle gaps at/around
    ///    `VRR_IDLE_RECHECK`, display invalidations, session recoveries, activation clears, false
    ///    alarms, and multi-switch sequences (asserts `<= PROBE_MAX_PER_SEC = 12` everywhere).
    /// 2. Campaign B maximizes VRR switch confirmation latency across the full stretched 48-175 Hz
    ///    VRR range (`5.7..=20.833 ms`), including switches right after false alarms, stale
    ///    snapshots, display invalidations, idle gaps, and multiple switches per sequence (asserts
    ///    `<= 330 ms` from `switch_start` everywhere, stricter than from first wake).
    /// 3. Campaign C maximizes post-settle `11 ms` VRR switch latency after an arbitrary noisy
    ///    prefix + 110 steady `8 ms` wakes (asserts wake-2 confirmation `<= 22 ms`, catching
    ///    monotonic range widening).
    #[test]
    fn fixed_rate_backoff_adversarial_search_respects_rate_and_confirm_bounds() {
        struct SplitMix64(u64);
        impl SplitMix64 {
            fn next_u64(&mut self) -> u64 {
                self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^ (z >> 31)
            }
            fn range(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
                lo + self.next_u64() % (hi_inclusive - lo + 1)
            }
            fn pick_usize(&mut self, n: usize) -> usize {
                (self.next_u64() as usize) % n
            }
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum AdvSnap {
            Fresh,
            Stale,
            ZeroDelta,
            FalseAlarm,
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum AdvReset {
            None,
            InvalidateDisplay,
            ResetSession,
            ClearBackoff,
        }

        #[derive(Clone, Copy)]
        struct AdvStep {
            wait_us: u64,
            snap: AdvSnap,
            reset: AdvReset,
            /// `0` = stay fixed; otherwise trigger a sustained VRR switch at this wake spacing
            /// (`5_700..=20_833` us) immediately after this step, then return to fixed rate.
            switch_vrr_us: u32,
            /// Optional alternating VRR wake spacing (`0` = uniform `switch_vrr_us`, otherwise
            /// alternates `switch_vrr_us` / `switch_vrr_alt_us` to stress non-uniform VRR).
            switch_vrr_alt_us: u32,
            /// How to exit VRR after a mid-sequence switch (`0..4`).
            exit_mode: u8,
        }

        #[derive(Clone, Copy)]
        struct EvalSummary {
            max_in_1s: usize,
            total_reqs: usize,
            max_confirm_us: u64,
            switches_tested: u32,
            false_alarms_triggered: u32,
            resets_applied: u32,
        }

        fn random_wait_us(rng: &mut SplitMix64) -> u64 {
            match rng.range(0, 99) {
                0..=12 => rng.range(4_167, 5_600),     // fast nominal (<= 1.35x)
                13..=54 => rng.range(5_700, 14_000),   // common stretched mouse cadences
                55..=72 => rng.range(14_001, 28_000),  // slower stretched wakes / jumps
                73..=84 => rng.range(40_000, 148_500), // near-idle pauses (< 150 ms)
                85..=92 => match rng.range(0, 4) {
                    0 => 149_000,
                    1 => 149_999,
                    2 => 150_000,
                    3 => 150_001,
                    _ => 151_000,
                }, // right around VRR_IDLE_RECHECK
                _ => rng.range(155_000, 230_000),      // idle gaps >= 150 ms
            }
        }

        fn random_step(rng: &mut SplitMix64, allow_switch: bool) -> AdvStep {
            let snap = match rng.range(0, 99) {
                0..=61 => AdvSnap::Fresh,
                62..=75 => AdvSnap::Stale,
                76..=85 => AdvSnap::ZeroDelta,
                _ => AdvSnap::FalseAlarm,
            };
            let reset = match rng.range(0, 99) {
                0..=81 => AdvReset::None,
                82..=88 => AdvReset::InvalidateDisplay,
                89..=94 => AdvReset::ResetSession,
                _ => AdvReset::ClearBackoff,
            };
            let (switch_vrr_us, switch_vrr_alt_us) = if allow_switch && rng.range(0, 99) < 8 {
                let v1 = rng.range(5_700, 20_833) as u32;
                let v2 = if rng.range(0, 2) == 0 {
                    rng.range(5_700, 20_833) as u32
                } else {
                    0
                };
                (v1, v2)
            } else {
                (0, 0)
            };
            AdvStep {
                wait_us: random_wait_us(rng),
                snap,
                reset,
                switch_vrr_us,
                switch_vrr_alt_us,
                exit_mode: rng.range(0, 3) as u8,
            }
        }

        fn make_genome(rng: &mut SplitMix64, template: usize, campaign: u8) -> Vec<AdvStep> {
            let len = match campaign {
                0 => rng.range(48, 120) as usize,
                1 => rng.range(16, 72) as usize,
                _ => rng.range(12, 48) as usize,
            };
            let mut g = Vec::with_capacity(len);
            match template % 7 {
                0 => {
                    // Unconstrained random mix.
                    for _ in 0..len {
                        g.push(random_step(rng, campaign != 2));
                    }
                }
                1 => {
                    // Periodic idle-boundary bursts (generalizes [8,8,8,150] ms).
                    let burst = rng.range(2, 4) as usize;
                    let w = rng.range(6_000, 12_000);
                    let gap = [149_000u64, 150_000, 150_500, 160_000][rng.pick_usize(4)];
                    for i in 0..len {
                        let is_gap = i % (burst + 1) == burst;
                        g.push(AdvStep {
                            wait_us: if is_gap { gap } else { w },
                            snap: AdvSnap::Fresh,
                            reset: AdvReset::None,
                            switch_vrr_us: 0,
                            switch_vrr_alt_us: 0,
                            exit_mode: 0,
                        });
                    }
                }
                2 => {
                    // Group-alternating stale-boundary blocks (generalizes 3x8 / 3x11 + stale).
                    let a = rng.range(6_000, 9_500);
                    let b = a + rng.range(2_000, 7_000);
                    let grp_len = rng.range(2, 4) as usize;
                    for i in 0..len {
                        let grp = i / grp_len;
                        let boundary = i > 0 && i.is_multiple_of(grp_len);
                        g.push(AdvStep {
                            wait_us: if grp.is_multiple_of(2) { a } else { b },
                            snap: if boundary {
                                AdvSnap::Stale
                            } else {
                                AdvSnap::Fresh
                            },
                            reset: AdvReset::None,
                            switch_vrr_us: 0,
                            switch_vrr_alt_us: 0,
                            exit_mode: 1,
                        });
                    }
                }
                3 => {
                    // Periodic spike cadence (generalizes 10.5, 8, 8 ms spikes).
                    let base = rng.range(6_500, 10_000);
                    let spike = base + rng.range(2_200, 9_000);
                    let period = rng.range(2, 6) as usize;
                    for i in 0..len {
                        let is_spike = i >= 3 && (i - 3).is_multiple_of(period);
                        g.push(AdvStep {
                            wait_us: if is_spike { spike } else { base },
                            snap: if is_spike && rng.range(0, 3) == 0 {
                                AdvSnap::Stale
                            } else {
                                AdvSnap::Fresh
                            },
                            reset: AdvReset::None,
                            switch_vrr_us: 0,
                            switch_vrr_alt_us: 0,
                            exit_mode: 2,
                        });
                    }
                }
                4 => {
                    // False-alarm + immediate switch (with or without display invalidation).
                    let mut idx = 0usize;
                    while idx < len {
                        let w = if idx < 3 {
                            8_000
                        } else if idx.is_multiple_of(7) {
                            rng.range(11_000, 18_000)
                        } else {
                            rng.range(7_000, 10_000)
                        };
                        let is_fa = idx >= 4 && idx % 6 == 4;
                        let is_post_fa_switch = campaign != 2 && idx >= 5 && idx % 6 == 5;
                        g.push(AdvStep {
                            wait_us: if is_fa || is_post_fa_switch {
                                18_000
                            } else {
                                w
                            },
                            snap: if is_fa {
                                AdvSnap::FalseAlarm
                            } else {
                                AdvSnap::Fresh
                            },
                            reset: if is_post_fa_switch && rng.range(0, 1) == 0 {
                                AdvReset::InvalidateDisplay
                            } else {
                                AdvReset::None
                            },
                            switch_vrr_us: if is_post_fa_switch {
                                rng.range(5_700, 20_833) as u32
                            } else {
                                0
                            },
                            switch_vrr_alt_us: 0,
                            exit_mode: rng.range(0, 3) as u8,
                        });
                        idx += 1;
                    }
                }
                5 => {
                    // Reset-spam + multi-switch stress.
                    for i in 0..len {
                        let reset = match i % 5 {
                            0 => AdvReset::InvalidateDisplay,
                            2 => AdvReset::ResetSession,
                            4 => AdvReset::ClearBackoff,
                            _ => AdvReset::None,
                        };
                        g.push(AdvStep {
                            wait_us: rng.range(6_000, 18_000),
                            snap: if i % 4 == 1 {
                                AdvSnap::ZeroDelta
                            } else {
                                AdvSnap::Fresh
                            },
                            reset,
                            switch_vrr_us: if campaign != 2 && i % 15 == 14 {
                                rng.range(5_700, 20_833) as u32
                            } else {
                                0
                            },
                            switch_vrr_alt_us: 0,
                            exit_mode: (i % 4) as u8,
                        });
                    }
                }
                _ => {
                    // Long prefix aiming to land right near resample / dilution edge before switch.
                    let base = rng.range(6_500, 11_000);
                    for i in 0..len {
                        let wait_us = if i == 3 || i == 5 {
                            base + rng.range(2_500, 6_000)
                        } else if rng.range(0, 9) == 0 {
                            rng.range(4_167, 5_600)
                        } else {
                            base
                        };
                        g.push(AdvStep {
                            wait_us,
                            snap: if rng.range(0, 7) == 0 {
                                AdvSnap::Stale
                            } else if rng.range(0, 9) == 0 {
                                AdvSnap::FalseAlarm
                            } else {
                                AdvSnap::Fresh
                            },
                            reset: AdvReset::None,
                            switch_vrr_us: 0,
                            switch_vrr_alt_us: 0,
                            exit_mode: 0,
                        });
                    }
                }
            }
            if campaign == 1 && !g.iter().any(|s| s.switch_vrr_us > 0) {
                let last = g.len() - 1;
                g[last].switch_vrr_us = rng.range(5_700, 20_833) as u32;
            }
            g
        }

        fn mutate_genome(rng: &mut SplitMix64, g: &mut Vec<AdvStep>, campaign: u8) {
            let n = g.len();
            if n == 0 {
                return;
            }
            match rng.range(0, 7) {
                0 => {
                    // Perturb one step's wait_us.
                    let i = rng.pick_usize(n);
                    g[i].wait_us = random_wait_us(rng);
                }
                1 => {
                    // Mutate snapshot kind (Fresh / Stale / ZeroDelta / FalseAlarm).
                    let i = rng.pick_usize(n);
                    g[i].snap = match rng.range(0, 3) {
                        0 => AdvSnap::Fresh,
                        1 => AdvSnap::Stale,
                        2 => AdvSnap::ZeroDelta,
                        _ => AdvSnap::FalseAlarm,
                    };
                }
                2 => {
                    // Mutate reset kind (None / InvalidateDisplay / ResetSession / ClearBackoff).
                    let i = rng.pick_usize(n);
                    g[i].reset = match rng.range(0, 3) {
                        0 => AdvReset::None,
                        1 => AdvReset::InvalidateDisplay,
                        2 => AdvReset::ResetSession,
                        _ => AdvReset::ClearBackoff,
                    };
                }
                3 => {
                    // Mutate switch placement / VRR period / exit mode.
                    let i = rng.pick_usize(n);
                    if campaign == 2 {
                        g[i].wait_us = rng.range(5_700, 20_000);
                    } else if g[i].switch_vrr_us > 0 && rng.range(0, 2) == 0 {
                        g[i].switch_vrr_us = 0;
                        g[i].switch_vrr_alt_us = 0;
                    } else {
                        g[i].switch_vrr_us = rng.range(5_700, 20_833) as u32;
                        g[i].switch_vrr_alt_us = if rng.range(0, 2) == 0 {
                            rng.range(5_700, 20_833) as u32
                        } else {
                            0
                        };
                        g[i].exit_mode = rng.range(0, 3) as u8;
                    }
                }
                4 => {
                    // Periodic motif stamp: repeats a 2..=6 step pattern across a slice (finds
                    // periodic spike, idle-gap, and stale-group attacks rapidly).
                    let motif_len = rng.range(2, 6.min(n as u64)) as usize;
                    let src = rng.pick_usize(n - motif_len + 1);
                    let motif: Vec<AdvStep> = g[src..src + motif_len].to_vec();
                    let dst = rng.pick_usize(n);
                    let max_span = (n - dst).max(1) as u64;
                    let span =
                        rng.range(motif_len.min(max_span as usize) as u64, max_span) as usize;
                    for k in 0..span.min(n - dst) {
                        g[dst + k] = motif[k % motif_len];
                    }
                }
                5 => {
                    // Inject a FalseAlarm -> fresh Confirm (+ optional reset) -> immediate switch
                    // pair at a random position (targets false-alarm recovery).
                    if n >= 3 {
                        let i = rng.pick_usize(n - 2);
                        g[i].wait_us = rng.range(11_000, 20_000);
                        g[i].snap = AdvSnap::FalseAlarm;
                        g[i].switch_vrr_us = 0;
                        g[i].switch_vrr_alt_us = 0;
                        g[i + 1].wait_us = rng.range(11_000, 20_000);
                        g[i + 1].snap = AdvSnap::Fresh;
                        g[i + 1].reset = match rng.range(0, 2) {
                            0 => AdvReset::None,
                            1 => AdvReset::InvalidateDisplay,
                            _ => AdvReset::ClearBackoff,
                        };
                        if campaign != 2 {
                            g[i + 1].switch_vrr_us = rng.range(5_700, 20_833) as u32;
                            g[i + 1].switch_vrr_alt_us = 0;
                            g[i + 1].exit_mode = rng.range(0, 3) as u8;
                        }
                    }
                }
                6 => {
                    // Shift phase: insert or delete one step to sweep resample/refill alignment.
                    if rng.range(0, 1) == 0 && n < 128 {
                        let i = rng.pick_usize(n);
                        let step = random_step(rng, campaign != 2);
                        g.insert(i, step);
                    } else if n > 8 {
                        let i = rng.pick_usize(n);
                        g.remove(i);
                    }
                }
                _ => {
                    // Fine-tune an existing switch's VRR period or wait near thresholds.
                    if let Some(s) = g.iter_mut().rev().find(|s| s.switch_vrr_us > 0) {
                        let delta = rng.range(0, 2_000) as i64 - 1_000;
                        s.switch_vrr_us =
                            (i64::from(s.switch_vrr_us) + delta).clamp(5_700, 20_833) as u32;
                    } else {
                        let i = rng.pick_usize(n);
                        let delta = rng.range(0, 2_000) as i64 - 1_000;
                        g[i].wait_us = (g[i].wait_us as i64 + delta).clamp(4_167, 220_000) as u64;
                    }
                }
            }
            if campaign == 1 && !g.iter().any(|s| s.switch_vrr_us > 0) {
                let last = g.len() - 1;
                g[last].switch_vrr_us = rng.range(5_700, 20_833) as u32;
            }
        }

        fn evaluate(genome: &[AdvStep], post_settle_check: bool) -> EvalSummary {
            let period_ticks = P240_TICKS as u64;
            let mut p = VrrPacer::new();
            p.set_nominal_for_test(Some(P240));
            let t0 = Instant::now();
            let mut now = t0;
            p.note_present(now);

            let mut r = 0u32;
            let mut pt = 1_000_000u64;
            let mut clk_t0 = t0;
            let mut clk_r0 = 0u32;
            let mut clk_pt0 = pt;
            let mut last_supplied: Option<DetailedCounts> = None;
            let mut req_times: Vec<Instant> = Vec::new();
            let mut win_start = 0usize;
            let mut max_in_1s = 0usize;
            let mut max_confirm_us = 0u64;
            let mut switches_tested = 0u32;
            let mut false_alarms_triggered = 0u32;
            let mut resets_applied = 0u32;

            let record_req = |now: Instant,
                              req_times: &mut Vec<Instant>,
                              win_start: &mut usize,
                              max_in_1s: &mut usize| {
                req_times.push(now);
                while now.saturating_duration_since(req_times[*win_start]) > Duration::from_secs(1)
                {
                    *win_start += 1;
                }
                let in_1s = req_times.len() - *win_start;
                if in_1s > *max_in_1s {
                    *max_in_1s = in_1s;
                }
                assert!(
                    in_1s <= PROBE_MAX_PER_SEC as usize,
                    "adversarial search broke 1 s rate cap: {in_1s} requests in <= 1 s (limit {PROBE_MAX_PER_SEC})"
                );
            };

            let advance_fixed_clock = |now: Instant,
                                       clk_t0: Instant,
                                       clk_r0: u32,
                                       clk_pt0: u64,
                                       r: &mut u32,
                                       pt: &mut u64| {
                let elapsed_ticks = now.saturating_duration_since(clk_t0).as_micros() as u64 * 10;
                let dr = (elapsed_ticks / period_ticks) as u32;
                let target_r = clk_r0.wrapping_add(dr);
                if target_r.wrapping_sub(*r) > 0 && target_r.wrapping_sub(*r) < u32::MAX / 2 {
                    *r = target_r;
                    *pt = clk_pt0 + u64::from(dr) * period_ticks;
                }
            };

            let run_vrr_switch = |p: &mut VrrPacer,
                                  now: &mut Instant,
                                  r: &mut u32,
                                  pt: &mut u64,
                                  vrr_us: u64,
                                  vrr_alt_us: u64,
                                  req_times: &mut Vec<Instant>,
                                  win_start: &mut usize,
                                  max_in_1s: &mut usize,
                                  limit: Duration|
             -> Duration {
                let sw_start = *now;
                let mut confirmed = None;
                for wake_idx in 1..=90u32 {
                    let w = if vrr_alt_us > 0 && wake_idx.is_multiple_of(2) {
                        vrr_alt_us
                    } else {
                        vrr_us
                    };
                    *now += Duration::from_micros(w);
                    *r = r.wrapping_add(1);
                    *pt += w * 10;
                    if p.on_signal_wake(*now) {
                        record_req(*now, req_times, win_start, max_in_1s);
                        if p.observe_stretch(
                            *now,
                            None,
                            Some(comp(u64::from(*r), *r, period_ticks, *pt)),
                            FREQ,
                        ) {
                            confirmed = Some(now.saturating_duration_since(sw_start));
                            p.note_present(*now);
                            break;
                        }
                    }
                    p.note_present(*now);
                }
                assert!(
                    confirmed.is_some_and(|d| d <= limit),
                    "adversarial search broke VRR confirm bound (vrr={vrr_us}/{vrr_alt_us} us, limit {limit:?}): got {confirmed:?}"
                );
                assert!(p.is_vrr_active());
                confirmed.unwrap()
            };

            for step in genome {
                now += Duration::from_micros(step.wait_us);
                if step.snap != AdvSnap::ZeroDelta {
                    advance_fixed_clock(now, clk_t0, clk_r0, clk_pt0, &mut r, &mut pt);
                }
                if p.on_signal_wake(now) {
                    record_req(now, &mut req_times, &mut win_start, &mut max_in_1s);
                    let snap = match step.snap {
                        AdvSnap::Fresh | AdvSnap::ZeroDelta => {
                            comp(u64::from(r), r, period_ticks, pt)
                        }
                        AdvSnap::Stale => {
                            last_supplied.unwrap_or_else(|| comp(u64::from(r), r, period_ticks, pt))
                        }
                        AdvSnap::FalseAlarm => {
                            // Inject a realistic false alarm (short-span transient stretched Jump,
                            // or ambiguous 1.10x delta on any other probe) that exercises Confirm
                            // without legitimately meeting the sustained VRR activation rule.
                            let short_jump = p.fixed_backoff.is_some_and(|b| {
                                b.pending_probe == Some(BackoffProbe::Jump)
                                    && b.follow_up != FollowUp::NominalJump
                                    && now.saturating_duration_since(b.last_sample.at)
                                        < FIXED_RESAMPLE / 2
                            });
                            let base_comp = p
                                .fixed_backoff
                                .and_then(|b| b.last_sample.comp)
                                .or_else(|| p.stretch_probe.and_then(|s| s.comp));
                            if short_jump {
                                false_alarms_triggered += 1;
                                if let Some(prev) = base_comp {
                                    r = prev.refreshes.wrapping_add(1);
                                    pt = prev.presented_time + 180_000;
                                } else {
                                    r = r.wrapping_add(1);
                                    pt += 180_000;
                                }
                                clk_t0 = now;
                                clk_r0 = r;
                                clk_pt0 = pt;
                                comp(u64::from(r), r, period_ticks, pt)
                            } else if let Some(prev) = base_comp {
                                false_alarms_triggered += 1;
                                // 45_834 ticks/refresh = 1.10x nominal: strictly in (1.05x, 1.15x].
                                let dr = r.wrapping_sub(prev.refreshes).clamp(1, 32);
                                r = prev.refreshes.wrapping_add(dr);
                                pt = prev.presented_time + u64::from(dr) * 45_834;
                                clk_t0 = now;
                                clk_r0 = r;
                                clk_pt0 = pt;
                                comp(u64::from(r), r, period_ticks, pt)
                            } else {
                                comp(u64::from(r), r, period_ticks, pt)
                            }
                        }
                    };
                    last_supplied = Some(snap);
                    assert!(
                        !p.observe_stretch(now, None, Some(snap), FREQ),
                        "adversarial fixed-rate prefix must not activate VRR"
                    );
                }
                p.note_present(now);

                match step.reset {
                    AdvReset::None => {}
                    AdvReset::InvalidateDisplay => {
                        resets_applied += 1;
                        p.invalidate_display();
                    }
                    AdvReset::ResetSession => {
                        resets_applied += 1;
                        p.reset_session();
                    }
                    AdvReset::ClearBackoff => {
                        resets_applied += 1;
                        p.clear_fixed_backoff();
                    }
                }

                if step.switch_vrr_us > 0 {
                    switches_tested += 1;
                    let d = run_vrr_switch(
                        &mut p,
                        &mut now,
                        &mut r,
                        &mut pt,
                        u64::from(step.switch_vrr_us),
                        u64::from(step.switch_vrr_alt_us),
                        &mut req_times,
                        &mut win_start,
                        &mut max_in_1s,
                        Duration::from_millis(330),
                    );
                    max_confirm_us = max_confirm_us.max(d.as_micros() as u64);

                    // Return from VRR to fixed 240 Hz via one of the four real exit paths so
                    // subsequent steps can exercise additional switches in the same run.
                    match step.exit_mode % 4 {
                        0 => {
                            p.invalidate_display();
                        }
                        1 => {
                            p.reset_session();
                            p.note_present(now);
                        }
                        2 => {
                            let s0 = comp(u64::from(r), r, period_ticks, pt);
                            p.note_burst_settled(Some(s0));
                            now += Duration::from_millis(200);
                            r = r.wrapping_add(48);
                            pt += 48 * period_ticks;
                            let s1 = comp(u64::from(r), r, period_ticks, pt);
                            p.finish_idle_recheck(now, Some(s1), FREQ);
                            assert!(!p.is_vrr_active());
                            p.note_present(now);
                        }
                        _ => {
                            let s0 = comp(u64::from(r), r, period_ticks, pt);
                            p.finish_active_recheck(now, None, Some(s0), FREQ);
                            for _ in 0..ACTIVE_FIXED_STREAK {
                                now += VRR_ACTIVE_RECHECK;
                                r = r.wrapping_add(60);
                                pt += 60 * period_ticks;
                                let s = comp(u64::from(r), r, period_ticks, pt);
                                p.finish_active_recheck(now, None, Some(s), FREQ);
                            }
                            assert!(!p.is_vrr_active());
                            p.note_present(now);
                        }
                    }
                    clk_t0 = now;
                    clk_r0 = r;
                    clk_pt0 = pt;
                    last_supplied = Some(comp(u64::from(r), r, period_ticks, pt));
                }
            }

            if post_settle_check {
                // Settle on steady 8 ms fixed-rate wakes: after 80 wakes (640 ms) the learned
                // range must have shrunk back to [8, 8] ms (catching monotonic range widening),
                // and after 220 wakes (1.76 s) ordinary credit is guaranteed to stay above the
                // reserve floor even immediately after a resample so 11 ms VRR confirms on wake 2.
                for wake_i in 0..220u32 {
                    now += Duration::from_millis(8);
                    r = r.wrapping_add(2);
                    pt += 2 * period_ticks;
                    if p.on_signal_wake(now) {
                        record_req(now, &mut req_times, &mut win_start, &mut max_in_1s);
                        let snap = comp(u64::from(r), r, period_ticks, pt);
                        assert!(!p.observe_stretch(now, None, Some(snap), FREQ));
                    }
                    p.note_present(now);
                    if wake_i == 79 {
                        assert_eq!(
                            p.fixed_backoff.and_then(|b| b.range),
                            Some((Duration::from_millis(8), Duration::from_millis(8))),
                            "adversarial search: range must shrink back to [8, 8] ms within 640 ms of steady 8 ms wakes"
                        );
                    }
                }
                switches_tested += 1;
                let d = run_vrr_switch(
                    &mut p,
                    &mut now,
                    &mut r,
                    &mut pt,
                    11_000,
                    0,
                    &mut req_times,
                    &mut win_start,
                    &mut max_in_1s,
                    Duration::from_millis(22),
                );
                max_confirm_us = max_confirm_us.max(d.as_micros() as u64);
            }

            EvalSummary {
                max_in_1s,
                total_reqs: req_times.len(),
                max_confirm_us,
                switches_tested,
                false_alarms_triggered,
                resets_applied,
            }
        }

        let mut rng = SplitMix64(0xAD7E_5A21_0009_2026);
        let mut best_in_1s = 0usize;
        let mut best_confirm_us = 0u64;
        let mut total_switches = 0u32;
        let mut total_false_alarms = 0u32;
        let mut total_resets = 0u32;

        // Campaign A: 240 random restarts x 80 hill-climbing steps maximizing 1 s request count.
        for restart in 0..240usize {
            let mut cur = make_genome(&mut rng, restart, 0);
            let mut cur_eval = evaluate(&cur, false);
            best_in_1s = best_in_1s.max(cur_eval.max_in_1s);
            best_confirm_us = best_confirm_us.max(cur_eval.max_confirm_us);
            total_switches += cur_eval.switches_tested;
            total_false_alarms += cur_eval.false_alarms_triggered;
            total_resets += cur_eval.resets_applied;

            for _ in 0..80usize {
                let mut cand = cur.clone();
                mutate_genome(&mut rng, &mut cand, 0);
                let cand_eval = evaluate(&cand, false);
                best_in_1s = best_in_1s.max(cand_eval.max_in_1s);
                best_confirm_us = best_confirm_us.max(cand_eval.max_confirm_us);
                total_switches += cand_eval.switches_tested;
                total_false_alarms += cand_eval.false_alarms_triggered;
                total_resets += cand_eval.resets_applied;
                if (cand_eval.max_in_1s, cand_eval.total_reqs)
                    >= (cur_eval.max_in_1s, cur_eval.total_reqs)
                {
                    cur = cand;
                    cur_eval = cand_eval;
                }
            }
        }

        // Campaign B: 240 random restarts x 80 hill-climbing steps maximizing VRR confirm latency.
        for restart in 0..240usize {
            let mut cur = make_genome(&mut rng, restart, 1);
            let mut cur_eval = evaluate(&cur, false);
            best_in_1s = best_in_1s.max(cur_eval.max_in_1s);
            best_confirm_us = best_confirm_us.max(cur_eval.max_confirm_us);
            total_switches += cur_eval.switches_tested;
            total_false_alarms += cur_eval.false_alarms_triggered;
            total_resets += cur_eval.resets_applied;

            for _ in 0..80usize {
                let mut cand = cur.clone();
                mutate_genome(&mut rng, &mut cand, 1);
                let cand_eval = evaluate(&cand, false);
                best_in_1s = best_in_1s.max(cand_eval.max_in_1s);
                best_confirm_us = best_confirm_us.max(cand_eval.max_confirm_us);
                total_switches += cand_eval.switches_tested;
                total_false_alarms += cand_eval.false_alarms_triggered;
                total_resets += cand_eval.resets_applied;
                if cand_eval.max_confirm_us >= cur_eval.max_confirm_us {
                    cur = cand;
                    cur_eval = cand_eval;
                }
            }
        }

        // Campaign C: 64 random restarts x 30 hill-climbing steps maximizing post-settle 11 ms
        // VRR confirmation latency after steady 8 ms wakes (catches monotonic widening).
        for restart in 0..64usize {
            let mut cur = make_genome(&mut rng, restart, 2);
            let mut cur_eval = evaluate(&cur, true);
            best_in_1s = best_in_1s.max(cur_eval.max_in_1s);
            total_switches += cur_eval.switches_tested;
            total_false_alarms += cur_eval.false_alarms_triggered;
            total_resets += cur_eval.resets_applied;

            for _ in 0..30usize {
                let mut cand = cur.clone();
                mutate_genome(&mut rng, &mut cand, 2);
                let cand_eval = evaluate(&cand, true);
                best_in_1s = best_in_1s.max(cand_eval.max_in_1s);
                total_switches += cand_eval.switches_tested;
                total_false_alarms += cand_eval.false_alarms_triggered;
                total_resets += cand_eval.resets_applied;
                if cand_eval.max_confirm_us >= cur_eval.max_confirm_us {
                    cur = cand;
                    cur_eval = cand_eval;
                }
            }
        }

        println!(
            "adversarial_search: best_in_1s={best_in_1s}/{PROBE_MAX_PER_SEC}, best_confirm_ms={:.3}, switches={total_switches}, false_alarms={total_false_alarms}, resets={total_resets}",
            best_confirm_us as f64 / 1000.0
        );

        // Sanity checks confirming the search actually drove the limiter and switch paths hard.
        assert!(
            best_in_1s == PROBE_MAX_PER_SEC as usize,
            "adversarial search must reach the tight 1 s cap {PROBE_MAX_PER_SEC}, only reached {best_in_1s}"
        );
        assert!(
            (280_000..=330_000).contains(&best_confirm_us),
            "adversarial search must stress VRR confirm latency near the bound (280..=330 ms), got {best_confirm_us} us"
        );
        assert!(total_switches > 5_000);
        assert!(total_false_alarms > 5_000);
        assert!(total_resets > 5_000);
    }
}
