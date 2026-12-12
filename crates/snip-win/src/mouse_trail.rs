//! The pointer's path between move messages, for ink.
//!
//! Windows coalesces `WM_MOUSEMOVE`: a fast stroke gets one message per look at the queue,
//! and a curve drawn from them alone turns into straight segments. The system keeps the
//! last 64 positions the mouse took, with their time stamps (`GetMouseMovePointsEx`); a
//! stroke takes from them every position since the last one it used, oldest first
//! ([`MoveTrail::merge`]).

use snip_geometry::Point;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GMMP_USE_DISPLAY_POINTS, GetMouseMovePointsEx, MOUSEMOVEPOINT,
};
use windows::Win32::UI::WindowsAndMessaging::GetMessageTime;

/// How many positions the system keeps.
pub const MOVE_HISTORY: usize = 64;

/// A position of the pointer, in screen pixels, and when it got there: milliseconds of the
/// input's clock, as [`message_time`] gives for a move message. Time 0 stands for "the
/// latest time it was there".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovePoint {
    /// Where, in screen pixels.
    pub at: Point,
    /// When, in milliseconds of the input's clock.
    pub time: u32,
}

/// The time of the message being handled (`GetMessageTime`): its input's time stamp, on
/// the clock of [`move_history`].
pub fn message_time() -> u32 {
    // SAFETY: plain call.
    let t = unsafe { GetMessageTime() };
    t as u32
}

/// The positions the pointer took up to and including `newest`, newest first, at most
/// [`MOVE_HISTORY`]; empty when the system's history does not hold `newest` (or the call
/// fails).
///
/// Microsoft's documentation of `GetMouseMovePointsEx`: coordinates are passed with their
/// low 16 bits only, and come back in display resolution as 16-bit values, so left of or
/// above the primary monitor they read as large positive numbers ([`to_display`],
/// [`from_display`]).
pub fn move_history(newest: MovePoint) -> Vec<MovePoint> {
    let mut out = Vec::new();
    move_history_into(newest, &mut out);
    out
}

/// [`move_history`] into `out`, which it clears first: a caller keeping `out` from one
/// move to the next reads the history without allocating.
pub fn move_history_into(newest: MovePoint, history: &mut Vec<MovePoint>) {
    history.clear();
    let input = MOUSEMOVEPOINT {
        x: to_display(newest.at.x),
        y: to_display(newest.at.y),
        time: newest.time,
        dwExtraInfo: 0,
    };
    let mut out = [MOUSEMOVEPOINT::default(); MOVE_HISTORY];
    // SAFETY: `input` and `out` are live locals of the sizes passed.
    let n = unsafe {
        GetMouseMovePointsEx(
            size_of::<MOUSEMOVEPOINT>() as u32,
            &input,
            &mut out,
            GMMP_USE_DISPLAY_POINTS,
        )
    };
    let Ok(n) = usize::try_from(n) else {
        return;
    };
    let slice = &out[..n.min(MOVE_HISTORY)];
    // The first is the point asked for; anything else is not the history we know.
    let Some(first) = slice.first() else {
        return;
    };
    let first_at = Point {
        x: from_display(first.x),
        y: from_display(first.y),
    };
    if first_at != newest.at || (newest.time != 0 && first.time != newest.time) {
        return;
    }
    history.extend(slice.iter().map(|m| MovePoint {
        at: Point {
            x: from_display(m.x),
            y: from_display(m.y),
        },
        time: m.time,
    }));
}

/// A screen coordinate as `GetMouseMovePointsEx` takes it: its low 16 bits.
pub(crate) fn to_display(v: i32) -> i32 {
    v & 0xffff
}

/// A coordinate `GetMouseMovePointsEx` gave in display resolution, back on the virtual
/// desktop: values past 32767 are negative ones.
pub(crate) fn from_display(v: i32) -> i32 {
    let v = v & 0xffff;
    if v > 32767 { v - 65536 } else { v }
}

