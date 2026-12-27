//! The scrolling capture's decisions, without Windows: when to capture, when a capture is
//! settled enough to join, when to move the page, when the user has taken over, and when the
//! run ends. The session around it reads the scroll report, takes frames, moves the page and
//! feeds the stitcher; this only says what to do next. Time comes in as an `Instant`, so tests
//! drive it with a fake clock.
//!
//! Fallback for ambiguous frames, growth, pending media and recovery steps:
//! the policy is the stitcher author's (r1222 `scroll-astra.md`, "Policy for a Facet-driven
//! trial"): a capture counts only when the report on both sides of it is the same and three
//! captures 50 ms apart match outside media, at least 250 ms after the last move (150 ms
//! for verified plain text). Unresolved media get up to 2 s. A part of the page
//! that never stands still is joined as it is after the same time. A lost join is
//! retried once, then one step back and one half step, then the run stops and keeps
//! what it has. A page that grew near its end gets a moment to grow again before
//! the end counts.
//!
//! Every wait for a still picture has its own start: it begins with the first capture that
//! is not settled and ends with the next move or push. The bottom is reached only when
//! the page's own report says so and the picture reaches that place.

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
    /// A shorter wait to confirm uncertain rows after Done.
    pub settle_confirm: Duration,
    /// The longest a move may take to start (a provider can block before it moves).
    pub move_max: Duration,
    /// The same for the first move by wheel messages, which nothing blocks: a part that no
    /// turn moves (a clipped box says that it scrolls, too) is given up soon.
    pub first_move_max: Duration,
    /// The longest to wait for images that are still loading.
    pub pending_max: Duration,
    /// How long the end of a page that has grown must last.
    pub growth_max: Duration,
    /// The longest to look at the end of a page that goes on changing its length there.
    pub end_max: Duration,
    /// The longest Facet scrolls without a single new row. Nothing the page does on its own
    /// makes this longer.
    pub idle_max: Duration,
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
            settle_confirm: Duration::from_millis(600),
            // Edge on the hidden desktop moves 2.0 s after the call (part 1 of r1222).
            move_max: Duration::from_secs(4),
            first_move_max: Duration::from_millis(1250),
            pending_max: Duration::from_secs(2),
            growth_max: Duration::from_millis(1500),
            end_max: Duration::from_secs(6),
            idle_max: Duration::from_secs(15),
        }
    }
}

/// Where the run is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Facet moves the page.
    Running,
    /// Done was pressed with unconfirmed rows. Look again without moving.
    Confirming,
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
    /// Another program's window stayed over the part (the session ends the run with it).
    Covered,
    /// The page cannot be moved in steps small enough to join.
    CannotScroll,
    /// The user moved the page.
    UserScrolled,
    /// The part was at its end when the run should have begun: nothing was captured.
    AtEnd,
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
    /// Check uncertain rows after Done.
    Confirm,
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
    /// They name different places: the frame belongs to neither.
    pub moving: bool,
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
    /// For a move to start after a command. `back`: to the last joined part, from wherever
    /// the view is, so its length says nothing about whether the next frame can join.
    Move {
        from: f64,
        target: f64,
        sent: Instant,
        repeated: bool,
        back: bool,
    },
    /// For the stitcher's answer.
    Push,
    /// For unresolved media, refreshing in place.
    Pending { since: Instant },
    /// For two more settled readings at the bottom.
    Bottom { left: u8, since: Instant },
}

/// The run's state.
pub(crate) struct ScrollFlow {
    policy: Policy,
    plain_text: bool,
    /// This step already added rows verified against the moving picture.
    rolling: bool,
    manual: bool,
    lost_place: bool,
    /// How long the page must have stood still at least ([`Self::set_rest`]).
    rest: Duration,
    phase: Phase,
    wait: Wait,
    /// Last position change seen, and that position.
    changed_at: Instant,
    last_position: Option<f64>,
    /// When the wait for a still picture that is going on began, and the captures since.
    unsettled_since: Option<(Instant, u8)>,
    /// When the position last changed: a page that only changes its length stands still.
    moved_at: Instant,
    /// Matching captures in a row since the last change, and when the first of them was.
    still: u8,
    still_since: Option<Instant>,
    /// The same, whatever the page's length did.
    calm: u8,
    /// Direction of the automatic move until its landing is accepted, including retries.
    direction: Option<f64>,
    /// A change in length can move the page in either direction, even on a later report.
    resized_since_move: bool,
    /// When the page's end was first reached, and how far the picture went then.
    end_since: Option<(Instant, f64)>,
    /// Since when Facet scrolls without a new row, and where the picture's last view began.
    gain: (Option<Instant>, usize),
    /// Greatest accepted position.
    frontier: Option<f64>,
    last_seen: Option<Seen>,
    /// Joins lost, and steps back taken, since the picture last grew: again, a step back, a
    /// half step from there, then the end.
    lost: u8,
    stepped_back: bool,
    /// The page has grown while it was scrolled.
    grew: bool,
    /// When the media now being waited for were first found unresolved.
    pending_since: Option<Instant>,
    /// Wheel messages move this part and none has yet ([`Policy::first_move_max`]).
    unproven: bool,
}

