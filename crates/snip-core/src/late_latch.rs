//! Late latching for drags of the selection: a drag's frame is painted just before the
//! desktop compositor's next frame starts, not as soon as the window's swap chain can take
//! one, so the pointer it shows is as new as it can be when the compositor takes it.
//!
//! The swap chain's frame signal comes right after the compositor took the previous frame,
//! early in the refresh. A frame painted then shows a pointer that is close to a refresh old
//! by the time the compositor composes it (`cargo xtask smooth`: 4.8 to 5.8 ms
//! input to screen, p50, at 240 Hz). Here the signal arms a high resolution timer for the
//! compositor's next frame less a margin ([`plan`]); the loop keeps handling messages
//! meanwhile, and when the timer fires the pointer is sampled and the frame painted.
//!
//! The compositor's timing comes from the window's DirectComposition device
//! (`IDCompositionDevice::GetFrameStatistics`: the next frame's estimate and the rate),
//! the clock of the compositor that latches the frame. DWM's own timing
//! (`DwmGetCompositionTimingInfo`) only speaks for the whole desktop since Windows 8.1, and
//! DXGI's follows the primary monitor. The compositor makes one frame per cycle for every
//! display, so a window late latches only when its monitor refreshes at the compositor's
//! rate ([`rate_matches`]); on any other monitor its frames come as before.
//!
//! A frame that misses the compositor's frame it aimed at shows a refresh late, the skipped
//! refresh this is meant to avoid. Misses are read from the swap chain's frame statistics
//! after each frame of the drag ([`crate::frame_pacing::RefreshTally`]: the refreshes that
//! passed without a new frame): each one widens the margin, and refreshes that each showed
//! a new frame narrow it slowly ([`Margin::observe`]). A margin wider than [`MAX_SHARE`] of
//! the refresh leaves nothing to gain, and the frame is painted at once, as without late
//! latching. When misses still come, more than one in [`FALLBACK_ONE_IN`] over the last
//! [`FALLBACK_WINDOW`] refreshes, the drag's frames are painted at once for the rest of it.
//!
//! Off unless `SNIP_LATE_LATCH=1` is in the environment ([`enabled`]). Measured on a
//! 240 Hz monitor (`cargo xtask smooth`, on and off back to back, 2026-11-22): about
//! 1 ms less latency in slow drags, but 13 % of a large slow drag's refreshes went without
//! a frame (186 of 1403, against 1 of 1551 off): misses were then judged from when the next
//! frame signal came, which caught too few of them, so the margin never widened. Speed
//! here means no skipped refresh first; the second attempt (misses from the frame
//! statistics, and the fallback) is not measured yet.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tracing::warn;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateWaitableTimerExW,
    SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::core::PCWSTR;

use crate::frame_pacing::Stretch;

/// The environment variable that turns late latching on: `1`, `on` or `true`.
pub(crate) const SWITCH_VAR: &str = "SNIP_LATE_LATCH";

/// The margin never goes below this: the timer's wake-up, painting, presenting and the
/// graphics card's work all fit before the compositor's frame starts.
const MIN_MARGIN: Duration = Duration::from_micros(1200);
/// Added to the paint time's 95th percentile for the margin: the timer waking late and the
/// graphics card finishing the frame.
const PAINT_GUARD: Duration = Duration::from_millis(1);
/// What each missed refresh adds to the margin.
const MISS_STEP: Duration = Duration::from_micros(500);
/// What [`SHRINK_AFTER`] refreshes in a row that each showed a new frame take off the
/// margin again.
const SHRINK_STEP: Duration = Duration::from_micros(100);
/// A quarter of a second at 240 Hz.
const SHRINK_AFTER: u32 = 60;
/// The refreshes the fallback looks back over: a second at 240 Hz.
pub(crate) const FALLBACK_WINDOW: u32 = 240;
/// More than one missed refresh in this many over [`FALLBACK_WINDOW`] (so two in a second
/// at 240 Hz) and the rest of the drag paints at once.
pub(crate) const FALLBACK_ONE_IN: u32 = 200;
/// The most misses may add.
const MAX_EXTRA: Duration = Duration::from_millis(8);
/// A margin wider than this share of the refresh gains too little for the risk: the frame
/// is painted at once.
pub(crate) const MAX_SHARE: f64 = 0.6;
/// Closer than this to the time a frame should be painted, it is painted at once: a timer
/// that short gains nothing.
const MIN_SLEEP: Duration = Duration::from_micros(250);
/// A latched frame this close to its time is due (the timer may wake a little early).
pub(crate) const DUE_SLACK: Duration = Duration::from_micros(150);
/// How many of the last paint times the margin goes by.
const PAINT_SAMPLES: usize = 64;
/// How far a monitor's refresh rate may be from the compositor's to count as the same.
const RATE_TOLERANCE: f64 = 0.03;

