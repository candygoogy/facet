//! Live cursor-trap breakout for overlays opened without focus ([`super::Activation::Unfocused`]).
//!
//! First-person games can keep the pointer visible while calling `SetCursorPos(center)` every
//! frame as long as they hold the foreground. Two detectors run while the overlay is unfocused:
//!
//! - [`CursorTrap::on_move`] catches asynchronous snap-back loops (`WM_MOUSEMOVE` leaves an
//!   anchor pixel by at least 4 px and snaps back within ±2 px at least 3 times within 300 ms).
//! - [`CursorTrap::on_raw_delta`] catches synchronous center-locking (net raw mouse
//!   displacement reaches at least 50 counts across at least 3 reports within 300 ms while
//!   the reported cursor stays within ±3 px of one anchor pixel). Using net displacement
//!   keeps high-DPI micro-jitter within ±3 px from false-triggering.

use std::time::{Duration, Instant};

use snip_geometry::Point;

/// Sliding window for both detectors.
const WINDOW: Duration = Duration::from_millis(300);
/// Anchor return tolerance for `WM_MOUSEMOVE` snap-back detection (±2 px).
const SNAP_TOLERANCE_PX: i64 = 2;
/// Minimum squared distance from the anchor to count as an excursion (>= 4 px).
const SNAP_EXCURSION_SQ: i64 = 4 * 4;
/// Number of away-and-back cycles within [`WINDOW`] required to trigger snap-back breakout.
const SNAP_RETURN_COUNT: usize = 3;
/// Anchor pin tolerance for raw-input detection (±3 px).
const RAW_PIN_TOLERANCE_PX: i64 = 3;
/// Net Manhattan raw displacement (`|sum_dx| + |sum_dy|`) within [`WINDOW`] to trigger
/// breakout. Above the maximum counts a 0.15 px/count low-sensitivity mouse can travel
/// across a ±3 px (6 px) box, while directional escape from a center-lock crosses it fast.
const RAW_TRAVEL_THRESHOLD: i64 = 50;
/// Minimum raw events with the cursor still pinned before firing (prevents a single large
/// raw report from firing before Windows updates `GetCursorPos`).
const RAW_MIN_EVENTS: u32 = 3;

/// Detects a foreground game trapping the cursor at a fixed pixel while the overlay is open
/// without focus.
#[derive(Debug, Default)]
pub(super) struct CursorTrap {
    snap: Option<SnapState>,
    raw: Option<RawState>,
    /// The last [`CursorTrap::on_move`] came back to the anchor after an excursion: a
    /// game's `SetCursorPos` snap-back, not a move of the hand.
    snapped_back: bool,
}

#[derive(Debug)]
struct SnapState {
    anchor: Point,
    last_move: Instant,
    last_at_anchor: Instant,
    prev_pos: Point,
    prev_delta: (i64, i64),
    away: bool,
    returns: [Option<Instant>; SNAP_RETURN_COUNT],
    return_len: usize,
}

#[derive(Debug)]
struct RawState {
    anchor: Point,
    window_start: Instant,
    net_dx: i64,
    net_dy: i64,
    events: u32,
}

impl SnapState {
    fn start(pos: Point, now: Instant) -> Self {
        Self {
            anchor: pos,
            last_move: now,
            last_at_anchor: now,
            prev_pos: pos,
            prev_delta: (0, 0),
            away: false,
            returns: [None; SNAP_RETURN_COUNT],
            return_len: 0,
        }
    }

    /// Prunes return timestamps older than [`WINDOW`], appends `now`, and returns the new
    /// count within the window (keeping the newest timestamps if already at capacity).
    fn record_return(&mut self, now: Instant) -> usize {
        let valid = self
            .returns
            .iter()
            .take(self.return_len)
            .flatten()
            .filter(|ts| now.saturating_duration_since(**ts) <= WINDOW)
            .count();
        let skip = valid.saturating_sub(SNAP_RETURN_COUNT - 1);
        let mut kept = [None; SNAP_RETURN_COUNT];
        let mut len = 0;
        for ts in self
            .returns
            .iter()
            .take(self.return_len)
            .flatten()
            .filter(|ts| now.saturating_duration_since(**ts) <= WINDOW)
            .skip(skip)
        {
            kept[len] = Some(*ts);
            len += 1;
        }
        kept[len] = Some(now);
        len += 1;
        self.returns = kept;
        self.return_len = len;
        len
    }
}

