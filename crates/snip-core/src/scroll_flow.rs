//! The scrolling capture's decisions, without Windows: when to capture, when a capture is
//! settled enough to join, when to move the page, when the user has taken over, and when the
//! run ends. The session around it reads the scroll report, takes frames, moves the page and
//! feeds the stitcher; this only says what to do next. Time comes in as an `Instant`, so tests
//! drive it with a fake clock.
//!
//! The policy is the stitcher author's (r1222 `scroll-astra.md`, "Policy for a Facet-driven
//! trial"): a capture counts only when the report on both sides of it is the same and three
//! captures 50 ms apart match outside media, at least 250 ms after the last move (150 ms
//! for verified plain text in Auto). Unresolved media get up to 2 s. A lost join is
//! retried once, then one step back and one half step,
//! then the run stops and keeps what it has. Facet never moves the page while the user
//! scrolls by hand.

use std::time::{Duration, Instant};

use snip_stitch::Step;

/// Timings of the policy. The defaults are the trial's proposed values.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Policy {
    /// The automatic step in physical pixels: a third of the clear height.
    pub step: f64,
    /// Available pixels before accounting for the actual sticky layout.
    clear_height: f64,
    /// Quiet time after the last position change before a capture counts.
    pub quiet: Duration,
    /// The gap between captures while settling.
    pub capture_gap: Duration,
    /// Matching captures needed in a row.
    pub still_captures: u8,
    /// The longest a page may keep changing after a move.
    pub settle_max: Duration,
    /// The longest a move may take to start (a provider can block before it moves).
    pub move_max: Duration,
    /// The longest to wait for images that are still loading.
    pub pending_max: Duration,
}

impl Policy {
    /// The trial's values, with `clear_height` the frame height in physical pixels.
    pub(crate) fn new(clear_height: u32) -> Policy {
        Policy {
            clear_height: f64::from(clear_height),
            step: (f64::from(clear_height) / 3.0).floor().max(1.0),
            quiet: Duration::from_millis(250),
            capture_gap: Duration::from_millis(50),
            still_captures: 3,
            settle_max: Duration::from_secs(2),
            // Edge on the hidden desktop moves 2.0 s after the call (part 1 of r1222).
            move_max: Duration::from_secs(4),
            pending_max: Duration::from_secs(2),
        }
    }
}

/// Where the run is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Phase {
    /// Facet moves the page.
    Auto,
    /// The user moves the page; Facet only joins what it sees.
    Hand,
    /// By hand, the last capture did not line up: waiting for the user to scroll back.
    Lost,
    /// Over; the session keeps or throws away the picture as the end says.
    Ended(End),
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    /// Automatic scrolling reached the bottom.
    Bottom,
    /// The picture reached the maximum height.
    Limit,
    /// Done or Enter.
    Done,
    /// Stopped early, keeping the good part.
    Early(Why),
    /// Esc or the cross: thrown away.
    Cancelled,
}

impl End {
    /// The picture is kept and opened.
    pub(crate) fn keeps(self) -> bool {
        !matches!(self, End::Cancelled)
    }
}

/// Why a run stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// The next part did not line up, even after a step back and a half step.
    Lost,
    /// The part changed: size, range or layout.
    Changed,
    /// A move did not move the page.
    Stuck,
    /// The page never stood still long enough.
    Unsettled,
}

/// What the session should do next.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Command {
    /// Read the report, take a frame, read again; then send [`Input::Seen`].
    Capture,
    /// Give the last capture to the stitcher; then send [`Input::Pushed`].
    Push,
    /// Ask the part to move to this physical position.
    ScrollTo(f64),
    /// Nothing to do for this long (then send [`Input::Tick`] or capture again).
    Wait(Duration),
    /// The run is over.
    End(End),
}

/// What the session tells the flow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Input {
    /// Time passed.
    Tick,
    /// One capture between two reports.
    Seen(Seen),
    /// The stitcher's answer, and whether media are still unresolved.
    Pushed { step: Step, pending: bool },
    /// The user's own wheel, touchpad, keys or scroll bar (from an input watch).
    UserScrolled,
    /// The bar's Auto button.
    ToggleAuto,
    /// Done or Enter.
    Done,
    /// Esc or the cross.
    Cancel,
}

/// One capture between two reports.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Seen {
    /// Physical position from the top of the content.
    pub position: f64,
    /// Scroll range in physical pixels.
    pub extent: f64,
    /// The reports before and after the capture are identical.
    pub stable: bool,
    /// The frame matches the previous capture outside media.
    pub still: bool,
}