/// Whether late latching is on: only when [`SWITCH_VAR`] says `1`, `on` or `true`. Read
/// once.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_allows(std::env::var(SWITCH_VAR).ok().as_deref());
        if on {
            warn!("overlay: late latching is on ({SWITCH_VAR})");
        }
        on
    })
}

/// Whether the switch's value (`None` when unset) turns late latching on.
fn switch_allows(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
    })
}

/// The first of the compositor's frames after `now`, given one at `next` (an estimate,
/// possibly past, possibly more than a frame away) and its `period`. `None` when `next` is
/// more than 64 frames from `now` or the period is zero: the estimate means nothing then.
pub(crate) fn upcoming(next: Instant, period: Duration, now: Instant) -> Option<Instant> {
    let p = period.as_nanos() as i128;
    if p == 0 {
        return None;
    }
    let d = if next >= now {
        (next - now).as_nanos() as i128
    } else {
        -((now - next).as_nanos() as i128)
    };
    if d.abs() > 64 * p {
        return None;
    }
    let mut ahead = d.rem_euclid(p);
    if ahead == 0 {
        ahead = p;
    }
    now.checked_add(Duration::from_nanos(u64::try_from(ahead).ok()?))
}

/// What a frame-driven window does with its frame signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Paint now, as without late latching.
    Now,
    /// Paint `at`, for the compositor's next frame.
    Latch { at: Instant },
}

/// When to paint the frame for the compositor's frame at `target` (the first after `now`,
/// from [`upcoming`]), `margin` before it. At once when the margin is wider than
/// [`MAX_SHARE`] of the `period`, or when its time is less than [`MIN_SLEEP`] away (the
/// signal came late in the refresh).
pub(crate) fn plan(now: Instant, target: Instant, period: Duration, margin: Duration) -> Plan {
    if margin.as_secs_f64() > MAX_SHARE * period.as_secs_f64() {
        return Plan::Now;
    }
    match target.checked_sub(margin) {
        Some(at) if at >= now + MIN_SLEEP => Plan::Latch { at },
        _ => Plan::Now,
    }
}

/// Whether a monitor refreshing at `monitor_hz` follows a compositor that makes a frame
/// every `period`.
pub(crate) fn rate_matches(monitor_hz: f64, period: Duration) -> bool {
    let secs = period.as_secs_f64();
    if secs <= 0.0 || monitor_hz <= 0.0 {
        return false;
    }
    let compositor_hz = 1.0 / secs;
    ((monitor_hz - compositor_hz) / compositor_hz).abs() <= RATE_TOLERANCE
}

/// The margin before the compositor's frame at which a late-latched frame is painted: the
/// paint time's 95th percentile (of the last [`PAINT_SAMPLES`] frames of drags) plus
/// [`PAINT_GUARD`], never less than [`MIN_MARGIN`], plus what misses added. Each missed
/// refresh adds [`MISS_STEP`]; [`SHRINK_AFTER`] refreshes in a row that each showed a new
/// frame take [`SHRINK_STEP`] off ([`Margin::observe`]). Each drag starts with half of what
/// misses added in the drags before, so a margin that grew too wide to latch at all
/// ([`MAX_SHARE`]) comes back.
///
/// It also gives up for the rest of a drag ([`Margin::gave_up`]) once more than one refresh
/// in [`FALLBACK_ONE_IN`] of the last [`FALLBACK_WINDOW`] missed.
#[derive(Debug, Clone, Default)]
pub(crate) struct Margin {
    extra: Duration,
    made_in_a_row: u32,
    paints: Vec<Duration>,
    /// Where the next paint time goes once [`PAINT_SAMPLES`] are kept.
    next_slot: usize,
    /// The stretches observed over the last [`FALLBACK_WINDOW`] refreshes, oldest first,
    /// and their refreshes and misses added up.
    recent: VecDeque<Stretch>,
    recent_refreshes: u32,
    recent_missed: u32,
    /// The misses came too often: this drag paints at once.
    given_up: bool,
    /// This drag's late-latched frames, and the refreshes it missed while late latching.
    pub(crate) latched: u32,
    pub(crate) missed: u32,
}

