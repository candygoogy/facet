//! When the Desktop Duplication sessions made ahead of the screenshot key live
//! (`snip_capture::WarmDuplication`).
//!
//! The keyboard hook reports Win and Shift held alone, the start of Win+Shift+S
//! (`HookEvent::Prefix`). Core then makes the sessions, so that when S comes the freeze only
//! takes a frame. They cost graphics memory and a copy of each screen change while they exist,
//! and Win+Shift also starts Windows' own shortcuts (Win+Shift+arrow...), so they are dropped
//! as soon as they are unlikely to be used: when the keys are let go without S, after
//! [`LIFE`], when the display or the session changes, and when a trigger takes or skips them.
//! [`Warm`] keeps them and applies these rules; it knows nothing of Direct3D, so the rules are
//! tested with plain values.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The longest sessions made ahead are kept: Win+Shift held longer is not on its way to S.
pub(crate) const LIFE: Duration = Duration::from_secs(2);

/// The environment variable that turns the sessions made ahead off: `0`, `off` or `false`.
pub(crate) const SWITCH_VAR: &str = "SNIP_WARM_DUPLICATION";

/// Whether sessions are made ahead ([`SWITCH_VAR`]); read once.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(std::env::var(SWITCH_VAR).ok().as_deref()))
}

/// On unless the variable says off.
pub(crate) fn switch_on(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        let v = v.trim();
        v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false")
    })
}

/// Why sessions made ahead were dropped, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DropReason {
    /// The keys were let go, or another key joined them, without the capture key.
    Released,
    /// Kept for [`LIFE`] without being used.
    Expired,
    /// The display, the session or power changed: the sessions may be for monitors or a
    /// desktop that are gone.
    Changed,
    /// A trigger that does not freeze (or cannot now) came.
    Unused,
}

/// What is kept ahead of a capture, `T` being the sessions, with when it was made.
#[derive(Debug)]
pub(crate) struct Warm<T> {
    kept: Option<(T, Instant)>,
}

impl<T> Default for Warm<T> {
    fn default() -> Self {
        Warm { kept: None }
    }
}

impl<T> Warm<T> {
    /// The prefix started: makes the sessions with `make` when `allowed` and none are kept
    /// (an auto-repeat or a second report keeps the ones there). `make` gives `None` when
    /// it made nothing. True when something was made.
    pub(crate) fn on_held(
        &mut self,
        allowed: bool,
        now: Instant,
        make: impl FnOnce() -> Option<T>,
    ) -> bool {
        if !allowed || self.kept.is_some() {
            return false;
        }
        self.kept = make().map(|t| (t, now));
        self.kept.is_some()
    }

    /// Drops what is kept; with it, how long it was kept.
    pub(crate) fn drop_all(&mut self, now: Instant) -> Option<Duration> {
        self.kept
            .take()
            .map(|(_, made)| now.saturating_duration_since(made))
    }

    /// Drops what is kept if it is [`LIFE`] old at `now`; with it, how long it was kept.
    /// Timers can fire early: what is younger stays.
    pub(crate) fn on_tick(&mut self, now: Instant) -> Option<Duration> {
        let made = self.kept.as_ref()?.1;
        if now.saturating_duration_since(made) < LIFE {
            return None;
        }
        self.drop_all(now)
    }

    /// Takes what is kept, for the capture that uses it, whatever its age: the sessions are
    /// still good, and better than none.
    pub(crate) fn take(&mut self) -> Option<T> {
        self.kept.take().map(|(t, _)| t)
    }

    /// When what is kept is [`LIFE`] old; `None` when nothing is kept.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.kept.as_ref().map(|(_, made)| *made + LIFE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Instant {
        // One base for every test value; only differences matter.
        static BASE: OnceLock<Instant> = OnceLock::new();
        *BASE.get_or_init(Instant::now) + Duration::from_millis(ms)
    }

    #[test]
    fn the_prefix_makes_sessions_and_the_capture_key_takes_them() {
        let mut w = Warm::default();
        assert!(w.on_held(true, at(0), || Some("sessions")));
        assert_eq!(w.deadline(), Some(at(0) + LIFE));
        assert_eq!(w.take(), Some("sessions"));
        // Used once: nothing for the next capture, nothing left to drop.
        assert_eq!(w.take(), None);
        assert_eq!(w.drop_all(at(10)), None);
        assert_eq!(w.deadline(), None);
    }

    #[test]
    fn letting_go_without_the_key_drops_them() {
        let mut w = Warm::default();
        w.on_held(true, at(0), || Some(1));
        assert_eq!(w.drop_all(at(150)), Some(Duration::from_millis(150)));
        assert_eq!(w.take(), None);
    }

    #[test]
    fn they_expire_after_their_life_and_not_before() {
        let mut w = Warm::default();
        w.on_held(true, at(0), || Some(1));
        // An early timer leaves them.
        assert_eq!(w.on_tick(at(1990)), None);
        assert_eq!(w.on_tick(at(2000)), Some(LIFE));
        assert_eq!(w.take(), None);
        // A tick with nothing kept does nothing.
        assert_eq!(w.on_tick(at(5000)), None);
    }

    #[test]
    fn nothing_is_made_when_not_allowed_or_already_kept() {
        let mut w: Warm<u32> = Warm::default();
        assert!(!w.on_held(false, at(0), || panic!("made while not allowed")));
        assert_eq!(w.take(), None);
        w.on_held(true, at(0), || Some(1));
        // A second report (the hook re-installed, Shift auto-repeating) keeps the first,
        // and its age.
        assert!(!w.on_held(true, at(500), || panic!("made twice")));
        assert_eq!(w.deadline(), Some(at(0) + LIFE));
    }

    #[test]
    fn a_failed_make_keeps_nothing() {
        // No monitor's session could be made: today's path, and a later prefix tries again.
        let mut w: Warm<u32> = Warm::default();
        assert!(!w.on_held(true, at(0), || None));
        assert_eq!(w.deadline(), None);
        assert!(w.on_held(true, at(100), || Some(2)));
    }

    #[test]
    fn the_switch_is_on_unless_it_says_off() {
        assert!(switch_on(None));
        assert!(switch_on(Some("1")));
        assert!(switch_on(Some("")));
        for off in ["0", "off", "OFF", "false", " False "] {
            assert!(!switch_on(Some(off)), "{off:?}");
        }
    }
}