impl CursorTrap {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Records a cursor position observed during `WM_MOUSEMOVE`; returns `true` once a
    /// foreground game's `SetCursorPos(center)` snap-back loop is detected.
    pub(super) fn on_move(&mut self, pos: Point, now: Instant) -> bool {
        self.snapped_back = false;
        let Some(s) = self.snap.as_mut() else {
            self.snap = Some(SnapState::start(pos, now));
            return false;
        };
        if now.saturating_duration_since(s.last_move) > WINDOW
            || (s.away && now.saturating_duration_since(s.last_at_anchor) > WINDOW)
        {
            *s = SnapState::start(pos, now);
            return false;
        }
        let delta = (
            i64::from(pos.x) - i64::from(s.prev_pos.x),
            i64::from(pos.y) - i64::from(s.prev_pos.y),
        );
        s.last_move = now;

        if within_box(pos, s.anchor, SNAP_TOLERANCE_PX) {
            s.last_at_anchor = now;
            s.prev_pos = pos;
            if delta != (0, 0) {
                s.prev_delta = delta;
            }
            if s.away {
                s.away = false;
                self.snapped_back = true;
                return s.record_return(now) >= SNAP_RETURN_COUNT;
            }
            return false;
        }

        if dist_sq(pos, s.anchor) >= SNAP_EXCURSION_SQ {
            let dot = s.prev_delta.0 * delta.0 + s.prev_delta.1 * delta.1;
            if s.return_len == 0 && s.away && dot < 0 {
                // Direction reversed away from an unconfirmed anchor (e.g. the first move
                // arrived mid-excursion): adopt the turnaround pixel as the new anchor.
                s.anchor = s.prev_pos;
                s.last_at_anchor = now;
                s.away = dist_sq(pos, s.anchor) >= SNAP_EXCURSION_SQ;
            } else {
                s.away = true;
            }
        }
        s.prev_pos = pos;
        if delta != (0, 0) {
            s.prev_delta = delta;
        }
        false
    }

    /// Records relative raw-mouse delta `(dx, dy)` paired with current `pos`; returns `true`
    /// if net raw displacement reaches at least 50 counts across at least 3 reports within
    /// 300 ms while `pos` stays within ±3 px of one anchor point.
    pub(super) fn on_raw_delta(&mut self, dx: i32, dy: i32, pos: Point, now: Instant) -> bool {
        if dx == 0 && dy == 0 {
            if let Some(r) = &self.raw
                && !within_box(pos, r.anchor, RAW_PIN_TOLERANCE_PX)
            {
                self.raw = None;
            }
            return false;
        }
        match &mut self.raw {
            Some(r)
                if within_box(pos, r.anchor, RAW_PIN_TOLERANCE_PX)
                    && now.saturating_duration_since(r.window_start) <= WINDOW =>
            {
                r.net_dx = r.net_dx.saturating_add(i64::from(dx));
                r.net_dy = r.net_dy.saturating_add(i64::from(dy));
                r.events = r.events.saturating_add(1);
                let net = r
                    .net_dx
                    .saturating_abs()
                    .saturating_add(r.net_dy.saturating_abs());
                net >= RAW_TRAVEL_THRESHOLD && r.events >= RAW_MIN_EVENTS
            }
            _ => {
                self.raw = Some(RawState {
                    anchor: pos,
                    window_start: now,
                    net_dx: i64::from(dx),
                    net_dy: i64::from(dy),
                    events: 1,
                });
                false
            }
        }
    }

    /// Whether the last [`CursorTrap::on_move`] was a snap-back to the anchor (the move
    /// that breaks out included): the pointer warped there, the hand did not move it, so
    /// the overlay's paces leave it out.
    pub(super) fn snapped_back(&self) -> bool {
        self.snapped_back
    }