impl Seen {
    fn at_end(&self) -> bool {
        self.extent - self.position < 0.5
    }
}

/// What the automatic part is waiting for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Wait {
    /// For the page to stand still, then push.
    Settle,
    /// For a move to start after a command.
    Move {
        from: f64,
        target: f64,
        sent: Instant,
        repeated: bool,
    },
    /// For the stitcher's answer.
    Push,
    /// For unresolved media, refreshing in place.
    Pending { since: Instant },
    /// For two more settled readings at the bottom.
    Bottom { left: u8 },
}

/// How far a lost automatic join has been retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retry {
    None,
    Resubmitted,
    SteppedBack,
    HalfStep,
}

/// The run's state.
pub(crate) struct ScrollFlow {
    policy: Policy,
    plain_text: bool,
    phase: Phase,
    wait: Wait,
    /// Last position change seen, and that position.
    changed_at: Instant,
    last_position: Option<f64>,
    /// Matching captures in a row since the last change.
    still: u8,
    /// Greatest accepted position.
    frontier: Option<f64>,
    /// Position of the last push, so a hand run pushes only what moved.
    pushed_at: Option<f64>,
    last_seen: Option<Seen>,
    retry: Retry,
    /// When the media now being waited for were first found unresolved.
    pending_since: Option<Instant>,
}

impl ScrollFlow {
    /// A run that starts with Facet scrolling (`auto`) or by hand.
    pub(crate) fn new(policy: Policy, auto: bool, now: Instant) -> ScrollFlow {
        ScrollFlow {
            policy,
            plain_text: false,
            phase: if auto { Phase::Auto } else { Phase::Hand },
            wait: Wait::Settle,
            changed_at: now,
            last_position: None,
            still: 0,
            frontier: None,
            pushed_at: None,
            last_seen: None,
            retry: Retry::None,
            pending_since: None,
        }
    }

    /// Set before each Seen. Only opt in for a complete text report with
    /// no visible media and no pending loads. Other callers keep thirds.
    pub(crate) fn set_plain_text(&mut self, plain: bool) {
        self.plain_text = plain;
    }

    fn fast_step(&self) -> bool {
        self.plain_text
            && self.phase == Phase::Auto
            && self.retry == Retry::None
            && !matches!(self.wait, Wait::Pending { .. })
            && self.pending_since.is_none()
    }

    pub(crate) fn phase(&self) -> Phase {
        self.phase
    }

    /// Advances the flow with one input; returns what to do next.
    pub(crate) fn on(&mut self, now: Instant, input: Input) -> Command {
        if let Phase::Ended(end) = self.phase {
            return Command::End(end);
        }
        match input {
            Input::Cancel => return self.end(End::Cancelled),
            Input::Done => return self.end(End::Done),
            Input::UserScrolled => self.enter_hand(),
            Input::ToggleAuto => {
                if self.phase == Phase::Auto {
                    self.enter_hand();
                } else {
                    self.phase = Phase::Auto;
                    self.wait = Wait::Settle;
                    self.retry = Retry::None;
                    self.still = 0;
                }
            }
            Input::Seen(seen) => return self.seen(now, seen),
            Input::Pushed { step, pending } => return self.pushed(now, step, pending),
            Input::Tick => {}
        }
        self.next(now)
    }

    fn enter_hand(&mut self) {
        if self.phase == Phase::Auto {
            self.phase = Phase::Hand;
            self.wait = Wait::Settle;
            self.still = 0;
        }
    }

    fn end(&mut self, end: End) -> Command {
        self.phase = Phase::Ended(end);
        Command::End(end)
    }

    /// What to do when nothing new arrived.
    fn next(&mut self, now: Instant) -> Command {
        match self.wait {
            Wait::Push => Command::Wait(self.policy.capture_gap),
            Wait::Move { sent, .. } if now.duration_since(sent) < self.policy.capture_gap => {
                Command::Wait(self.policy.capture_gap - now.duration_since(sent))
            }
            _ => Command::Capture,
        }
    }

