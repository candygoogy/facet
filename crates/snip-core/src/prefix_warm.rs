//! When the Win+Shift prefix also warms the overlay's first frame (`Overlay::prefix_warm`).
//!
//! Real use holds Win+Shift 51 to 500 ms (p50 179) before S, and an open after a pause is
//! slower: past the idle trim the first frame finds Direct2D's caches and the driver's
//! buffers given back and the graphics card asleep (real use, 2026-12-10, by time since
//! the previous capture: `total_ms` p50 6.7 under 15 s, 7.9 from 15 s to 2 min, 14.7 past
//! 10 min). So at the prefix, after a trim or [`QUIET`] without drawing, Core paints the marks
//! layer's first frame off-screen once. Nothing is shown, and Win+Shift held again soon
//! after (it starts Windows' own shortcuts too) does nothing more.
//!
//! [`PrefixWarm`] applies these rules; it knows nothing of Direct3D, so they are tested
//! with plain values.

use std::time::{Duration, Instant};

/// Whether an open the prefix did not warm (PrtScn, the tray, Home, a delayed snip, or
/// Win+Shift+S over a full-screen app where `Win+Shift` skipped Desktop Duplication on
/// purpose) makes its Desktop Duplication sessions first and paints the first frame ahead
/// ([`crate::overlay_window::Overlay::prefix_warm`]) while the sessions wait for the
/// compositor's first frame (about 5.5 ms, real use), which the freeze then takes from them.
/// Only for an open that shows the overlay; [`PrefixWarm::on_prefix`] then says whether the
/// renderer was quiet long enough. Over a full-screen app this runs only after the final key
/// (never on `Win+Shift`), when Desktop Duplication is opening anyway.
/// The user's screen session of 2026-12-11 (`--trigger uri --pause-s 20`, 2x2 interleaved,
/// 8 runs each): Core's `shown_ms` p50 7.39 / 7.79 ms this way against 8.28 / 8.73 ms.
pub(crate) fn cold_open_overlaps(
    made_at_prefix: bool,
    opens_overlay: bool,
    _full_screen_app: bool,
) -> bool {
    !made_at_prefix && opens_overlay
}

/// How long nothing must have drawn before the prefix warms: the first gap at which real
/// opens get slower (from 15 s on), past the idle trim's 10 s ([`crate::idle_trim::DELAY`]).
pub(crate) const QUIET: Duration = Duration::from_secs(15);

/// When the renderer last drew: a window that draws closed, or the last warm-up.
#[derive(Debug, Default)]
pub(crate) struct PrefixWarm {
    /// Something that draws is open or under way now.
    in_use: bool,
    /// When that last ended, or the last warm-up ran; `None` at startup and after a trim.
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
    use std::sync::OnceLock;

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
        assert!(cold_open_overlaps(false, true, false));
        // Sessions from the prefix, or PrtScn taking the whole screen at once (no overlay):
        // no overlap needed.
        assert!(!cold_open_overlaps(true, true, false));
        assert!(!cold_open_overlaps(false, false, false));
        assert!(!cold_open_overlaps(false, false, true));
    }

    #[test]
    fn cold_open_overlaps_during_full_screen_app_freeze() {
        // Over a full-screen app, Win+Shift skips Desktop Duplication, so the capture key
        // itself always opens a cold duplication session and waits ~5 ms for its first frame.
        // Overlapping `prefix_warm` inside that freeze wait disturbs nothing on Win+Shift
        // and warms Direct2D/marks residency before Frame 1.
        assert!(cold_open_overlaps(false, true, true));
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
