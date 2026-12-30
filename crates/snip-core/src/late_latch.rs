//! Late latching for Window-mode hover springs: a hover frame is painted just before the
//! desktop compositor's next frame starts, not as soon as the window's swap chain can take
//! one, so the pointer it shows is as new as it can be when the compositor takes it
//! (`State::hover_latches` says when, `HOVER_LATCH_MARGIN` how early).
//!
//! The swap chain's frame signal comes right after the compositor took the previous frame,
//! early in the refresh. A frame painted then shows a pointer that is close to a refresh old
//! by the time the compositor composes it. Here the signal arms a high resolution timer for
//! the compositor's next frame less a margin ([`plan`]); the loop keeps handling messages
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
//! The timer ([`LatchTimer`]) also keeps the overlay's lens moments on time.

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

/// A margin wider than this share of the refresh gains too little for the risk: the frame
/// is painted at once.
pub(crate) const MAX_SHARE: f64 = 0.6;
/// Closer than this to the time a frame should be painted, it is painted at once: a timer
/// that short gains nothing.
const MIN_SLEEP: Duration = Duration::from_micros(250);
/// A latched frame this close to its time is due (the timer may wake a little early).
pub(crate) const DUE_SLACK: Duration = Duration::from_micros(150);
/// How far a monitor's refresh rate may be from the compositor's to count as the same.
const RATE_TOLERANCE: f64 = 0.03;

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

/// Fill the window's nominal rate cache during the startup or display-change warm-up.
pub(crate) fn warm_monitor_hz(
    cached: &mut Option<Option<f64>>,
    lookup: impl FnOnce() -> Option<f64>,
) {
    // A hidden window can have no rate yet. Let the first show try again.
    if cached.is_none() {
        *cached = lookup().map(Some);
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

    #[test]
    fn a_warmed_rate_is_ready_for_the_first_show_until_the_display_changes() {
        let mut cached = None;
        warm_monitor_hz(&mut cached, || Some(240.0));
        warm_monitor_hz(&mut cached, || panic!("already warmed"));
        assert_eq!(
            *cached.get_or_insert_with(|| panic!("on the key path")),
            Some(240.0)
        );
        cached = None;
        warm_monitor_hz(&mut cached, || Some(60.0));
        assert_eq!(cached, Some(Some(60.0)));
    }

    #[test]
    fn a_failed_early_rate_lookup_allows_the_normal_show_to_retry() {
        let mut cached = None;
        warm_monitor_hz(&mut cached, || None);
        assert_eq!(cached, None);
        assert_eq!(*cached.get_or_insert(Some(144.0)), Some(144.0));
        // A show that has already asked and failed keeps its usual cached answer.
        cached = Some(None);
        warm_monitor_hz(&mut cached, || panic!("the show already tried"));
        assert_eq!(cached, Some(None));
    }

    const P240: Duration = Duration::from_nanos(4_166_667);

    fn us(n: u64) -> Duration {
        Duration::from_micros(n)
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
    fn a_frame_is_painted_at_once_when_too_little_time_is_left() {
        let now = Instant::now();
        // The 1.5 ms margin can start in the past, too soon to sleep, or far enough
        // ahead to latch exactly that margin before the compositor's frame.
        for (target_us, expected) in [
            (1000, Plan::Now),
            (1600, Plan::Now),
            (1800, Plan::Latch { at: now + us(300) }),
            (4000, Plan::Latch { at: now + us(2500) }),
        ] {
            assert_eq!(
                plan(now, now + us(target_us), P240, us(1500)),
                expected,
                "target in {target_us} us"
            );
        }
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
