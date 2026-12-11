//! When the Win+Shift prefix also warms the overlay's first frame (`Overlay::prefix_warm`).
//!
//! Real use holds Win+Shift 51 to 500 ms (p50 179) before S, and an open after a pause is
//! slower: past the idle trim the first frame finds Direct2D's caches and the driver's
//! buffers given back and the graphics card asleep (real use, 2026-12-10, by time since
//! the previous capture: `total_ms` p50 6.7 under 15 s, 7.9 from 15 s to 2 min, 14.7 past
//! 10 min). So at the prefix, when nothing has drawn for [`QUIET`], Core paints the marks
//! layer's first frame off-screen once. Nothing is shown, and Win+Shift held again soon
//! after (it starts Windows' own shortcuts too) does nothing more.
//!
//! [`PrefixWarm`] applies these rules; it knows nothing of Direct3D, so they are tested
//! with plain values. On by default; `SNIP_PREFIX_WARM=0` (`off`, `false`) turns it off.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The environment variable that turns the warm-up off: `0`, `off` or `false`.
const SWITCH_VAR: &str = "SNIP_PREFIX_WARM";

/// Whether the prefix warms the first frame ([`SWITCH_VAR`]); read once.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::warm::switch_on(std::env::var(SWITCH_VAR).ok().as_deref()))
}

/// The environment variable that turns off the same warm-up for opens without the prefix
/// ([`cold_open_overlaps`]): `0`, `off` or `false`.
const COLD_SWITCH_VAR: &str = "SNIP_COLD_OPEN_WARM";

/// Whether opens without the prefix warm the first frame ([`COLD_SWITCH_VAR`]); read once.
pub(crate) fn cold_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::warm::switch_on(std::env::var(COLD_SWITCH_VAR).ok().as_deref()))
}

/// Whether an open the prefix did not lead (PrtScn, the tray, Home, a delayed snip) makes
/// its Desktop Duplication sessions first and paints the first frame ahead
/// ([`crate::overlay_window::Overlay::prefix_warm`]) while the sessions wait for the
/// compositor's first frame (about 5.5 ms, real use), which the freeze then takes from them.
/// Only for an open that shows the overlay, after the full-screen check found no
/// full-screen program in front (as the prefix's sessions), and only when the warm-ups are
/// on; [`PrefixWarm::on_prefix`] then says whether the renderer was quiet long enough.
pub(crate) fn cold_open_overlaps(
    enabled: bool,
    made_at_prefix: bool,
    opens_overlay: bool,
    full_screen_app: bool,
) -> bool {
    enabled && !made_at_prefix && opens_overlay && !full_screen_app
}

/// How long nothing must have drawn before the prefix warms: the first gap at which real
/// opens get slower (from 15 s on), past the idle trim's 10 s ([`crate::idle_trim::DELAY`]).
pub(crate) const QUIET: Duration = Duration::from_secs(15);

/// When the renderer last drew: a window that draws closed, or the last warm-up.
#[derive(Debug, Default)]
pub(crate) struct PrefixWarm {
    /// Something that draws is open or under way now.
    in_use: bool,
    /// When that last ended, or the last warm-up ran; `None` before either.
    last: Option<Instant>,
}

impl PrefixWarm {
    /// After each turn of Core's loop, as [`crate::idle_trim::IdleTrim::on_turn`] sees it.
    pub(crate) fn on_turn(&mut self, in_use: bool, now: impl FnOnce() -> Instant) {
        if self.in_use && !in_use {
            self.last = Some(now());
        }
        self.in_use = in_use;
    }

    /// The prefix came at `now`: true when the warm-up is to run now, which counts as
    /// drawing. Not while something draws, nor within [`QUIET`] of the last drawing.
    pub(crate) fn on_prefix(&mut self, now: Instant) -> bool {
        if self.in_use
            || self
                .last
                .is_some_and(|t| now.saturating_duration_since(t) < QUIET)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: u64) -> Instant {
        static BASE: OnceLock<Instant> = OnceLock::new();
        *BASE.get_or_init(Instant::now) + Duration::from_secs(s)
    }

    #[test]
    fn the_prefix_warms_after_a_quiet_spell_and_not_again_soon_after() {
        let mut w = PrefixWarm::default();
        // Nothing drawn since Core started (its own warm-up was long ago): warm.
        assert!(w.on_prefix(at(0)));
        // Win+Shift again (or auto-repeat), within 15 s: nothing more.
        assert!(!w.on_prefix(at(1)));
        assert!(!w.on_prefix(at(14)));
        assert!(w.on_prefix(at(15)));
    }

    #[test]
    fn only_an_overlay_open_without_the_prefixs_sessions_overlaps_the_freeze() {
        assert!(cold_open_overlaps(true, false, true, false));
        // Switched off, sessions from the prefix, PrtScn taking the whole screen at once
        // (no overlay), or a full-screen program in front: as before.
        assert!(!cold_open_overlaps(false, false, true, false));
        assert!(!cold_open_overlaps(true, true, true, false));
        assert!(!cold_open_overlaps(true, false, false, false));
        assert!(!cold_open_overlaps(true, false, true, true));
    }

    #[test]
    fn a_capture_counts_as_drawing_until_it_ends() {
        let mut w = PrefixWarm::default();
        w.on_turn(true, || at(100));
        // The overlay (or an editor, the toast...) is up: never warm.
        assert!(!w.on_prefix(at(200)));
        // Closed at 300 s: the next capture within 15 s finds everything warm.
        w.on_turn(false, || at(300));
        w.on_turn(false, || at(301));
        assert!(!w.on_prefix(at(310)));
        assert!(w.on_prefix(at(316)));
    }
}