    fn seen(&mut self, now: Instant, seen: Seen) -> Command {
        let had_position = self.last_position.is_some();
        let moved = self
            .last_position
            .is_none_or(|p| (p - seen.position).abs() >= 0.5);
        if moved {
            self.changed_at = now;
            self.last_position = Some(seen.position);
            self.still = 0;
        }
        if let Some(last) = self.last_seen
            && (last.extent - seen.extent).abs() > 0.5
        {
            // The content grew or shrank: the stitcher stops on it too.
            self.last_seen = Some(seen);
            return self.end(End::Early(Why::Changed));
        }
        self.last_seen = Some(seen);
        if seen.stable && seen.still && !moved {
            self.still = self.still.saturating_add(1);
        } else if !seen.stable || !seen.still {
            self.still = 0;
        }
        let quiet = if self.fast_step() {
            Duration::from_millis(150)
        } else {
            self.policy.quiet
        };
        let settled = seen.stable
            && self.still.saturating_add(1) >= self.policy.still_captures
            && now.duration_since(self.changed_at) >= quiet;
        match self.phase {
            Phase::Auto => self.seen_auto(now, seen, had_position && moved, settled),
            Phase::Hand | Phase::Lost => {
                let fresh = self
                    .pushed_at
                    .is_none_or(|p| (p - seen.position).abs() >= 0.5);
                if settled && fresh && self.wait != Wait::Push {
                    self.wait = Wait::Push;
                    return Command::Push;
                }
                Command::Wait(self.policy.capture_gap)
            }
            Phase::Ended(end) => Command::End(end),
        }
    }

    fn seen_auto(&mut self, now: Instant, seen: Seen, moved: bool, settled: bool) -> Command {
        match self.wait {
            Wait::Move {
                from,
                target,
                sent,
                repeated,
            } => {
                let delta = seen.position - from;
                if delta.abs() >= 0.5 {
                    // A wheel message can animate through several reports and
                    // land on either side of the target. Keep the command in
                    // flight until a settled capture, never assume its offset.
                    if delta.is_sign_positive() != (target > from) {
                        self.enter_hand();
                        return Command::Wait(self.policy.capture_gap);
                    }
                    if !settled {
                        return self.wait_for_settle(now);
                    }
                    // Two rows are the minimum for a vertical detail check.
                    // The stitcher still has to prove the actual clear overlap.
                    if delta.abs().round() + 2. > self.policy.clear_height {
                        return self.end(End::Early(Why::Lost));
                    }
                    self.pending_since = None;
                    self.wait = Wait::Push;
                    return Command::Push;
                }
                if now.duration_since(sent) < self.policy.move_max {
                    return Command::Wait(self.policy.capture_gap);
                }
                if seen.at_end() {
                    self.wait = Wait::Bottom { left: 2 };
                    return Command::Capture;
                }
                if !repeated {
                    self.wait = Wait::Move {
                        from,
                        target,
                        sent: now,
                        repeated: true,
                    };
                    return Command::ScrollTo(target);
                }
                self.end(End::Early(Why::Stuck))
            }
            Wait::Settle | Wait::Pending { .. } | Wait::Bottom { .. } => {
                // No command is outstanding here, including during an
                // in-place retry or the two bottom confirmations.
                if moved {
                    self.enter_hand();
                    return Command::Wait(self.policy.capture_gap);
                }
                if !settled {
                    return self.wait_for_settle(now);
                }
                match self.wait {
                    Wait::Bottom { left } => {
                        if left <= 1 {
                            return self.end(End::Bottom);
                        }
                        self.wait = Wait::Bottom { left: left - 1 };
                        self.still = 0;
                        Command::Capture
                    }
                    Wait::Pending { since }
                        if now.duration_since(since) >= self.policy.pending_max =>
                    {
                        self.advance(now, seen)
                    }
                    Wait::Pending { since } => {
                        self.pending_since = Some(since);
                        self.wait = Wait::Push;
                        Command::Push
                    }
                    _ => {
                        self.pending_since = None;
                        self.wait = Wait::Push;
                        Command::Push
                    }
                }
            }
            Wait::Push => Command::Wait(self.policy.capture_gap),
        }
    }

    fn wait_for_settle(&mut self, now: Instant) -> Command {
        if now.duration_since(self.changed_at) > self.policy.settle_max + self.policy.quiet {
            return self.end(End::Early(Why::Unsettled));
        }
        Command::Wait(self.policy.capture_gap)
    }