impl Margin {
    /// The margin now.
    pub(crate) fn get(&self) -> Duration {
        let paint = self.paint_p95().map_or(Duration::ZERO, |p| p + PAINT_GUARD);
        paint.max(MIN_MARGIN) + self.extra
    }

    /// The 95th percentile of the paint times kept, by nearest rank; `None` before the
    /// first.
    fn paint_p95(&self) -> Option<Duration> {
        let mut sorted = self.paints.clone();
        sorted.sort_unstable();
        let rank = (sorted.len() * 95).div_ceil(100).max(1);
        sorted.get(rank - 1).copied()
    }

    /// Keeps the time a drag's frame took to paint and present.
    pub(crate) fn record_paint(&mut self, took: Duration) {
        if self.paints.len() < PAINT_SAMPLES {
            self.paints.push(took);
        } else if let Some(slot) = self.paints.get_mut(self.next_slot) {
            *slot = took;
        }
        self.next_slot = (self.next_slot + 1) % PAINT_SAMPLES;
    }

    /// A late-latched frame was presented.
    pub(crate) fn latched(&mut self) {
        self.latched = self.latched.saturating_add(1);
    }

    /// What the swap chain's frame statistics said after a frame of a late-latched drag
    /// (from [`crate::frame_pacing::RefreshTally::push`]): missed refreshes widen the
    /// margin, refreshes that each showed a new frame narrow it slowly, and too many misses
    /// of late give up for the rest of the drag. Nothing changes once it has given up.
    pub(crate) fn observe(&mut self, stretch: Stretch) {
        if self.given_up {
            return;
        }
        self.recent.push_back(stretch);
        self.recent_refreshes = self.recent_refreshes.saturating_add(stretch.refreshes);
        self.recent_missed = self.recent_missed.saturating_add(stretch.missed);
        while let Some(old) = self.recent.front().copied()
            && self.recent_refreshes.saturating_sub(old.refreshes) >= FALLBACK_WINDOW
        {
            self.recent.pop_front();
            self.recent_refreshes = self.recent_refreshes.saturating_sub(old.refreshes);
            self.recent_missed = self.recent_missed.saturating_sub(old.missed);
        }
        if stretch.missed > 0 {
            self.widen(stretch.missed);
        } else {
            for _ in 0..stretch.refreshes.min(SHRINK_AFTER) {
                self.made();
            }
        }
        if u64::from(self.recent_missed) * u64::from(FALLBACK_ONE_IN) > u64::from(FALLBACK_WINDOW) {
            self.given_up = true;
        }
    }

    /// Whether this drag gave up late latching ([`Margin::observe`]): its frames paint at
    /// once.
    pub(crate) fn gave_up(&self) -> bool {
        self.given_up
    }

    /// A refresh showed a new frame.
    fn made(&mut self) {
        self.made_in_a_row += 1;
        if self.made_in_a_row >= SHRINK_AFTER {
            self.made_in_a_row = 0;
            self.extra = self.extra.saturating_sub(SHRINK_STEP);
        }
    }

    /// `missed` refreshes showed no new frame.
    fn widen(&mut self, missed: u32) {
        self.missed = self.missed.saturating_add(missed);
        self.made_in_a_row = 0;
        self.extra = (self.extra + MISS_STEP.saturating_mul(missed)).min(MAX_EXTRA);
    }