    /// Clears all accumulated snap-back and raw-motion state.
    #[allow(
        dead_code,
        reason = "part of the CursorTrap API for explicit resets and tests"
    )]
    pub(super) fn reset(&mut self) {
        self.snap = None;
        self.raw = None;
        self.snapped_back = false;
    }
}

fn within_box(a: Point, b: Point, tol: i64) -> bool {
    (i64::from(a.x) - i64::from(b.x)).abs() <= tol && (i64::from(a.y) - i64::from(b.y)).abs() <= tol
}

fn dist_sq(a: Point, b: Point) -> i64 {
    let dx = i64::from(a.x) - i64::from(b.x);
    let dy = i64::from(a.y) - i64::from(b.y);
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    #[test]
    fn rapid_snap_back_to_center_triggers_breakout() {
        let mut trap = CursorTrap::new();
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);

        // Anchor at screen center, 3 rapid away-and-back snaps within 150 ms.
        assert!(!trap.on_move(pt(960, 540), ms(0)));
        assert!(!trap.on_move(pt(985, 540), ms(20)));
        assert!(!trap.on_move(pt(960, 540), ms(40))); // return 1
        assert!(!trap.on_move(pt(990, 540), ms(60)));
        assert!(!trap.on_move(pt(961, 539), ms(80))); // return 2 (within ±2 px)
        assert!(!trap.on_move(pt(982, 545), ms(110)));
        assert!(trap.on_move(pt(960, 540), ms(140))); // return 3 -> breakout

        // After reset, the same detector starts clean and requires 3 fresh returns.
        trap.reset();
        assert!(!trap.on_move(pt(960, 540), ms(150)));
        assert!(!trap.on_move(pt(985, 540), ms(160)));
        assert!(!trap.on_move(pt(960, 540), ms(170)));

        // Starting mid-excursion still locks onto the center pixel and breaks out.
        trap.reset();
        assert!(!trap.on_move(pt(975, 540), ms(200)));
        assert!(!trap.on_move(pt(985, 540), ms(205)));
        assert!(!trap.on_move(pt(960, 540), ms(215)));
        assert!(!trap.on_move(pt(980, 540), ms(225)));
        assert!(!trap.on_move(pt(960, 540), ms(235))); // return 1
        assert!(!trap.on_move(pt(985, 540), ms(245)));
        assert!(!trap.on_move(pt(960, 540), ms(255))); // return 2
        assert!(!trap.on_move(pt(978, 540), ms(265)));
        assert!(trap.on_move(pt(960, 540), ms(275))); // return 3 -> breakout
    }

    #[test]
    fn raw_motion_with_pinned_cursor_triggers_breakout() {
        let mut trap = CursorTrap::new();
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);

        // 5 raw deltas of (10, 0) within 100 ms while cursor stays at (960, 540).
        let mut triggered = false;
        for i in 0..5 {
            if trap.on_raw_delta(10, 0, pt(960, 540), ms(i * 20)) {
                triggered = true;
                break;
            }
        }
        assert!(
            triggered,
            "pinned cursor with >= 40 px raw travel must trigger"
        );

        // A single huge flick on an unpinned cursor must not fire before a second pinned report.
        trap.reset();
        assert!(!trap.on_raw_delta(60, 0, pt(500, 500), ms(200)));
        assert!(!trap.on_raw_delta(5, 0, pt(565, 500), ms(205)));
    }

    #[test]
    fn normal_drag_never_triggers() {
        let mut trap = CursorTrap::new();
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);

        // Monotonic drag across 400 px: both move and raw delta stay quiet.
        for step in 0..=40 {
            let p = pt(100 + step * 10, 200 + step * 2);
            let now = ms(step as u64 * 5);
            assert!(
                !trap.on_move(p, now),
                "move falsely triggered at step {step}"
            );
            assert!(
                !trap.on_raw_delta(10, 2, p, now),
                "raw delta falsely triggered at step {step}"
            );
        }

        // Very slow 1 px per step drag across 80 px: raw anchor resets every > 3 px.
        trap.reset();
        for step in 0..80 {
            let p = pt(300 + step, 300);
            let now = ms(500 + step as u64 * 4);
            assert!(!trap.on_move(p, now));
            assert!(!trap.on_raw_delta(1, 0, p, now));
        }
    }

    #[test]
    fn slow_wiggle_and_micro_jitter_never_triggers() {
        let mut trap = CursorTrap::new();
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);

        // Micro-jitter within ±2 px around one pixel at high frequency.
        let jitter = [
            pt(960, 540),
            pt(962, 540),
            pt(958, 541),
            pt(961, 538),
            pt(959, 542),
            pt(960, 540),
            pt(962, 542),
            pt(958, 538),
            pt(960, 540),
        ];
        for (i, &p) in jitter.iter().enumerate() {
            assert!(
                !trap.on_move(p, ms(i as u64 * 15)),
                "micro-jitter falsely triggered at step {i}"
            );
        }

        // Slow back-and-forth > 400 ms between returns.
        trap.reset();
        let mut t = 0u64;
        assert!(!trap.on_move(pt(960, 540), ms(t)));
        for cycle in 0..6 {
            t += 200;
            assert!(!trap.on_move(pt(985, 540), ms(t)));
            t += 220;
            assert!(
                !trap.on_move(pt(960, 540), ms(t)),
                "slow wiggle falsely triggered on cycle {cycle}"
            );
        }

        // Small raw deltas spread > 300 ms apart never accumulate to 50 counts.
        trap.reset();
        for i in 0..10 {
            assert!(!trap.on_raw_delta(10, 0, pt(960, 540), ms(i * 350)));
        }

        // High-DPI / low-gain micro-jitter back-and-forth within ±3 px cancels out in net
        // displacement and must never false-trigger focus theft.
        trap.reset();
        for i in 0..20 {
            let dir = if i % 2 == 0 { 15 } else { -15 };
            let x = if i % 2 == 0 { 962 } else { 958 };
            assert!(
                !trap.on_raw_delta(dir, 0, pt(x, 540), ms(i as u64 * 10)),
                "micro-jitter raw deltas falsely triggered at step {i}"
            );
        }
    }

    #[test]
    fn snap_return_ring_keeps_newest_timestamps_across_window_rollover() {
        let mut trap = CursorTrap::new();
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);

        // 3 returns at 40, 80, 140 ms (3rd triggers), followed by a 4th at 220 ms without
        // reset, then a 5th at 360 ms: 140, 220, 360 are within 300 ms so it still triggers.
        assert!(!trap.on_move(pt(960, 540), ms(0)));
        assert!(!trap.on_move(pt(985, 540), ms(20)));
        assert!(!trap.on_move(pt(960, 540), ms(40)));
        assert!(!trap.on_move(pt(985, 540), ms(60)));
        assert!(!trap.on_move(pt(960, 540), ms(80)));
        assert!(!trap.on_move(pt(985, 540), ms(110)));
        assert!(trap.on_move(pt(960, 540), ms(140)));
        assert!(!trap.on_move(pt(985, 540), ms(180)));
        assert!(trap.on_move(pt(960, 540), ms(220)));
        assert!(!trap.on_move(pt(985, 540), ms(290)));
        assert!(trap.on_move(pt(960, 540), ms(360)));
    }

    #[test]
    fn only_the_returns_to_the_anchor_are_snap_backs() {
        let mut trap = CursorTrap::new();
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut marks = Vec::new();
        for (p, t) in [
            (pt(960, 540), 0),
            (pt(985, 540), 8),
            (pt(960, 540), 16),
            (pt(990, 545), 24),
            (pt(961, 539), 32),
            (pt(982, 540), 40),
            (pt(960, 540), 48),
        ] {
            let broke = trap.on_move(p, ms(t));
            marks.push((trap.snapped_back(), broke));
        }
        assert_eq!(
            marks,
            [
                (false, false),
                (false, false),
                (true, false),
                (false, false),
                (true, false),
                (false, false),
                (true, true),
            ],
            "the hand's excursions are no snap-backs; the breakout's return is one"
        );
        // A plain drag has none.
        trap.reset();
        for step in 0..20 {
            let _ = trap.on_move(pt(100 + step * 10, 200), ms(100 + step as u64 * 8));
            assert!(!trap.snapped_back(), "step {step}");
        }
    }
}