    fn pushed(&mut self, now: Instant, step: Step, pending: bool) -> Command {
        let Some(seen) = self.last_seen else {
            return Command::Capture;
        };
        let before = self.wait;
        self.wait = Wait::Settle;
        self.still = 0;
        match step {
            Step::Invalid => self.end(End::Early(Why::Changed)),
            Step::Limit => self.end(End::Limit),
            Step::Accepted(_) => {
                self.pushed_at = Some(seen.position);
                if self.frontier.is_none_or(|f| seen.position > f) {
                    self.frontier = Some(seen.position);
                }
                match self.phase {
                    Phase::Lost => {
                        self.phase = Phase::Hand;
                        Command::Wait(self.policy.capture_gap)
                    }
                    Phase::Hand => Command::Wait(self.policy.capture_gap),
                    _ => {
                        if self.retry == Retry::SteppedBack {
                            // Back on the last good part: try half a step from it.
                            self.retry = Retry::HalfStep;
                            return self.move_by(now, seen, self.policy.step / 2.0);
                        }
                        self.retry = Retry::None;
                        if pending {
                            let since = match before {
                                Wait::Pending { since } => since,
                                _ => self.pending_since.unwrap_or(now),
                            };
                            self.wait = Wait::Pending { since };
                            return Command::Wait(self.policy.capture_gap);
                        }
                        self.advance(now, seen)
                    }
                }
            }
            Step::Lost => match self.phase {
                Phase::Hand | Phase::Lost => {
                    self.phase = Phase::Lost;
                    Command::Wait(self.policy.capture_gap)
                }
                _ => match self.retry {
                    Retry::None => {
                        self.retry = Retry::Resubmitted;
                        Command::Capture
                    }
                    Retry::Resubmitted => match self.frontier {
                        Some(f) => {
                            self.retry = Retry::SteppedBack;
                            self.send_move(now, seen.position, f)
                        }
                        None => self.end(End::Early(Why::Lost)),
                    },
                    Retry::SteppedBack | Retry::HalfStep => self.end(End::Early(Why::Lost)),
                },
            },
        }
    }

    /// After an accepted push: the next step down, or the bottom check.
    fn advance(&mut self, now: Instant, seen: Seen) -> Command {
        if seen.at_end() {
            self.wait = Wait::Bottom { left: 2 };
            return Command::Capture;
        }
        let step = if self.fast_step() {
            (self.policy.clear_height / 2.).floor().max(1.)
        } else {
            self.policy.step
        };
        self.move_by(now, seen, step)
    }

    fn move_by(&mut self, now: Instant, seen: Seen, by: f64) -> Command {
        let target = (seen.position + by).min(seen.extent);
        self.send_move(now, seen.position, target)
    }