    /// A drag starts: its counts from zero, half of what misses added before, and late
    /// latching tried again.
    pub(crate) fn begin_drag(&mut self) {
        self.latched = 0;
        self.missed = 0;
        self.made_in_a_row = 0;
        self.extra /= 2;
        self.recent.clear();
        self.recent_refreshes = 0;
        self.recent_missed = 0;
        self.given_up = false;
    }
}

/// The high resolution waitable timer a late-latched frame waits for, in the loop's wait
/// with the messages and the frame signals (`CreateWaitableTimerExW` with
/// `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`, Windows 10 1803 and later; a plain timer wakes
/// up to a millisecond or more late). The overlay's lens keeps one too, for its moments.
pub(crate) struct LatchTimer {
    handle: HANDLE,
    /// When it fires, while it is armed.
    armed: Option<Instant>,
}

impl LatchTimer {
    /// A new timer, not armed; `None` (late latching then stays off) if Windows cannot make
    /// a high resolution one.
    pub(crate) fn new() -> Option<LatchTimer> {
        // SAFETY: plain call; an unnamed timer with default security.
        let made = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        };
        match made {
            Ok(handle) => Some(LatchTimer {
                handle,
                armed: None,
            }),
            Err(e) => {
                warn!("overlay: no high resolution timer: CreateWaitableTimerExW: {e}");
                None
            }
        }
    }

    /// The handle to wait on; waiting takes the signal.
    pub(crate) fn handle(&self) -> HANDLE {
        self.handle
    }

    /// When it fires, while it is armed.
    pub(crate) fn armed(&self) -> Option<Instant> {
        self.armed
    }

    /// Fires once at `at` (at once if that is past), instead of when it was armed for;
    /// not armed if Windows refuses.
    pub(crate) fn arm(&mut self, at: Instant) {
        if self.armed == Some(at) {
            return;
        }
        // Rearming leaves a signal that was not waited for; it would wake the loop early.
        // SAFETY: our own timer; a zero timeout never blocks.
        let _ = unsafe { WaitForSingleObject(self.handle, 0) };
        // Relative, in 100 ns units: negative. At least one unit.
        let ticks = at.saturating_duration_since(Instant::now()).as_nanos() / 100;
        let due = -(i64::try_from(ticks).unwrap_or(i64::MAX).max(1));
        // SAFETY: our own timer; `due` outlives the call; no completion routine.
        match unsafe { SetWaitableTimer(self.handle, &due, 0, None, None, false) } {
            Ok(()) => self.armed = Some(at),
            Err(e) => {
                warn!("overlay: SetWaitableTimer: {e}");
                self.armed = None;
            }
        }
    }

    /// The loop's wait took its signal: it is no longer armed.
    pub(crate) fn fired(&mut self) {
        self.armed = None;
    }

    /// Fires no more.
    pub(crate) fn disarm(&mut self) {
        if self.armed.take().is_some() {
            // SAFETY: our own timer.
            let _ = unsafe { CancelWaitableTimer(self.handle) };
        }
    }
}