impl ScrollFlow {
    pub(crate) fn new(policy: Policy, now: Instant) -> ScrollFlow {
        ScrollFlow {
            policy,
            plain_text: false,
            rolling: false,
            manual: false,
            lost_place: false,
            rest: Duration::ZERO,
            phase: Phase::Running,
            wait: Wait::Settle,
            changed_at: now,
            last_position: None,
            unsettled_since: None,
            moved_at: now,
            still: 0,
            still_since: None,
            calm: 0,
            direction: None,
            resized_since_move: false,
            end_since: None,
            gain: (None, 0),
            frontier: None,
            last_seen: None,
            lost: 0,
            stepped_back: false,
            grew: false,
            pending_since: None,
            unproven: false,
        }
    }

    /// Start following the user, or resume automatic moves after a fresh
    /// capture. Never carry a calibration or retry across a takeover.
    pub(crate) fn manual(&mut self, now: Instant, manual: bool) {
        if self.manual == manual || self.phase != Phase::Running {
            return;
        }
        self.manual = manual;
        self.wait = Wait::Settle;
        self.direction = None;
        self.unsettled_since = None;
        self.rolling = false;
        self.stepped_back = false;
        self.resized_since_move = false;
        self.pending_since = None;
        self.lost = 0;
        self.gain.0 = Some(now);
    }

    pub(crate) fn lost_place(&self) -> bool {
        self.lost_place
    }

    /// Only a forward step is eligible for joining in flight. A retry or a
    /// change of layout always gets the full landing and recovery policy.
    pub(crate) fn following(&self) -> bool {
        matches!(self.wait, Wait::Move { back: false, .. })
            && !self.resized_since_move
            && !self.stepped_back
            && self.lost == 0
    }

    /// Keep the wheel command outstanding. A measured strip is progress, not
    /// evidence of where a notch lands or of where the page ends.
    pub(crate) fn extended(&mut self, now: Instant, position: f64, offset: usize) {
        self.rolling = true;
        self.lost_place = false;
        self.frontier = Some(position);
        self.gain = (Some(now), offset);
    }

    /// The first move is on its way as wheel messages.
    pub(crate) fn tries_the_wheel(&mut self) {
        self.unproven = true;
    }

    /// The picture reaches where the view is now, or further: the page may have shrunk.
    fn joined_here(&self, seen: Seen) -> bool {
        self.frontier.is_some_and(|f| seen.position - f < 0.5)
    }

    /// Set before each Seen. Only opt in for a complete text report with
    /// no visible media and no pending loads. Other callers keep thirds.
    pub(crate) fn set_plain_text(&mut self, plain: bool) {
        self.plain_text = plain;
    }

    /// Set before each Seen: how long the page must have stood still for this one to count
    /// as settled, when that is more than the usual time (Facet's own step stands short of
    /// where it should end).
    pub(crate) fn set_rest(&mut self, rest: Duration) {
        self.rest = rest;
    }

    /// How long pictures that are still blank are waited for.
    pub(crate) fn pending_max(&self) -> Duration {
        self.policy.pending_max
    }

    /// Updates the frontier when browser scroll anchoring shifts the last
    /// joined view's reported position from `from` to `to` while its pixels stay the same.
    pub(crate) fn anchored(&mut self, from: f64, to: f64) {
        if self.frontier.is_some_and(|f| (f - from).abs() < 0.5) {
            self.frontier = Some(to);
        }
    }

    fn fast_step(&self) -> bool {
        self.plain_text
            && self.phase == Phase::Running
            && self.lost == 0
            && !matches!(self.wait, Wait::Pending { .. })
            && self.pending_since.is_none()
    }