    fn send_move(&mut self, now: Instant, from: f64, target: f64) -> Command {
        self.wait = Wait::Move {
            from,
            target,
            sent: now,
            repeated: false,
        };
        Command::ScrollTo(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page that moves `delay` after a command, and a stitcher answering from a script.
    struct Page {
        now: Instant,
        position: f64,
        extent: f64,
        target: Option<(f64, Instant)>,
        delay: Duration,
        ignore_moves: bool,
        script: Vec<Step>,
        pushes: Vec<f64>,
        moves: Vec<f64>,
    }

    impl Page {
        fn new(extent: f64) -> Page {
            Page {
                now: Instant::now(),
                position: 0.0,
                extent,
                target: None,
                delay: Duration::from_millis(2000),
                ignore_moves: false,
                script: Vec::new(),
                pushes: Vec::new(),
                moves: Vec::new(),
            }
        }

        /// Runs until the flow ends or `limit` commands, calling `each` before every input.
        fn run(
            &mut self,
            flow: &mut ScrollFlow,
            limit: usize,
            mut each: impl FnMut(&mut Page, &mut ScrollFlow) -> Option<Command>,
        ) -> End {
            let mut cmd = flow.on(self.now, Input::Tick);
            for _ in 0..limit {
                if let Some(c) = each(self, flow) {
                    cmd = c;
                }
                let input = match cmd {
                    Command::End(end) => return end,
                    Command::Wait(d) => {
                        self.now += d;
                        Input::Tick
                    }
                    Command::Capture => {
                        self.now += Duration::from_millis(50);
                        if let Some((t, at)) = self.target
                            && self.now >= at
                        {
                            self.position = t.min(self.extent);
                            self.target = None;
                        }
                        Input::Seen(Seen {
                            position: self.position,
                            extent: self.extent,
                            stable: true,
                            still: true,
                        })
                    }
                    Command::Push => {
                        self.pushes.push(self.position);
                        let step = if self.script.is_empty() {
                            Step::Accepted(self.position as usize)
                        } else {
                            self.script.remove(0)
                        };
                        Input::Pushed {
                            step,
                            pending: false,
                        }
                    }
                    Command::ScrollTo(t) => {
                        self.moves.push(t);
                        if !self.ignore_moves {
                            self.target = Some((t, self.now + self.delay));
                        }
                        Input::Tick
                    }
                };
                cmd = flow.on(self.now, input);
            }
            panic!("no end after {limit} commands");
        }
    }

    fn policy() -> Policy {
        Policy::new(900)
    }

    #[test]
    fn auto_scrolls_in_thirds_to_the_bottom_and_confirms_it() {
        let mut page = Page::new(2000.0);
        let mut flow = ScrollFlow::new(policy(), true, page.now);
        let end = page.run(&mut flow, 10_000, |_, _| None);
        assert_eq!(end, End::Bottom);
        assert_eq!(
            page.moves,
            vec![300.0, 600.0, 900.0, 1200.0, 1500.0, 1800.0, 2000.0]
        );
        assert_eq!(
            page.pushes,
            vec![0.0, 300.0, 600.0, 900.0, 1200.0, 1500.0, 1800.0, 2000.0]
        );
    }

    #[test]
    fn a_capture_counts_only_after_quiet_and_three_still_frames() {
        let start = Instant::now();
        let mut flow = ScrollFlow::new(policy(), true, start);
        let seen = Seen {
            position: 0.0,
            extent: 100.0,
            stable: true,
            still: true,
        };
        let ms = |n| start + Duration::from_millis(n);
        let wait = Command::Wait(Duration::from_millis(50));
        assert_eq!(flow.on(ms(0), Input::Seen(seen)), wait);
        assert_eq!(flow.on(ms(50), Input::Seen(seen)), wait);
        // Three matching captures, but only 100 ms after the change.
        assert_eq!(flow.on(ms(100), Input::Seen(seen)), wait);
        // A frame that changed starts the count again.
        let moving = Seen {
            still: false,
            ..seen
        };
        assert_eq!(flow.on(ms(150), Input::Seen(moving)), wait);
        assert_eq!(flow.on(ms(200), Input::Seen(seen)), wait);
        assert_eq!(flow.on(ms(250), Input::Seen(seen)), Command::Push);
    }

    #[test]
    fn the_users_first_scroll_pauses_and_hand_mode_never_moves_the_page() {
        let mut page = Page::new(3000.0);
        let mut flow = ScrollFlow::new(policy(), true, page.now);
        let mut took_over = false;
        let mut moves_by_then = 0;
        let mut scrolled_after = 0;
        let end = page.run(&mut flow, 10_000, |p, f| {
            if !took_over && p.pushes.len() == 2 {
                took_over = true;
                moves_by_then = p.moves.len();
                p.target = None;
                let c = f.on(p.now, Input::UserScrolled);
                assert_eq!(c, Command::Capture);
                assert_eq!(f.phase(), Phase::Hand);
                return Some(c);
            }
            if took_over && p.pushes.len() >= 6 {
                return Some(f.on(p.now, Input::Done));
            }
            if took_over && p.pushes.len() > scrolled_after {
                // After each join the user scrolls 200 px.
                scrolled_after = p.pushes.len();
                p.target = Some((p.position + 200.0, p.now));
            }
            None
        });
        assert_eq!(end, End::Done);
        assert_eq!(
            page.moves.len(),
            moves_by_then,
            "no move after the user took over"
        );
        assert_eq!(page.pushes, vec![0.0, 300.0, 500.0, 700.0, 900.0, 1100.0]);
    }

    #[test]
    fn a_move_nobody_asked_for_is_the_users() {
        let mut page = Page::new(300.0);
        let mut flow = ScrollFlow::new(policy(), true, page.now);
        let mut jumped = false;
        let mut moves = 0;
        let end = page.run(&mut flow, 10_000, |p, f| {
            if !jumped && p.pushes.len() == 2 && p.target.is_none() && p.moves.len() == 1 {
                // The automatic move finished. While confirming the bottom
                // the user moved the page back, with no command outstanding.
                jumped = true;
                p.position = 250.0;
            }
            if jumped && f.phase() == Phase::Hand && moves == 0 {
                moves = p.moves.len();
                return Some(f.on(p.now, Input::Done));
            }
            None
        });
        assert_eq!(end, End::Done);
        assert_eq!(flow.phase(), Phase::Ended(End::Done));
        assert_eq!(moves, 1);
    }

    #[test]
    fn a_lost_join_is_retried_then_steps_back_and_halfway_then_stops() {
        let mut page = Page::new(5000.0);
        page.script = vec![
            Step::Accepted(0),
            Step::Accepted(300),
            Step::Lost,
            Step::Lost,
            Step::Accepted(300),
            Step::Lost,
        ];
        let mut flow = ScrollFlow::new(policy(), true, page.now);
        let end = page.run(&mut flow, 10_000, |_, _| None);
        assert_eq!(end, End::Early(Why::Lost));
        // 300, 600 (lost twice), back to 300, then half a step (150) to 450.
        assert_eq!(page.moves, vec![300.0, 600.0, 300.0, 450.0]);
        assert_eq!(page.pushes, vec![0.0, 300.0, 600.0, 600.0, 300.0, 450.0]);
    }

    #[test]
    fn a_move_that_never_happens_is_sent_twice_then_stops() {
        let mut page = Page::new(5000.0);
        page.ignore_moves = true;
        let mut flow = ScrollFlow::new(policy(), true, page.now);
        let end = page.run(&mut flow, 10_000, |_, _| None);
        assert_eq!(end, End::Early(Why::Stuck));
        assert_eq!(page.moves, vec![300.0, 300.0]);
    }

    #[test]
    fn limit_keeps_invalid_stops_and_cancel_throws_away() {
        for (step, want) in [
            (Step::Limit, End::Limit),
            (Step::Invalid, End::Early(Why::Changed)),
        ] {
            let mut page = Page::new(5000.0);
            page.script = vec![Step::Accepted(0), step];
            let mut flow = ScrollFlow::new(policy(), true, page.now);
            assert_eq!(page.run(&mut flow, 10_000, |_, _| None), want);
            assert!(want.keeps());
        }
        let mut page = Page::new(5000.0);
        let mut flow = ScrollFlow::new(policy(), true, page.now);
        let end = page.run(&mut flow, 10_000, |p, f| {
            (p.pushes.len() == 1).then(|| f.on(p.now, Input::Cancel))
        });
        assert_eq!(end, End::Cancelled);
        assert!(!end.keeps());
    }

    #[test]
    fn hand_lost_waits_for_the_user_and_resumes_on_a_match() {
        let start = Instant::now();
        let mut flow = ScrollFlow::new(policy(), false, start);
        let seen = |p| Seen {
            position: p,
            extent: 9000.0,
            stable: true,
            still: true,
        };
        let mut t = start;
        let mut settle = |flow: &mut ScrollFlow, p: f64| {
            let mut c = Command::Capture;
            for _ in 0..20 {
                t += Duration::from_millis(100);
                c = flow.on(t, Input::Seen(seen(p)));
                if c == Command::Push {
                    break;
                }
            }
            (c, t)
        };
        let (c, t1) = settle(&mut flow, 0.0);
        assert_eq!(c, Command::Push);
        flow.on(
            t1,
            Input::Pushed {
                step: Step::Accepted(0),
                pending: false,
            },
        );
        let (c, t2) = settle(&mut flow, 2500.0);
        assert_eq!(c, Command::Push);
        flow.on(
            t2,
            Input::Pushed {
                step: Step::Lost,
                pending: false,
            },
        );
        assert_eq!(flow.phase(), Phase::Lost);
        let (c, t3) = settle(&mut flow, 600.0);
        assert_eq!(c, Command::Push);
        flow.on(
            t3,
            Input::Pushed {
                step: Step::Accepted(600),
                pending: false,
            },
        );
        assert_eq!(flow.phase(), Phase::Hand);
        // The Auto button hands the page back to Facet.
        flow.on(t3, Input::ToggleAuto);
        assert_eq!(flow.phase(), Phase::Auto);
    }

    #[test]
    fn growing_content_stops_the_run() {
        let start = Instant::now();
        let mut flow = ScrollFlow::new(policy(), false, start);
        let a = Seen {
            position: 0.0,
            extent: 9000.0,
            stable: true,
            still: true,
        };
        flow.on(start, Input::Seen(a));
        let grown = Seen {
            extent: 9037.0,
            ..a
        };
        assert_eq!(
            flow.on(start + Duration::from_millis(50), Input::Seen(grown)),
            Command::End(End::Early(Why::Changed))
        );
    }

    fn sample(position: f64) -> Seen {
        Seen {
            position,
            extent: 5000.,
            stable: true,
            still: true,
        }
    }

    #[test]
    fn animated_landings_use_the_measured_position_until_overlap_runs_out() {
        for delta in [
            1., 133., 266., 300., 399., 450., 798., 898., 899., 900., 1234.,
        ] {
            let start = Instant::now();
            let mut f = ScrollFlow::new(policy(), true, start);
            f.last_position = Some(0.);
            f.frontier = Some(0.);
            assert_eq!(f.send_move(start, 0., 300.), Command::ScrollTo(300.));
            for (i, p) in [delta / 4., delta / 2., delta].into_iter().enumerate() {
                let cmd = f.on(
                    start + Duration::from_millis(i as u64 * 50),
                    Input::Seen(sample(p)),
                );
                assert!(matches!(cmd, Command::Wait(_)));
                assert_eq!(f.phase(), Phase::Auto, "during animation to {delta}");
            }
            let mut cmd = Command::Capture;
            for k in 3..=7 {
                cmd = f.on(
                    start + Duration::from_millis(k * 50),
                    Input::Seen(sample(delta)),
                );
            }
            if delta >= 899. {
                assert_eq!(cmd, Command::End(End::Early(Why::Lost)));
            } else {
                assert_eq!(cmd, Command::Push);
                assert_eq!(
                    f.on(
                        start + Duration::from_millis(350),
                        Input::Pushed {
                            step: Step::Accepted(delta as usize),
                            pending: false
                        }
                    ),
                    Command::ScrollTo(delta + 300.)
                );
            }
        }
    }

    #[test]
    fn opposite_motion_is_hand_even_during_an_automatic_return() {
        for (target, actual) in [(600., 167.), (0., 433.)] {
            let now = Instant::now();
            let mut f = ScrollFlow::new(policy(), true, now);
            f.last_position = Some(300.);
            f.send_move(now, 300., target);
            f.on(now, Input::Seen(sample(actual)));
            assert_eq!(f.phase(), Phase::Hand);
        }
    }

    #[test]
    fn only_known_plain_pages_take_a_faster_step_after_three_matching_samples() {
        for plain in [false, true] {
            let now = Instant::now();
            let mut f = ScrollFlow::new(policy(), true, now);
            f.set_plain_text(plain);
            let delay = if plain { 150 } else { 250 };
            for t in (0..delay).step_by(50) {
                assert!(matches!(
                    f.on(now + Duration::from_millis(t), Input::Seen(sample(0.))),
                    Command::Wait(_)
                ));
            }
            let t = now + Duration::from_millis(delay);
            assert_eq!(f.on(t, Input::Seen(sample(0.))), Command::Push);
            let step = if plain { 450. } else { 300. };
            assert_eq!(
                f.on(
                    t,
                    Input::Pushed {
                        step: Step::Accepted(0),
                        pending: false
                    }
                ),
                Command::ScrollTo(step)
            );
            f.set_plain_text(false);
            for ms in (0..250).step_by(50) {
                assert!(matches!(
                    f.on(t + Duration::from_millis(ms), Input::Seen(sample(step))),
                    Command::Wait(_)
                ));
            }
            let t = t + Duration::from_millis(250);
            assert_eq!(f.on(t, Input::Seen(sample(step))), Command::Push);
            assert_eq!(
                f.on(
                    t,
                    Input::Pushed {
                        step: Step::Accepted(step as usize),
                        pending: false
                    }
                ),
                Command::ScrollTo(step + 300.)
            );
        }
    }

    #[test]
    fn pending_images_never_get_the_plain_text_shortcut() {
        let start = Instant::now();
        let mut f = ScrollFlow::new(policy(), true, start);
        f.set_plain_text(true);
        f.last_seen = Some(sample(0.));
        f.last_position = Some(0.);
        f.wait = Wait::Push;
        f.on(
            start,
            Input::Pushed {
                step: Step::Accepted(0),
                pending: true,
            },
        );
        for t in (0..=150).step_by(50) {
            assert!(matches!(
                f.on(start + Duration::from_millis(t), Input::Seen(sample(0.))),
                Command::Wait(_)
            ));
        }
        assert_eq!(
            f.on(start + Duration::from_secs(2), Input::Seen(sample(0.))),
            Command::ScrollTo(300.)
        );
    }
}
