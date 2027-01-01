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

/// The span its speed is measured over ([`PointerWatch::ahead`]): a few moves at 1000 a
/// second, one or two at 125.
const SPEED_SPAN: Duration = Duration::from_millis(8);

/// Where the pointer was last seen, and since when it has been there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PointerWatch {
    last: Point,
    since: Instant,
    /// Whether the pointer moved during the watch: not when it began with a message at the
    /// place the pointer already was (the one Windows sends as a window appears under it).
    moved: bool,
    /// Where the pointer was at the start of the span its speed is measured over.
    mark: (Point, Instant),
    /// Its speed over the last span, in pixels a second across and down.
    speed: (f32, f32),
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
            mark: (p, now),
            speed: (0.0, 0.0),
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
            self.seen(p, now);
        }
    }

    /// The pointer moved to `p` at `now`.
    fn seen(&mut self, p: Point, now: Instant) {
        self.last = p;
        self.since = now;
        self.moved = true;
        let (at, from) = self.mark;
        let span = now.saturating_duration_since(from);
        if span >= SPEED_SPAN {
            let s = span.as_secs_f32();
            // A move after a rest longer than the watch's starts the speed over.
            self.speed = if span > STILL_FOR {
                (0.0, 0.0)
            } else {
                ((p.x - at.x) as f32 / s, (p.y - at.y) as f32 / s)
            };
            self.mark = (p, now);
        }
    }

    /// Where the pointer will be `by` from its last move at the speed it has.
    pub(crate) fn ahead(&self, by: Duration) -> Point {
        let s = by.as_secs_f32();
        Point {
            x: self.last.x + (self.speed.0 * s).round() as i32,
            y: self.last.y + (self.speed.1 * s).round() as i32,
        }
    }

    /// A look at the pointer at one of the compositor's frames: it is at `p` now (`None`
    /// when it cannot be read).
    pub(crate) fn look(&mut self, p: Option<Point>, now: Instant) -> Look {
        match p {
            None => Look::Done,
            Some(p) if p != self.last => {
                self.seen(p, now);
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
}