    /// Advances the flow with one input; returns what to do next.
    pub(crate) fn on(&mut self, now: Instant, input: Input) -> Command {
        if let Phase::Ended(end) = self.phase {
            return Command::End(end);
        }
        match input {
            Input::Cancel => return self.end(End::Cancelled),
            Input::Done => return self.end(End::Done),
            Input::UserScrolled => return self.end(End::Early(Why::UserScrolled)),
            Input::Confirm => {
                self.phase = Phase::Confirming;
                self.wait = Wait::Settle;
                (self.still, self.still_since) = (0, None);
                self.unsettled_since = None;
            }
            Input::Seen(seen) => return self.seen(now, seen),
            Input::Pushed { step, pending } => return self.pushed(now, step, pending),
            Input::Tick => {}
        }
        self.next(now)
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
        let from = self.last_position;
        if moved {
            (self.changed_at, self.moved_at) = (now, now);
            self.last_position = Some(seen.position);
            (self.still, self.calm) = (0, 0);
            self.unsettled_since = None;
        }
        // The content grew or shrank. A browser may then move the page to keep what shows in
        // its place: that is not the user.
        let by = self.last_seen.map_or(0.0, |last| seen.extent - last.extent);
        let resized = by.abs() > 0.5;
        if resized {
            self.still = 0;
            self.changed_at = now;
            self.grew |= by > 0.0;
            self.resized_since_move = true;
        }
        self.last_seen = Some(seen);
        if seen.stable && seen.still && !moved {
            self.still = self.still.saturating_add(1);
        } else if !seen.stable || !seen.still {
            self.still = 0;
        }
        if !seen.still || seen.moving {
            self.calm = 0;
        } else if !moved {
            self.calm = self.calm.saturating_add(1);
        }
        let quiet = if self.fast_step() {
            Duration::from_millis(150)
        } else {
            self.policy.quiet
        }
        .max(self.rest);
        // A page that goes on changing its length below the view shows the same picture.
        let since = self.still_since.filter(|_| self.still > 0).unwrap_or(now);
        self.still_since = Some(since);
        // Where every look at the page takes long, two far enough apart say as much as three.
        let apart = now.duration_since(since) >= self.policy.quiet * 4 / 5;
        let settled = (seen.stable
            && (self.still.saturating_add(1) >= self.policy.still_captures
                || (self.still > 0 && apart))
            && now.duration_since(self.changed_at) >= quiet)
            || (self.calm > self.policy.still_captures * 2
                && now.duration_since(self.moved_at) >= quiet * 3);
        if settled {
            self.unsettled_since = None;
        }
        match self.phase {
            Phase::Running if self.manual => {
                // Scrolling back over the picture never shortens it. Keep
                // looking at the last certain view, even after a large jump.
                if let Some(frontier) = self.frontier {
                    let distance = seen.position - frontier;
                    if distance < 0.5 {
                        self.lost_place = false;
                        if self.pending_since.is_none() || distance < -0.5 {
                            return Command::Wait(self.policy.capture_gap);
                        }
                    } else if distance + 2. > self.policy.clear_height {
                        self.lost_place = true;
                        return Command::Wait(self.policy.capture_gap);
                    }
                }
                if (self.frontier.is_none() && seen.stable && !seen.moving)
                    || settled
                    || self.settled_enough(now, seen)
                {
                    self.wait = Wait::Push;
                    return Command::Push;
                }
                Command::Wait(self.policy.capture_gap)
            }
            Phase::Running => {
                let since = *self.gain.0.get_or_insert(now);
                if now.duration_since(since) >= self.policy.idle_max {
                    return if seen.at_end() && self.joined_here(seen) {
                        self.end(End::Bottom)
                    } else {
                        self.end(End::Early(Why::Changed))
                    };
                }
                // A Wait or a refused first try is no landing. A wheel step need not
                // stop at the target, and anchoring can move even against it. Explicit
                // input still takes over immediately in on().
                let own = self.resized_since_move
                    || self
                        .direction
                        .zip(from)
                        .is_some_and(|(direction, from)| (seen.position - from) * direction > 0.0);
                self.seen_auto(now, seen, had_position && moved && !own, settled, resized)
            }
            Phase::Confirming => {
                if self.wait != Wait::Push && (settled || self.settled_enough(now, seen)) {
                    self.wait = Wait::Push;
                    return Command::Push;
                }
                Command::Wait(self.policy.capture_gap)
            }
            Phase::Ended(end) => Command::End(end),
        }
    }

