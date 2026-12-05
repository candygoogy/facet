//! When the renderer gives back the memory it keeps between drawings (`Renderer::trim_idle`).
//!
//! Direct2D keeps what it made for the last drawings (intermediate bitmaps, the glyph cache)
//! and the graphics driver keeps buffers for the device's next work; together about 12 MB
//! of Core's idle memory after the start-up warm-up (2026-12-03), more after a capture.
//! They are given back once nothing has been drawn for [`DELAY`]: after the start-up
//! warm-up, and after the overlay, an editor, the corner card, the toast or the tray menu
//! closed. Drawing them again costs the next opening nothing measurable (the warm-up's
//! drawing after a trim: 6.9 ms against 7.6 ms without). What the warm-up is for stays:
//! the effects' shaders and the bars' shadows are not part of it.
//!
//! [`IdleTrim`] applies these rules; it knows nothing of Direct3D, so they are tested with
//! plain values. Off unless `SNIP_IDLE_TRIM=1`: whether the next capture after a pause pays
//! for it waits for an on-screen bench (`xtask bench --gap-seconds 15`).

use std::sync::OnceLock;
use std::time::Duration;

/// The environment variable that turns the idle trim on: any value but `0`, `off` or `false`.
const SWITCH_VAR: &str = "SNIP_IDLE_TRIM";

/// Whether the renderer's memory is given back when idle ([`SWITCH_VAR`]); read once.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switched_on(std::env::var(SWITCH_VAR).ok().as_deref()))
}

/// Off unless the variable is set to something other than off.
fn switched_on(value: Option<&str>) -> bool {
    value.is_some() && crate::warm::switch_on(value)
}

/// How long nothing has to be drawn before the renderer's memory is given back: captures
/// taken in a row keep it.
pub(crate) const DELAY: Duration = Duration::from_secs(10);

/// What to do with the timer that runs out [`DELAY`] after the last drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Timer {
    /// Set it (again from now).
    Set,
    /// Kill it: something is drawn again.
    Kill,
    /// Leave it as it is.
    Keep,
}

/// Whether the renderer drew since it last gave its memory back, and whether the timer runs.
#[derive(Debug)]
pub(crate) struct IdleTrim {
    /// Drawn since the last trim: the start-up warm-up counts.
    used: bool,
    /// The timer is set.
    armed: bool,
}

impl Default for IdleTrim {
    /// As Core starts: the warm-up has drawn.
    fn default() -> Self {
        IdleTrim {
            used: true,
            armed: false,
        }
    }
}

impl IdleTrim {
    /// After each turn of Core's loop: `in_use` when a window that draws is open (the
    /// overlay, its fade, an editor, the card, the toast, the tray menu) or a capture or
    /// recording is under way.
    pub(crate) fn on_turn(&mut self, in_use: bool) -> Timer {
        if in_use {
            self.used = true;
            if self.armed {
                self.armed = false;
                return Timer::Kill;
            }
            return Timer::Keep;
        }
        if self.used && !self.armed {
            self.armed = true;
            return Timer::Set;
        }
        Timer::Keep
    }

    /// The timer ran out: true when the memory is to be given back now. In use again (a
    /// turn has not seen it yet), it is not; the next idle turn sets the timer again.
    pub(crate) fn on_timer(&mut self, in_use: bool) -> bool {
        self.armed = false;
        if in_use {
            self.used = true;
            return false;
        }
        let trim = self.used;
        self.used = false;
        trim
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_trim_is_off_unless_asked_for() {
        assert!(!switched_on(None));
        assert!(!switched_on(Some("0")));
        assert!(!switched_on(Some("off")));
        assert!(switched_on(Some("1")));
    }

    #[test]
    fn the_start_up_warm_up_is_given_back_once_idle() {
        let mut t = IdleTrim::default();
        assert_eq!(t.on_turn(false), Timer::Set);
        // Further idle turns leave the timer running.
        assert_eq!(t.on_turn(false), Timer::Keep);
        assert!(t.on_timer(false));
        // Nothing drawn since: no timer, no second trim.
        assert_eq!(t.on_turn(false), Timer::Keep);
        assert!(!t.on_timer(false));
    }

    #[test]
    fn a_capture_stops_the_timer_and_its_end_starts_it_again() {
        let mut t = IdleTrim::default();
        assert_eq!(t.on_turn(false), Timer::Set);
        assert_eq!(t.on_turn(true), Timer::Kill);
        assert_eq!(t.on_turn(true), Timer::Keep);
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(t.on_timer(false));
    }

    #[test]
    fn a_timer_that_fires_while_in_use_trims_nothing_and_waits_for_the_next_idle_turn() {
        let mut t = IdleTrim::default();
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(!t.on_timer(true));
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(t.on_timer(false));
    }

    #[test]
    fn use_after_a_trim_sets_the_timer_again() {
        let mut t = IdleTrim::default();
        t.on_turn(false);
        assert!(t.on_timer(false));
        assert_eq!(t.on_turn(true), Timer::Keep);
        assert_eq!(t.on_turn(false), Timer::Set);
        assert!(t.on_timer(false));
    }
}
