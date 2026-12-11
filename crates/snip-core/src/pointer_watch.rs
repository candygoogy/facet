//! Window mode's highlight follows where the pointer is, not when its move messages come.
//!
//! A move message can reach the UI thread a few milliseconds after the pointer got there
//! (on-screen measurement, 2026-11-23: highlight changes presented within 0.15 ms of their
//! message, yet 6.2 ms from input to screen against a drag's 5.5 ms, whose frames read the
//! pointer at each frame signal). So after a move message, with no button held, the
//! overlay reads the pointer at each of the compositor's frames for as long as it keeps
//! moving ([`PointerWatch`]), and stops once it has stood still for [`STILL_FOR`]: no
//! wake-ups while it rests.

use std::time::{Duration, Instant};

use snip_geometry::Point;

/// How long the pointer stands still before the watch stops.
pub(crate) const STILL_FOR: Duration = Duration::from_millis(50);

/// Where the pointer was last seen, and since when it has been there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PointerWatch {
    last: Point,
    since: Instant,
    /// Whether the pointer moved during the watch: not when it began with a message at the
    /// place the pointer already was (the one Windows sends as a window appears under it).
    moved: bool,
}

/// What a look at the pointer found ([`PointerWatch::look`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// It moved here since the last look or message.
    Moved(Point),
    /// It has not moved; keep watching.
    Still,
    /// It has stood still for [`STILL_FOR`], or cannot be read: the watch is over.
    Done,
}

impl PointerWatch {
    /// A watch started by a move message to `p` at `now`.
    pub(crate) fn new(p: Point, now: Instant) -> PointerWatch {
        PointerWatch {
            last: p,
            since: now,
            moved: true,
        }
    }

    /// A watch started by a move message to `p` at `now`, the pointer last seen at
    /// `before`: no move when it is still there ([`PointerWatch::moved`]).
    pub(crate) fn after(before: Option<Point>, p: Point, now: Instant) -> PointerWatch {
        PointerWatch {
            moved: before != Some(p),
            ..PointerWatch::new(p, now)
        }
    }

    /// Whether the pointer moved during the watch.
    pub(crate) fn moved(&self) -> bool {
        self.moved
    }

    /// A move message to `p` at `now`: a position other than the last seen restarts the
    /// wait for the pointer to stand still. The same position (the message of a move the
    /// clock already caught) does not.
    pub(crate) fn message(&mut self, p: Point, now: Instant) {
        if p != self.last {
            self.last = p;
            self.since = now;
            self.moved = true;
        }
    }

    /// A look at the pointer at one of the compositor's frames: it is at `p` now (`None`
    /// when it cannot be read).
    pub(crate) fn look(&mut self, p: Option<Point>, now: Instant) -> Look {
        match p {
            None => Look::Done,
            Some(p) if p != self.last => {
                self.last = p;
                self.since = now;
                self.moved = true;
                Look::Moved(p)
            }
            Some(_) if now.saturating_duration_since(self.since) >= STILL_FOR => Look::Done,
            Some(_) => Look::Still,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_moving_pointer_is_followed_until_it_stands_still() {
        let t0 = Instant::now();
        let mut w = PointerWatch::new(at(10, 10), t0);
        assert_eq!(w.look(Some(at(10, 10)), t0 + ms(4)), Look::Still);
        assert_eq!(
            w.look(Some(at(14, 10)), t0 + ms(8)),
            Look::Moved(at(14, 10))
        );
        // Still since 8 ms: watched until 58 ms.
        assert_eq!(w.look(Some(at(14, 10)), t0 + ms(57)), Look::Still);
        assert_eq!(w.look(Some(at(14, 10)), t0 + ms(58)), Look::Done);
    }

    #[test]
    fn a_message_for_where_the_clock_saw_the_pointer_does_not_extend_the_watch() {
        let t0 = Instant::now();
        let mut w = PointerWatch::new(at(0, 0), t0);
        assert_eq!(w.look(Some(at(5, 0)), t0 + ms(4)), Look::Moved(at(5, 0)));
        // The move's own message comes later, with the position already seen.
        w.message(at(5, 0), t0 + ms(30));
        assert_eq!(w.look(Some(at(5, 0)), t0 + ms(54)), Look::Done);
    }

    #[test]
    fn a_message_elsewhere_restarts_the_wait() {
        let t0 = Instant::now();
        let mut w = PointerWatch::new(at(0, 0), t0);
        w.message(at(1, 0), t0 + ms(40));
        assert_eq!(w.look(Some(at(1, 0)), t0 + ms(60)), Look::Still);
        assert_eq!(w.look(Some(at(1, 0)), t0 + ms(90)), Look::Done);
    }

    #[test]
    fn a_pointer_that_cannot_be_read_ends_the_watch() {
        let t0 = Instant::now();
        let mut w = PointerWatch::new(at(0, 0), t0);
        assert_eq!(w.look(None, t0), Look::Done);
    }

    #[test]
    fn a_watch_begun_where_the_pointer_was_has_no_move_until_it_moves() {
        let t0 = Instant::now();
        let mut w = PointerWatch::after(Some(at(5, 5)), at(5, 5), t0);
        assert!(!w.moved());
        w.message(at(5, 5), t0 + ms(4));
        assert!(!w.moved());
        w.message(at(6, 5), t0 + ms(8));
        assert!(w.moved());
        assert!(PointerWatch::after(Some(at(5, 5)), at(9, 5), t0).moved());
        assert!(PointerWatch::after(None, at(9, 5), t0).moved());
    }
}