    fn seen_auto(
        &mut self,
        now: Instant,
        seen: Seen,
        moved: bool,
        settled: bool,
        resized: bool,
    ) -> Command {
        match self.wait {
            Wait::Move {
                from,
                target,
                sent,
                repeated,
                back,
            } => {
                let delta = seen.position - from;
                if delta.abs() >= 0.5 {
                    self.unproven = false;
                    // A wheel message can animate through several reports and
                    // land on either side of the target. Keep the command in
                    // flight until a settled capture, never assume its offset.
                    if delta.is_sign_positive() != (target > from) && !self.resized_since_move {
                        return self.end(End::Early(Why::UserScrolled));
                    }
                    // A pixel-confirmed frontier can release the next wheel
                    // command without waiting for the entire view to go quiet.
                    // Give a notch its animation time, and never calibrate from
                    // a torn report, a short step or a frame ahead of its report.
                    let caught_up = self.rolling
                        && self.following()
                        && seen.stable
                        && !seen.moving
                        && self.rest.is_zero()
                        && self
                            .frontier
                            .is_some_and(|p| (p - seen.position).abs() < 0.5)
                        && now.duration_since(sent) >= Duration::from_millis(240);
                    if !caught_up && !settled && !self.settled_enough(now, seen) {
                        return Command::Wait(self.policy.capture_gap);
                    }
                    // Two rows are the minimum for a vertical detail check.
                    // The stitcher still has to prove the actual clear overlap.
                    if back {
                        // Still further below the picture's end than a frame can join
                        // (a notch at a time, or the most one move may send): the next
                        // move back, not a frame that cannot join.
                        if let Some(f) = self.frontier
                            && seen.position - f + 2. > self.policy.clear_height
                        {
                            return self.send_move(now, seen.position, f, true);
                        }
                    } else if delta.abs().round() + 2. > self.policy.clear_height {
                        // Further than a frame can join. Back to where the picture ends,
                        // once. A second overshoot means Facet cannot step finely enough.
                        return match self.frontier {
                            Some(f) if !self.stepped_back => {
                                self.stepped_back = true;
                                self.send_move(now, seen.position, f, true)
                            }
                            _ => self.end(End::Early(Why::CannotScroll)),
                        };
                    }
                    self.pending_since = None;
                    self.wait = Wait::Push;
                    return Command::Push;
                }
                let most = if self.unproven {
                    self.policy.first_move_max
                } else {
                    self.policy.move_max
                };
                if now.duration_since(sent) < most {
                    return Command::Wait(self.policy.capture_gap);
                }
                // The page's own report says it is at its end, and the picture reaches it.
                if seen.at_end() && self.joined_here(seen) {
                    return self.at_bottom(now);
                }
                if !repeated {
                    self.wait = Wait::Move {
                        from,
                        target,
                        sent: now,
                        repeated: true,
                        back,
                    };
                    return Command::ScrollTo(target);
                }
                // Two moves left the page where it stood.
                self.end(End::Early(Why::CannotScroll))
            }
            Wait::Settle | Wait::Pending { .. } | Wait::Bottom { .. } => {
                // Motion unexplained by our move or a change in the page.
                if moved {
                    return self.end(End::Early(Why::UserScrolled));
                }
                if (resized || !seen.at_end() || !self.joined_here(seen))
                    && matches!(self.wait, Wait::Bottom { .. })
                {
                    self.wait = Wait::Settle;
                }
                if !settled && !self.settled_enough(now, seen) {
                    return Command::Wait(self.policy.capture_gap);
                }
                match self.wait {
                    Wait::Bottom { left, since } => {
                        if left > 1 {
                            self.wait = Wait::Bottom {
                                left: left - 1,
                                since,
                            };
                            self.still = 0;
                            return Command::Capture;
                        }
                        if self.grew && now.duration_since(since) < self.policy.growth_max {
                            return Command::Wait(self.policy.capture_gap);
                        }
                        self.end(End::Bottom)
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

    /// The page has not settled. Whether it stands in one place and only something on it
    /// keeps moving, for longer than any page needs to settle: then this view has to do.
    /// Seen several times in that time: a PC that stood still itself has shown nothing.
    fn settled_enough(&mut self, now: Instant, seen: Seen) -> bool {
        let (since, looks) = self.unsettled_since.get_or_insert((now, 0));
        *looks = looks.saturating_add(1);
        let (times, most) = if self.phase == Phase::Running {
            (self.policy.still_captures * 2, self.policy.settle_max)
        } else {
            (self.policy.still_captures - 1, self.policy.settle_confirm)
        };
        !seen.moving
            && *looks > times
            && now.duration_since(self.moved_at) > most
            && now.duration_since(*since) > most * 3 / 4
    }

    /// The page's end, and the picture reaches it: looked at twice more. A page that goes on
    /// changing its length there, and shows nothing new, is not looked at for ever.
    fn at_bottom(&mut self, now: Instant) -> Command {
        let frontier = self.frontier.unwrap_or(0.0);
        match self.end_since {
            Some((since, was)) if frontier - was < self.policy.step / 2.0 => {
                if now.duration_since(since) >= self.policy.end_max {
                    return self.end(End::Bottom);
                }
            }
            _ => self.end_since = Some((now, frontier)),
        }
        self.wait = Wait::Bottom {
            left: 2,
            since: now,
        };
        Command::Capture
    }

    fn pushed(&mut self, now: Instant, step: Step, pending: bool) -> Command {
        let Some(seen) = self.last_seen else {
            return Command::Capture;
        };
        if self.manual && self.phase == Phase::Running {
            self.wait = Wait::Settle;
            match step {
                Step::Limit => return self.end(End::Limit),
                Step::Invalid => return self.end(End::Early(Why::Changed)),
                Step::Accepted(offset) => {
                    self.extended(now, seen.position, offset);
                    self.pending_since = pending.then(|| self.pending_since.unwrap_or(now));
                }
                Step::Lost => self.lost_place = true,
                Step::Wait => {}
            }
            return Command::Wait(self.policy.capture_gap);
        }
        let before = self.wait;
        self.wait = Wait::Settle;
        (self.still, self.calm) = (0, 0);
        self.unsettled_since = None;
        match step {
            Step::Wait => Command::Wait(self.policy.capture_gap),
            Step::Accepted(_) | Step::Lost if self.phase == Phase::Confirming => {
                Command::Wait(self.policy.capture_gap)
            }
            Step::Invalid => self.end(End::Early(Why::Changed)),
            Step::Limit => self.end(End::Limit),
            Step::Accepted(offset) => {
                self.direction = None;
                if offset > self.gain.1 {
                    self.gain = (Some(now), offset);
                }
                if self.frontier.is_none_or(|f| seen.position > f + 0.5) {
                    self.frontier = Some(seen.position);
                    self.lost = 0;
                    self.stepped_back = false;
                }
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
            Step::Lost => {
                self.lost += 1;
                match self.frontier {
                    Some(_) if self.lost == 1 => Command::Capture,
                    // Not where the picture ends (the view changed in place): there is
                    // no step back to take from there.
                    Some(f) if self.lost == 2 && (f - seen.position).abs() >= 0.5 => {
                        self.stepped_back = true;
                        self.send_move(now, seen.position, f, true)
                    }
                    _ => self.end(End::Early(Why::Lost)),
                }
            }
        }
    }

    /// After an accepted push: the next step down, or the bottom check.
    fn advance(&mut self, now: Instant, seen: Seen) -> Command {
        if seen.at_end() && self.joined_here(seen) {
            return self.at_bottom(now);
        }
        // A wheel step back went past the end of the picture. Return there first.
        if let Some(f) = self.frontier
            && f - seen.position >= 0.5
        {
            return self.send_move(now, seen.position, f, true);
        }

        let step = if self.stepped_back {
            // Back on the last good part: half a step from it.
            self.policy.step / 2.0
        } else if self.fast_step() {
            (self.policy.clear_height / 2.).floor().max(1.)
        } else {
            self.policy.step
        };
        self.move_by(now, seen, step)
    }

    fn move_by(&mut self, now: Instant, seen: Seen, by: f64) -> Command {
        let target = (seen.position + by).min(seen.extent);
        self.send_move(now, seen.position, target, false)
    }

    fn send_move(&mut self, now: Instant, from: f64, target: f64, back: bool) -> Command {
        self.unsettled_since = None;
        self.rolling = false;
        self.direction = Some((target - from).signum());
        self.resized_since_move = false;
        self.wait = Wait::Move {
            from,
            target,
            sent: now,
            repeated: false,
            back,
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
                            moving: false,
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
        let mut flow = ScrollFlow::new(policy(), page.now);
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
        let mut flow = ScrollFlow::new(policy(), start);
        let seen = Seen {
            position: 0.0,
            extent: 100.0,
            stable: true,
            moving: false,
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
    fn the_users_first_scroll_ends_the_run_before_another_move() {
        let mut page = Page::new(3000.0);
        let mut flow = ScrollFlow::new(policy(), page.now);
        let end = page.run(&mut flow, 10_000, |p, f| {
            (p.pushes.len() == 2).then(|| f.on(p.now, Input::UserScrolled))
        });
        assert_eq!(end, End::Early(Why::UserScrolled));
        assert_eq!(page.pushes, [0., 300.]);
        assert_eq!(page.moves, [300.]);
    }

    #[test]
    fn a_move_nobody_asked_for_is_the_users() {
        let mut page = Page::new(300.0);
        let mut flow = ScrollFlow::new(policy(), page.now);
        let mut jumped = false;
        let end = page.run(&mut flow, 10_000, |p, _| {
            if !jumped && p.pushes.len() == 2 && p.target.is_none() && p.moves.len() == 1 {
                // The automatic move finished. While confirming the bottom
                // the user moved the page back, with no command outstanding.
                jumped = true;
                p.position = 250.0;
            }
            None
        });
        assert_eq!(end, End::Early(Why::UserScrolled));
        assert_eq!(flow.phase, Phase::Ended(end));
        assert_eq!(page.moves.len(), 1);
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
        let mut flow = ScrollFlow::new(policy(), page.now);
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
        let mut flow = ScrollFlow::new(policy(), page.now);
        let end = page.run(&mut flow, 10_000, |_, _| None);
        assert_eq!(end, End::Early(Why::CannotScroll));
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
            let mut flow = ScrollFlow::new(policy(), page.now);
            assert_eq!(page.run(&mut flow, 10_000, |_, _| None), want);
            assert!(want.keeps());
        }
        let mut page = Page::new(5000.0);
        let mut flow = ScrollFlow::new(policy(), page.now);
        let end = page.run(&mut flow, 10_000, |p, f| {
            (p.pushes.len() == 1).then(|| f.on(p.now, Input::Cancel))
        });
        assert_eq!(end, End::Cancelled);
        assert!(!end.keeps());
    }

    /// A list that loads more as its end comes near, twice: the run goes on each time, and
    /// ends once the end has lasted for a moment.
    #[test]
    fn a_page_that_grows_is_followed_to_its_real_end() {
        let mut page = Page::new(1000.0);
        let mut flow = ScrollFlow::new(policy(), page.now);
        let mut near = None;
        let end = page.run(&mut flow, 10_000, |p, _| {
            if p.position >= p.extent && p.extent < 3000.0 {
                let since = *near.get_or_insert(p.now);
                // The first time at once, the second time after a second at the end.
                if p.extent < 2000.0 || p.now - since > Duration::from_secs(1) {
                    p.extent += 1000.0;
                    near = None;
                }
            }
            None
        });
        assert_eq!(end, End::Bottom);
        assert_eq!(page.pushes.last(), Some(&3000.0));
    }

    /// A step back that goes past the last joined part, on a page where the next view never
    /// joins: the run ends instead of going to and fro.
    #[test]
    fn a_step_back_that_goes_too_far_never_repeats() {
        let mut page = Page::new(5000.0);
        page.script = vec![Step::Accepted(0), Step::Accepted(300)];
        let mut flow = ScrollFlow::new(policy(), page.now);
        let end = page.run(&mut flow, 2000, |p, _| {
            if p.script.is_empty() {
                p.script = vec![if p.position > 300.0 {
                    Step::Lost
                } else {
                    Step::Accepted(300)
                }];
            }
            // Back to 300 lands at 33.
            if let Some((to, _)) = &mut p.target
                && *to < p.position
            {
                *to = 33.0;
            }
            None
        });
        assert_eq!(end, End::Early(Why::Lost));
        assert!(page.moves.len() < 10, "{:?}", page.moves);
    }

    fn sample(position: f64) -> Seen {
        Seen {
            position,
            extent: 5000.,
            stable: true,
            moving: false,
            still: true,
        }
    }

    #[test]
    fn animated_landings_use_the_measured_position_until_overlap_runs_out() {
        for delta in [
            1., 133., 266., 300., 399., 450., 798., 898., 899., 900., 1234.,
        ] {
            let start = Instant::now();
            let mut f = ScrollFlow::new(policy(), start);
            f.last_position = Some(0.);
            f.frontier = Some(0.);
            assert_eq!(f.send_move(start, 0., 300., false), Command::ScrollTo(300.));
            for (i, p) in [delta / 4., delta / 2., delta].into_iter().enumerate() {
                let cmd = f.on(
                    start + Duration::from_millis(i as u64 * 50),
                    Input::Seen(sample(p)),
                );
                assert!(matches!(cmd, Command::Wait(_)));
                assert_eq!(f.phase, Phase::Running, "during animation to {delta}");
            }
            let mut cmd = Command::Capture;
            for k in 3..=7 {
                cmd = f.on(
                    start + Duration::from_millis(k * 50),
                    Input::Seen(sample(delta)),
                );
            }
            if delta >= 899. {
                // Further than a frame can join: back to where the picture ends.
                assert_eq!(cmd, Command::ScrollTo(0.));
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
    fn a_step_can_finish_after_growth_and_several_waits() {
        let start = Instant::now();
        let mut f = ScrollFlow::new(policy(), start);
        f.last_seen = Some(sample(1800.));
        f.last_position = Some(1800.);
        f.frontier = Some(1800.);
        f.send_move(start, 1800., 2100., false);
        let mut waits = 0;
        for ms in (50..=1000).step_by(50) {
            let now = start + Duration::from_millis(ms);
            let seen = Seen {
                extent: 5211.,
                ..sample(2139.)
            };
            if f.on(now, Input::Seen(seen)) == Command::Push {
                f.on(
                    now,
                    Input::Pushed {
                        step: Step::Wait,
                        pending: false,
                    },
                );
                waits += 1;
                if waits == 3 {
                    break;
                }
            }
        }
        assert_eq!(waits, 3);
        let now = start + Duration::from_millis(1050);
        f.on(
            now,
            Input::Seen(Seen {
                extent: 5211.,
                ..sample(2211.)
            }),
        );
        assert_eq!(f.phase, Phase::Running);
        f.on(now, Input::UserScrolled);
        assert_eq!(f.phase, Phase::Ended(End::Early(Why::UserScrolled)));
    }

    #[test]
    fn opposite_motion_stops_even_during_an_automatic_return() {
        for (target, actual) in [(600., 167.), (0., 433.)] {
            let now = Instant::now();
            let mut f = ScrollFlow::new(policy(), now);
            f.last_position = Some(300.);
            f.send_move(now, 300., target, false);
            f.on(now, Input::Seen(sample(actual)));
            assert_eq!(f.phase, Phase::Ended(End::Early(Why::UserScrolled)));
        }
    }

    #[test]
    fn only_known_plain_pages_take_a_faster_step_after_three_matching_samples() {
        for plain in [false, true] {
            let now = Instant::now();
            let mut f = ScrollFlow::new(policy(), now);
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

    /// A view that no longer lines up at the very place the picture ends (it changed in
    /// place) ends the run after one more try, at once: there is nowhere to step back to.
    #[test]
    fn lost_in_place_ends_without_a_step_back() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut f = ScrollFlow::new(policy(), start);
        f.frontier = Some(300.);
        f.last_position = Some(300.);
        f.last_seen = Some(sample(300.));
        f.wait = Wait::Push;
        let lost = Input::Pushed {
            step: Step::Lost,
            pending: false,
        };
        assert_eq!(f.on(at(0), lost), Command::Capture);
        let mut cmd = Command::Capture;
        for ms in [50, 100, 150, 200, 250, 300] {
            cmd = f.on(at(ms), Input::Seen(sample(300.)));
            if cmd == Command::Push {
                break;
            }
        }
        assert_eq!(cmd, Command::Push);
        // Lost again: the end, not a move to where the page already is.
        assert_eq!(f.on(at(310), lost), Command::End(End::Early(Why::Lost)));
    }

    /// A wait for a still picture counts from its own first capture, not from the last
    /// time the page moved. A page that never stands still is joined as it is.
    #[test]
    fn a_wait_for_a_still_picture_starts_when_it_begins() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // A picture that keeps changing at one position: taken as it is after its time.
        let mut f = ScrollFlow::new(policy(), start);
        let moving = Seen {
            still: false,
            ..sample(0.)
        };
        let pushed = (5000..7500)
            .step_by(50)
            .find(|ms| f.on(at(*ms), Input::Seen(moving)) == Command::Push);
        assert_eq!(pushed, Some(7050));
    }

    /// Facet takes the page while the view is far from where the picture ends: its first
    /// move goes there, however far, and landing there is no "lost".
    #[test]
    fn auto_goes_back_to_where_the_picture_ends_from_anywhere() {
        for from in [100., 2600.] {
            let start = Instant::now();
            let at = |ms: u64| start + Duration::from_millis(ms);
            let mut f = ScrollFlow::new(policy(), start);
            f.frontier = Some(1200.);
            f.last_position = Some(from);
            f.last_seen = Some(sample(from));
            f.wait = Wait::Push;
            let lost = from > 1200.;
            // Below the end the frame does not join: lost, tried again, then back. Above
            // it there is nothing new: the session says so, and the flow goes back.
            let answer = |f: &mut ScrollFlow, ms| {
                f.on(
                    at(ms),
                    Input::Pushed {
                        step: if lost {
                            Step::Lost
                        } else {
                            Step::Accepted(1200)
                        },
                        pending: false,
                    },
                )
            };
            let mut cmd = answer(&mut f, 0);
            if lost {
                assert_eq!(cmd, Command::Capture);
                for ms in [50, 100, 150, 200, 250, 300] {
                    cmd = f.on(at(ms), Input::Seen(sample(from)));
                    if cmd == Command::Push {
                        break;
                    }
                }
                assert_eq!(cmd, Command::Push);
                cmd = answer(&mut f, 310);
            }
            assert_eq!(cmd, Command::ScrollTo(1200.), "from {from}");
            // It lands 1100 or 1400 px away, more than a frame: still a push, not an end.
            let mut cmd = Command::Capture;
            for ms in [400, 450, 500, 550, 600, 650, 700] {
                cmd = f.on(at(ms), Input::Seen(sample(1200.)));
                if cmd == Command::Push {
                    break;
                }
            }
            assert_eq!(cmd, Command::Push, "from {from}");
        }
    }

    /// The second look's S3 and S4, as the flow sees them. A move back that lands still
    /// more than a frame below the picture's end is followed by the next move back, not by
    /// a frame that cannot join. A move back that moves nothing at the page's own end is
    /// not the bottom. A step that goes further than a frame goes back only once.
    #[test]
    fn what_facet_cannot_move_stops_the_run_and_the_bottom_needs_the_picture() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let settle = |f: &mut ScrollFlow, from: u64, position: f64| {
            let mut cmd = Command::Capture;
            for ms in (from..from + 600).step_by(50) {
                cmd = f.on(at(ms), Input::Seen(sample(position)));
                if !matches!(cmd, Command::Wait(_)) {
                    break;
                }
            }
            cmd
        };
        let back_from = |position: f64| {
            let mut f = ScrollFlow::new(policy(), start);
            f.frontier = Some(300.);
            f.last_position = Some(position);
            f.last_seen = Some(sample(position));
            assert_eq!(
                f.send_move(start, position, 300., true),
                Command::ScrollTo(300.)
            );
            f
        };
        // One notch back from 2,300 lands at 2,167: on, to 300 again.
        let mut f = back_from(2300.);
        assert_eq!(settle(&mut f, 50, 2167.), Command::ScrollTo(300.));
        // Within a frame of the picture's end: now a frame can join.
        assert_eq!(settle(&mut f, 700, 1100.), Command::Push);

        // The page says bottom but the picture falls short.
        let mut f = back_from(5000.);
        let mut cmd = Command::Capture;
        let mut asked = 1;
        for ms in (50..9000).step_by(50) {
            cmd = f.on(at(ms), Input::Seen(sample(5000.)));
            asked += usize::from(cmd == Command::ScrollTo(300.));
            if matches!(cmd, Command::End(_)) {
                break;
            }
        }
        assert_eq!(asked, 2);
        assert_eq!(cmd, Command::End(End::Early(Why::CannotScroll)));

        // A step that lands 1,234 px on (a frame is 900): back once.
        let mut f = ScrollFlow::new(policy(), start);
        f.frontier = Some(0.);
        f.last_position = Some(0.);
        f.last_seen = Some(sample(0.));
        f.send_move(start, 0., 300., false);
        assert_eq!(settle(&mut f, 50, 1234.), Command::ScrollTo(0.));
        assert_eq!(settle(&mut f, 700, 0.), Command::Push);
        // Joined there again; the half step goes as far again and the run stops.
        let half = f.on(
            at(1400),
            Input::Pushed {
                step: Step::Accepted(0),
                pending: false,
            },
        );
        assert_eq!(half, Command::ScrollTo(150.));
        let mut cmd = Command::Capture;
        for ms in (1450..2100).step_by(50) {
            cmd = f.on(at(ms), Input::Seen(sample(1234.)));
            if matches!(cmd, Command::End(_)) {
                break;
            }
        }
        assert_eq!(cmd, Command::End(End::Early(Why::CannotScroll)));
    }

    /// The PC stands still for seconds inside one capture, in the middle of Facet's step: the
    /// report before the frame is not the frame's, and the rest of the step is not the user's.
    #[test]
    fn a_step_that_stalls_inside_a_capture_stays_facets_own() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut f = ScrollFlow::new(policy(), start);
        for t in [0, 100, 200] {
            f.on(ms(t), Input::Seen(sample(0.0)));
        }
        assert_eq!(f.on(ms(300), Input::Seen(sample(0.0))), Command::Push);
        let joined = Input::Pushed {
            step: Step::Accepted(0),
            pending: false,
        };
        assert_eq!(f.on(ms(300), joined), Command::ScrollTo(300.0));
        let torn = Seen {
            stable: false,
            moving: true,
            still: false,
            ..sample(1.0)
        };
        for (t, seen) in [(400, sample(1.0)), (3200, torn), (3300, sample(300.0))] {
            let next = f.on(ms(t), Input::Seen(seen));
            assert_eq!(next, Command::Wait(Duration::from_millis(50)), "{t}");
        }
        assert_eq!(f.phase, Phase::Running);
        // Even when a frame of the place in between was offered and refused.
        f.on(ms(3400), Input::Seen(sample(300.0)));
        f.on(ms(3500), Input::Seen(sample(300.0)));
        assert_eq!(f.on(ms(3600), Input::Seen(sample(300.0))), Command::Push);
    }

    /// Something on the page changes its length again and again, and nothing in the view.
    #[test]
    fn a_page_that_keeps_changing_its_length_comes_to_its_end() {
        let mut page = Page::new(2000.0);
        page.delay = Duration::from_millis(100);
        let mut flow = ScrollFlow::new(policy(), page.now);
        let mut calls = 0;
        let start = page.now;
        let end = page.run(&mut flow, 10_000, |p, _| {
            calls += 1;
            p.extent = if calls % 4 < 2 { 2000.0 } else { 2020.0 };
            p.position = p.position.min(p.extent);
            None
        });
        assert_eq!(end, End::Bottom);
        assert!(page.pushes.contains(&2000.0));
        let took = page.now - start;
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    #[test]
    fn pending_images_never_get_the_plain_text_shortcut() {
        let start = Instant::now();
        let mut f = ScrollFlow::new(policy(), start);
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

    #[test]
    fn anchoring_moves_the_frontier_only_for_the_last_join() {
        let mut f = ScrollFlow::new(policy(), Instant::now());
        f.frontier = Some(300.);
        f.anchored(300., 600.);
        assert_eq!(f.frontier, Some(600.));
        f.anchored(300., 450.);
        assert_eq!(f.frontier, Some(600.));
    }
}