impl Drop for LatchTimer {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateWaitableTimerExW and is closed once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// The refresh rate of the monitor that holds most of `hwnd`, in hertz (its display mode,
/// `EnumDisplaySettingsW`); `None` when Windows cannot say.
pub(crate) fn monitor_hz(hwnd: HWND) -> Option<f64> {
    // SAFETY: plain calls; `info` and `mode` are live locals with their sizes set.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: size_of::<MONITORINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            return None;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !EnumDisplaySettingsW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
        .as_bool()
        {
            return None;
        }
        // 0 and 1 stand for the hardware's default rate, which Windows does not tell.
        (mode.dmDisplayFrequency > 1).then_some(f64::from(mode.dmDisplayFrequency))
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::WAIT_OBJECT_0;

    use super::*;

    const P240: Duration = Duration::from_nanos(4_166_667);

    fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    #[test]
    fn the_switch_turns_it_on_only_when_asked() {
        assert!(!switch_allows(None));
        assert!(!switch_allows(Some("")));
        for off in ["0", "off", "false"] {
            assert!(!switch_allows(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "True"] {
            assert!(switch_allows(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn the_upcoming_frame_is_the_first_after_now_on_the_compositors_grid() {
        let now = Instant::now() + Duration::from_secs(1);
        // An estimate within the frame to come.
        assert_eq!(upcoming(now + us(3000), P240, now), Some(now + us(3000)));
        // A stale estimate, two frames past: the grid goes on from it.
        let past = now - P240 * 2 + us(500);
        assert_eq!(upcoming(past, P240, now), Some(now + us(500)));
        // An estimate a frame too far (the frame after next, or its display time): folded
        // back onto the frame to come.
        assert_eq!(
            upcoming(now + P240 + us(700), P240, now),
            Some(now + us(700))
        );
        // A frame starting just now is gone: the next one counts.
        assert_eq!(upcoming(now, P240, now), Some(now + P240));
        // Nonsense.
        assert_eq!(upcoming(now + P240 * 100, P240, now), None);
        assert_eq!(upcoming(now, Duration::ZERO, now), None);
    }

    #[test]
    fn a_frame_is_planned_its_margin_before_the_compositors_frame() {
        let now = Instant::now();
        let target = now + us(4000);
        assert_eq!(
            plan(now, target, P240, us(1500)),
            Plan::Latch { at: now + us(2500) }
        );
    }

    #[test]
    fn a_frame_is_painted_at_once_when_too_little_time_is_left() {
        let now = Instant::now();
        // The signal came late: the margin starts before now, or too close to it.
        assert_eq!(plan(now, now + us(1000), P240, us(1500)), Plan::Now);
        assert_eq!(plan(now, now + us(1600), P240, us(1500)), Plan::Now);
        assert!(matches!(
            plan(now, now + us(1800), P240, us(1500)),
            Plan::Latch { .. }
        ));
    }

    #[test]
    fn a_margin_beyond_its_share_of_the_refresh_paints_at_once() {
        let now = Instant::now();
        let target = now + P240;
        // 60 % of 4.17 ms is 2.5 ms.
        assert!(matches!(
            plan(now, target, P240, us(2400)),
            Plan::Latch { .. }
        ));
        assert_eq!(plan(now, target, P240, us(2600)), Plan::Now);
        // At 60 Hz the same margin is fine.
        let p60 = Duration::from_nanos(16_666_667);
        assert!(matches!(
            plan(now, now + p60, p60, us(2600)),
            Plan::Latch { .. }
        ));
    }

    #[test]
    fn rates_match_within_three_percent() {
        assert!(rate_matches(240.0, P240));
        assert!(rate_matches(239.0, P240));
        assert!(!rate_matches(144.0, P240));
        assert!(!rate_matches(60.0, P240));
        assert!(rate_matches(60.0, Duration::from_nanos(16_683_350)));
        assert!(!rate_matches(0.0, P240));
        assert!(!rate_matches(240.0, Duration::ZERO));
    }

    #[test]
    fn the_margin_starts_at_its_floor_and_follows_the_paint_time() {
        let mut m = Margin::default();
        assert_eq!(m.get(), MIN_MARGIN);
        // Cheap frames: the floor stays.
        for _ in 0..20 {
            m.record_paint(us(100));
        }
        assert_eq!(m.get(), MIN_MARGIN);
        // Dearer frames: p95 plus the guard.
        for _ in 0..PAINT_SAMPLES {
            m.record_paint(us(900));
        }
        assert_eq!(m.get(), us(1900));
        // Only the last samples count.
        for _ in 0..PAINT_SAMPLES {
            m.record_paint(us(400));
        }
        assert_eq!(m.get(), us(1400));
    }

    #[test]
    fn the_paint_percentile_ignores_the_rare_slow_frame() {
        let mut m = Margin::default();
        for i in 0..PAINT_SAMPLES as u64 {
            // Two slow frames in 64: under the 95th percentile.
            m.record_paint(if i < 2 { us(5000) } else { us(500) });
        }
        assert_eq!(m.get(), us(1500));
    }

    /// What a tally says after a frame: `refreshes` passed, `missed` of them without one.
    fn stretch(refreshes: u32, missed: u32) -> Stretch {
        Stretch { refreshes, missed }
    }

    /// `n` refreshes, each with a new frame, one sample each.
    fn smooth(m: &mut Margin, n: u32) {
        for _ in 0..n {
            m.observe(stretch(1, 0));
        }
    }

    #[test]
    fn misses_widen_the_margin_and_refreshes_with_frames_narrow_it_slowly() {
        let mut m = Margin::default();
        // A frame shown a refresh late: one missed.
        m.observe(stretch(2, 1));
        assert_eq!(m.get(), MIN_MARGIN + MISS_STEP);
        assert_eq!(m.missed, 1);
        // Fewer than SHRINK_AFTER refreshes in a row change nothing.
        smooth(&mut m, SHRINK_AFTER - 1);
        assert_eq!(m.get(), MIN_MARGIN + MISS_STEP);
        smooth(&mut m, 1);
        assert_eq!(m.get(), MIN_MARGIN + MISS_STEP - SHRINK_STEP);
        // A sample further apart counts every refresh it passed.
        m.observe(stretch(SHRINK_AFTER, 0));
        assert_eq!(m.get(), MIN_MARGIN + MISS_STEP - SHRINK_STEP * 2);
        assert!(!m.gave_up());
        // Never narrower than the floor.
        smooth(&mut m, SHRINK_AFTER * 100);
        assert_eq!(m.get(), MIN_MARGIN);
    }

    #[test]
    fn misses_that_keep_coming_give_up_for_the_rest_of_the_drag() {
        let mut m = Margin::default();
        // One miss in a second's refreshes is tolerated, again and again.
        for _ in 0..3 {
            m.observe(stretch(2, 1));
            smooth(&mut m, FALLBACK_WINDOW);
        }
        assert!(!m.gave_up());
        // Two within the last FALLBACK_WINDOW refreshes are too many.
        m.observe(stretch(2, 1));
        smooth(&mut m, FALLBACK_WINDOW - 10);
        m.observe(stretch(2, 1));
        assert!(m.gave_up());
        // Given up, nothing changes until the next drag, which tries again.
        let margin = m.get();
        m.observe(stretch(5, 4));
        assert_eq!((m.get(), m.gave_up()), (margin, true));
        m.begin_drag();
        assert!(!m.gave_up());
        assert_eq!(m.missed, 0);
        m.observe(stretch(2, 1));
        assert!(!m.gave_up());
    }

    #[test]
    fn misses_add_a_bounded_amount() {
        let mut m = Margin::default();
        m.observe(stretch(1000, 1000));
        assert_eq!(m.get(), MIN_MARGIN + MAX_EXTRA);
    }

    #[test]
    fn a_margin_that_stopped_late_latching_comes_back_over_drags() {
        let mut m = Margin::default();
        m.observe(stretch(5, 4));
        // 1.2 + 2 ms: past 60 % of a 240 Hz refresh, every frame paints at once.
        let now = Instant::now();
        assert_eq!(plan(now, now + P240, P240, m.get()), Plan::Now);
        m.begin_drag();
        assert_eq!((m.latched, m.missed), (0, 0));
        assert_eq!(m.get(), MIN_MARGIN + us(1000));
        assert!(matches!(
            plan(now, now + P240, P240, m.get()),
            Plan::Latch { .. }
        ));
    }

    #[test]
    fn a_timer_fires_when_armed_and_can_be_disarmed() {
        let Some(mut t) = LatchTimer::new() else {
            // Windows before 1803: late latching stays off.
            return;
        };
        let h = t.handle();
        // SAFETY: the timer's live handle; the waits are bounded.
        let wait = |ms| unsafe { WaitForSingleObject(h, ms) };
        t.arm(Instant::now() + us(2000));
        assert!(t.armed().is_some());
        assert_eq!(wait(1000), WAIT_OBJECT_0);
        // Fired once, then not again.
        assert_ne!(wait(20), WAIT_OBJECT_0);
        t.arm(Instant::now() + Duration::from_millis(50));
        t.disarm();
        assert_eq!(t.armed(), None);
        assert_ne!(wait(100), WAIT_OBJECT_0);
    }
}