/// Whether time `a` comes after `b` on the input's clock, which wraps after 49.7 days.
fn after(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// What one drag has taken of the pointer's path: the time of the newest position used,
/// and the positions used at that very millisecond (several fit in one at 8 kHz).
#[derive(Debug, Clone, Default)]
pub struct MoveTrail {
    newest: u32,
    at_newest: Vec<Point>,
}

impl MoveTrail {
    /// A drag that started at `start`.
    pub fn new(start: MovePoint) -> MoveTrail {
        MoveTrail {
            newest: start.time,
            at_newest: vec![start.at],
        }
    }

    /// Whether `m` (a move message's position) was already used: it is older than the
    /// newest used, or the same position at the same millisecond. A move read ahead of the
    /// queue (at a frame) leaves the messages still queued behind it with nothing new.
    pub fn covers(&self, m: MovePoint) -> bool {
        after(self.newest, m.time) || (m.time == self.newest && self.at_newest.contains(&m.at))
    }

    /// From `history` (newest first, as [`move_history`] gives it), the positions not used
    /// yet, oldest first, which it records as used: back from the newest to the first one
    /// used, or to anything older than the newest used.
    pub fn merge(&mut self, history: &[MovePoint]) -> Vec<Point> {
        let mut out = Vec::new();
        self.merge_into(history, &mut out);
        out
    }

    /// [`MoveTrail::merge`] onto the end of `out`, keeping what it holds: a caller keeping
    /// `out` from one move to the next merges without allocating.
    pub fn merge_into(&mut self, history: &[MovePoint], out: &mut Vec<Point>) {
        let count = history.iter().take_while(|m| !self.covers(**m)).count();
        out.reserve(count);
        for &m in history[..count].iter().rev() {
            self.record(m);
            out.push(m.at);
        }
    }

    /// Records `m` as used.
    pub fn record(&mut self, m: MovePoint) {
        if m.time != self.newest {
            self.newest = m.time;
            self.at_newest.clear();
        }
        self.at_newest.push(m.at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn mp(x: i32, y: i32, time: u32) -> MovePoint {
        MovePoint {
            at: Point { x, y },
            time,
        }
    }

    #[test]
    fn coordinates_left_of_and_above_the_primary_monitor_come_back_negative() {
        for v in [-32768, -2560, -1, 0, 1, 1919, 32767] {
            assert_eq!(from_display(to_display(v)), v, "{v}");
        }
        // As the documentation's example: 65535 is -1.
        assert_eq!(from_display(65535), -1);
    }

    /// A drag's true path: positions with times that never go back, at most a few per
    /// millisecond, no position twice in one millisecond; across the virtual desktop,
    /// negative coordinates included.
    fn path() -> impl Strategy<Value = Vec<MovePoint>> {
        prop::collection::vec((0u32..3, -5000i32..5000, -3000i32..3000), 2..300).prop_map(|steps| {
            let mut time = u32::MAX - 40; // wraps during the drag
            let mut out: Vec<MovePoint> = Vec::new();
            for (dt, x, y) in steps {
                time = time.wrapping_add(dt);
                let m = mp(x, y, time);
                if !out.contains(&m) {
                    out.push(m);
                }
            }
            out
        })
    }

    proptest! {
        #[test]
        fn merged_positions_keep_their_order_and_none_comes_twice(
            path in path(),
            reads in prop::collection::vec((any::<bool>(), 0usize..1000), 1..60),
        ) {
            // Moves are read as messages (each its history up to it) or ahead of the
            // queue at a frame (the history up to the newest position), in any mix; a
            // message older than what a frame read shows up after it.
            let mut trail = MoveTrail::new(path[0]);
            let mut got: Vec<MovePoint> = vec![path[0]];
            let mut last_end = 0usize;
            for (ahead, pick) in reads {
                let end = if ahead {
                    (last_end + pick % 8).min(path.len() - 1)
                } else {
                    pick % path.len()
                };
                let m = path[end];
                if !ahead && trail.covers(m) {
                    continue;
                }
                let start = end.saturating_sub(MOVE_HISTORY - 1);
                let history: Vec<MovePoint> = path[start..=end].iter().rev().copied().collect();
                let fresh = trail.merge(&history);
                // The positions it gave are the history's newest ones, in path order.
                let n = fresh.len();
                let used: Vec<MovePoint> = path[end + 1 - n..=end].to_vec();
                prop_assert_eq!(fresh, used.iter().map(|m| m.at).collect::<Vec<_>>());
                got.extend(used);
                last_end = last_end.max(end);
            }
            // Times never go back, and no position of the path is used twice.
            for w in got.windows(2) {
                prop_assert!(!after(w[0].time, w[1].time), "{:?}", w);
            }
            for (i, m) in got.iter().enumerate() {
                prop_assert!(!got[..i].contains(m), "{:?} twice", m);
            }
        }

        #[test]
        fn messages_in_order_with_overlapping_histories_lose_nothing(path in path()) {
            // Each message's history reaches back past the one before (the app keeps up):
            // the stroke gets every position of the path, in order, each merge appended to
            // what came before.
            let mut trail = MoveTrail::new(path[0]);
            let mut got = vec![path[0].at];
            let mut end = 0;
            while end + 1 < path.len() {
                end = (end + 1 + end % 5).min(path.len() - 1);
                let start = end.saturating_sub(MOVE_HISTORY - 1);
                let history: Vec<MovePoint> = path[start..=end].iter().rev().copied().collect();
                trail.merge_into(&history, &mut got);
            }
            prop_assert_eq!(got, path.iter().map(|m| m.at).collect::<Vec<_>>());
        }
    }
}
