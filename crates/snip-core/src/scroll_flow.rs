//! The scrolling capture's decisions, without Windows: when to capture, when a capture is
//! settled enough to join, when to move the page, when the user has taken over, and when the
//! run ends. The session around it reads the scroll report, takes frames, moves the page and
//! feeds the stitcher; this only says what to do next. Time comes in as an `Instant`, so tests
//! drive it with a fake clock.
//!
//! The policy is the stitcher author's (r1222 `scroll-astra.md`, "Policy for a Facet-driven
//! trial"): a capture counts only when the report on both sides of it is the same and three
//! captures 50 ms apart match outside media, at least 250 ms after the last move (150 ms
//! for verified plain text in Auto). Unresolved media get up to 2 s. A part of the page
//! that never stands still is joined as it is after the same time. A lost join is
//! retried once, then one step back and one half step,
//! then the run stops and keeps what it has. Facet never moves the page while the user
//! scrolls by hand. The page may grow or shrink meanwhile; one that grew as its end came
//! near gets a moment to grow again before the end counts.
//!
//! Every wait for a still picture has its own start: it begins with the first capture that
//! is not settled and ends with the next move, push or change of hands, so time that passed
//! before it never counts against it. When Facet takes the page (back) and the view is not
//! where the picture ends, its first move goes to the last joined part, however far that is.
//!
//! A run ends early only when a view's place is not known, or the part changes. When Facet merely cannot move a page that is still there and says where it is
//! (its moves are ignored, a move went further than a frame twice), it hands the page to
//! the user instead ([`ScrollFlow::take_handed_over`]): by hand the run can go on. The
//! bottom is reached only when the page's own report says so and the picture reaches that
//! place.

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
    /// The same by hand: the user does not wait for a picture that plays, and goes on.
    pub settle_hand: Duration,
    /// The longest a move may take to start (a provider can block before it moves).
    pub move_max: Duration,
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
            settle_hand: Duration::from_millis(600),
            // Edge on the hidden desktop moves 2.0 s after the call (part 1 of r1222).
            move_max: Duration::from_secs(4),
            pending_max: Duration::from_secs(2),
            growth_max: Duration::from_millis(1500),
            end_max: Duration::from_secs(6),
            idle_max: Duration::from_secs(15),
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
    /// Another program's window stayed over the part (the session ends the run with it).
    Covered,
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
    /// Position of the last push, so a hand run pushes only what moved.
    pushed_at: Option<f64>,
    last_seen: Option<Seen>,
    /// Joins lost, and steps back taken, since the picture last grew: again, a step back, a
    /// half step from there, then the end.
    lost: u8,
    stepped_back: bool,
    /// The page has grown while it was scrolled.
    grew: bool,
    /// When the media now being waited for were first found unresolved.
    pending_since: Option<Instant>,
    /// Facet gave the page to the user because it could not move it; told once.
    handed_over: bool,
}

impl ScrollFlow {
    /// A run that starts with Facet scrolling (`auto`) or by hand.
    pub(crate) fn new(policy: Policy, auto: bool, now: Instant) -> ScrollFlow {
        ScrollFlow {
            policy,
            plain_text: false,
            rest: Duration::ZERO,
            phase: if auto { Phase::Auto } else { Phase::Hand },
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
            pushed_at: None,
            last_seen: None,
            lost: 0,
            stepped_back: false,
            grew: false,
            pending_since: None,
            handed_over: false,
        }
    }

    /// Whether Facet has just given the page to the user because it could not move it
    /// (true once): the session says so in one line.
    pub(crate) fn take_handed_over(&mut self) -> bool {
        std::mem::take(&mut self.handed_over)
    }

    /// Facet cannot go on moving the page, but the page is there and says where it is: the
    /// user scrolls from here.
    fn hand_over(&mut self) -> Command {
        self.enter_hand();
        self.handed_over = true;
        Command::Wait(self.policy.capture_gap)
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

    /// Updates `frontier` and `pushed_at` when browser scroll anchoring shifts the last
    /// joined view's reported position from `from` to `to` while its pixels stay the same.
    pub(crate) fn anchored(&mut self, from: f64, to: f64) {
        if self.frontier.is_some_and(|f| (f - from).abs() < 0.5) {
            self.frontier = Some(to);
        }
        if self.pushed_at.is_some_and(|p| (p - from).abs() < 0.5) {
            self.pushed_at = Some(to);
        }
    }

    fn fast_step(&self) -> bool {
        self.plain_text
            && self.phase == Phase::Auto
            && self.lost == 0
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
                    self.gain.0 = None;
                    self.wait = Wait::Settle;
                    self.lost = 0;
                    self.stepped_back = false;
                    (self.still, self.still_since) = (0, None);
                    self.unsettled_since = None;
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
            self.direction = None;
            self.resized_since_move = false;
            (self.still, self.still_since) = (0, None);
            self.unsettled_since = None;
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
            self.resized_since_move |= self.phase == Phase::Auto;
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
            Phase::Auto => {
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
            Phase::Hand | Phase::Lost => {
                let fresh = self
                    .pushed_at
                    .is_none_or(|p| (p - seen.position).abs() >= 0.5);
                if fresh && self.wait != Wait::Push && (settled || self.settled_enough(now, seen)) {
                    self.wait = Wait::Push;
                    return Command::Push;
                }
                // Further than a frame can join: the user hears it at once.
                if self.wait != Wait::Push
                    && !seen.moving
                    && self
                        .frontier
                        .is_some_and(|f| seen.position - f >= self.policy.clear_height)
                {
                    self.phase = Phase::Lost;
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
                    // A wheel message can animate through several reports and
                    // land on either side of the target. Keep the command in
                    // flight until a settled capture, never assume its offset.
                    if delta.is_sign_positive() != (target > from) && !self.resized_since_move {
                        self.enter_hand();
                        return Command::Wait(self.policy.capture_gap);
                    }
                    if !settled && !self.settled_enough(now, seen) {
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
                        // once; when it happens again Facet cannot step finely enough
                        // here, and the user can.
                        return match self.frontier {
                            Some(f) if !self.stepped_back => {
                                self.stepped_back = true;
                                self.send_move(now, seen.position, f, true)
                            }
                            _ => self.hand_over(),
                        };
                    }
                    self.pending_since = None;
                    self.wait = Wait::Push;
                    return Command::Push;
                }
                if now.duration_since(sent) < self.policy.move_max {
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
                // Asked twice and the page stands where it stood: it takes nothing Facet
                // sends. It is still there, so the user scrolls it.
                self.hand_over()
            }
            Wait::Settle | Wait::Pending { .. } | Wait::Bottom { .. } => {
                // Motion unexplained by our move or a change in the page.
                if moved {
                    self.enter_hand();
                    return Command::Wait(self.policy.capture_gap);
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
        let (times, most) = if self.phase == Phase::Auto {
            (self.policy.still_captures * 2, self.policy.settle_max)
        } else {
            (self.policy.still_captures - 1, self.policy.settle_hand)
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
        let before = self.wait;
        self.wait = Wait::Settle;
        (self.still, self.calm) = (0, 0);
        self.unsettled_since = None;
        match step {
            Step::Wait => {
                self.pushed_at = None;
                Command::Wait(self.policy.capture_gap)
            }
            Step::Invalid => self.end(End::Early(Why::Changed)),
            Step::Limit => self.end(End::Limit),
            Step::Accepted(offset) => {
                self.direction = None;
                if offset > self.gain.1 {
                    self.gain = (Some(now), offset);
                }
                // By hand too, what is still missing here is looked at again.
                self.pushed_at = (!pending).then_some(seen.position);
                if self.frontier.is_none_or(|f| seen.position > f + 0.5) {
                    self.frontier = Some(seen.position);
                    self.lost = 0;
                    self.stepped_back = false;
                }
                match self.phase {
                    Phase::Lost => {
                        self.phase = Phase::Hand;
                        Command::Wait(self.policy.capture_gap)
                    }
                    Phase::Hand => Command::Wait(self.policy.capture_gap),
                    _ => {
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
                    // Returning to the last joined position after a loss must offer the view
                    // again so newly-loaded pictures there can renew the stitcher's reference.
                    self.pushed_at = None;
                    Command::Wait(self.policy.capture_gap)
                }
                _ => {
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
            },
        }
    }

    /// After an accepted push: the next step down, or the bottom check.
    fn advance(&mut self, now: Instant, seen: Seen) -> Command {
        if seen.at_end() && self.joined_here(seen) {
            return self.at_bottom(now);
        }
        // The view is above where the picture ends (the user looked back before handing
        // over, or a wheel step back went past it): there first.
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
    fn a_move_that_never_happens_is_sent_twice_then_the_page_is_the_users() {
        let mut page = Page::new(5000.0);
        page.ignore_moves = true;
        let mut flow = ScrollFlow::new(policy(), true, page.now);
        // Asked twice, then the page is the user's, and that is told once. (The test ends
        // the run there, as Done would.)
        let end = page.run(&mut flow, 10_000, |_, flow| {
            (flow.phase() == Phase::Hand).then_some(Command::End(End::Done))
        });
        assert_eq!(end, End::Done);
        assert_eq!(page.moves, vec![300.0, 300.0]);
        assert!(flow.take_handed_over());
        assert!(!flow.take_handed_over(), "told once");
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
            moving: false,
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

    /// A list that loads more as its end comes near, twice: the run goes on each time, and
    /// ends once the end has lasted for a moment.
    #[test]
    fn a_page_that_grows_is_followed_to_its_real_end() {
        let mut page = Page::new(1000.0);
        let mut flow = ScrollFlow::new(policy(), true, page.now);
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
        let mut flow = ScrollFlow::new(policy(), true, page.now);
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
            let mut f = ScrollFlow::new(policy(), true, start);
            f.last_position = Some(0.);
            f.frontier = Some(0.);
            assert_eq!(f.send_move(start, 0., 300., false), Command::ScrollTo(300.));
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
        let mut f = ScrollFlow::new(policy(), true, start);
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
        assert_eq!(f.phase(), Phase::Auto);
        f.on(now, Input::UserScrolled);
        assert_eq!(f.phase(), Phase::Hand);
    }

    #[test]
    fn opposite_motion_is_hand_even_during_an_automatic_return() {
        for (target, actual) in [(600., 167.), (0., 433.)] {
            let now = Instant::now();
            let mut f = ScrollFlow::new(policy(), true, now);
            f.last_position = Some(300.);
            f.send_move(now, 300., target, false);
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

    /// A view that no longer lines up at the very place the picture ends (it changed in
    /// place) ends the run after one more try, at once: there is nowhere to step back to.
    #[test]
    fn lost_in_place_ends_without_a_step_back() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut f = ScrollFlow::new(policy(), true, start);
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
    /// time the page moved: Auto pressed after a long pause carries on. A page that never
    /// stands still is joined as it is.
    #[test]
    fn a_wait_for_a_still_picture_starts_when_it_begins() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut f = ScrollFlow::new(policy(), false, start);
        // By hand: one frame joined at 0, then the page rests for five seconds.
        for ms in [0, 50, 100, 150, 200, 250] {
            f.on(at(ms), Input::Seen(sample(0.)));
        }
        f.on(
            at(260),
            Input::Pushed {
                step: Step::Accepted(0),
                pending: false,
            },
        );
        assert_eq!(f.on(at(5000), Input::ToggleAuto), Command::Capture);
        // The first capture after the button is not settled yet: that is a wait, no end.
        assert!(matches!(
            f.on(at(5050), Input::Seen(sample(0.))),
            Command::Wait(_)
        ));
        assert_eq!(f.on(at(5100), Input::Seen(sample(0.))), Command::Push);
        assert_eq!(f.phase(), Phase::Auto);
        // A picture that keeps changing at one position: taken as it is after its time.
        let mut f = ScrollFlow::new(policy(), true, start);
        let moving = Seen {
            still: false,
            ..sample(0.)
        };
        let pushed = (5000..7500)
            .step_by(50)
            .find(|ms| f.on(at(*ms), Input::Seen(moving)) == Command::Push);
        assert_eq!(pushed, Some(7050));
        // By hand the user goes on sooner than that.
        let mut f = ScrollFlow::new(policy(), false, start);
        let pushed = (5000..7500)
            .step_by(50)
            .find(|ms| f.on(at(*ms), Input::Seen(moving)) == Command::Push);
        assert_eq!(pushed, Some(5650));
    }

    /// Facet takes the page while the view is far from where the picture ends: its first
    /// move goes there, however far, and landing there is no "lost".
    #[test]
    fn auto_goes_back_to_where_the_picture_ends_from_anywhere() {
        for from in [100., 2600.] {
            let start = Instant::now();
            let at = |ms: u64| start + Duration::from_millis(ms);
            let mut f = ScrollFlow::new(policy(), true, start);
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
    /// not "the bottom": the picture does not reach it, so the page goes to the user. A
    /// step that goes further than a frame goes back once; the second time the user takes
    /// over.
    #[test]
    fn what_facet_cannot_move_goes_to_the_user_and_the_bottom_needs_the_picture() {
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
            let mut f = ScrollFlow::new(policy(), true, start);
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

        // At the page's own end (5,000), a move back that moves nothing, asked twice: not
        // the bottom, not an end; the user's page, told once.
        let mut f = back_from(5000.);
        let mut cmd = Command::Capture;
        let mut asked = 1;
        for ms in (50..9000).step_by(50) {
            cmd = f.on(at(ms), Input::Seen(sample(5000.)));
            asked += usize::from(cmd == Command::ScrollTo(300.));
            assert!(!matches!(cmd, Command::End(_)), "ended: {cmd:?}");
            if f.phase() == Phase::Hand {
                break;
            }
        }
        assert!(matches!(cmd, Command::Wait(_)));
        assert_eq!((f.phase(), asked), (Phase::Hand, 2));
        assert!(f.take_handed_over());

        // A step that lands 1,234 px on (a frame is 900): back once.
        let mut f = ScrollFlow::new(policy(), true, start);
        f.frontier = Some(0.);
        f.last_position = Some(0.);
        f.last_seen = Some(sample(0.));
        f.send_move(start, 0., 300., false);
        assert_eq!(settle(&mut f, 50, 1234.), Command::ScrollTo(0.));
        assert_eq!(settle(&mut f, 700, 0.), Command::Push);
        // Joined there again; the half step goes as far again: the user's page.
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
            if f.phase() == Phase::Hand {
                break;
            }
        }
        assert!(matches!(cmd, Command::Wait(_)));
        assert_eq!(f.phase(), Phase::Hand);
        assert!(f.take_handed_over());
    }

    /// The PC stands still for seconds inside one capture, in the middle of Facet's step: the
    /// report before the frame is not the frame's, and the rest of the step is not the user's.
    #[test]
    fn a_step_that_stalls_inside_a_capture_stays_facets_own() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut f = ScrollFlow::new(policy(), true, start);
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
        assert_eq!(f.phase(), Phase::Auto);
        // Even when a frame of the place in between was offered and refused.
        f.on(ms(3400), Input::Seen(sample(300.0)));
        f.on(ms(3500), Input::Seen(sample(300.0)));
        assert_eq!(f.on(ms(3600), Input::Seen(sample(300.0))), Command::Push);
    }

    /// On a page with thousands of parts every look takes a quarter of a second, and the user
    /// scrolls on before a third one.
    #[test]
    fn by_hand_two_slow_looks_are_enough_and_a_place_out_of_reach_is_told() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut f = ScrollFlow::new(policy(), false, start);
        f.on(ms(0), Input::Seen(sample(0.0)));
        assert_eq!(f.on(ms(280), Input::Seen(sample(0.0))), Command::Push);
        let joined = Input::Pushed {
            step: Step::Accepted(0),
            pending: false,
        };
        f.on(ms(300), joined);
        f.on(ms(600), Input::Seen(sample(500.0)));
        assert_eq!(f.phase(), Phase::Hand);
        f.on(ms(900), Input::Seen(sample(1000.0)));
        assert_eq!(f.phase(), Phase::Lost);
    }

    /// Something on the page changes its length again and again, and nothing in the view.
    #[test]
    fn a_page_that_keeps_changing_its_length_comes_to_its_end() {
        let mut page = Page::new(2000.0);
        page.delay = Duration::from_millis(100);
        let mut flow = ScrollFlow::new(policy(), true, page.now);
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

    /// Finding 3: a `Step::Lost` in hand mode clears `pushed_at` so scrolling back to the last
    /// joined position offers the view again (letting `renew` refresh late pictures).
    #[test]
    fn hand_lost_clears_pushed_at_so_returning_reoffers_the_view() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut f = ScrollFlow::new(policy(), false, start);
        for t in [0, 100, 200, 300] {
            if f.on(ms(t), Input::Seen(sample(0.))) == Command::Push {
                break;
            }
        }
        f.on(
            ms(310),
            Input::Pushed {
                step: Step::Accepted(0),
                pending: false,
            },
        );
        // Move to 500, settle, push, get Lost.
        for t in [400, 500, 600, 700] {
            if f.on(ms(t), Input::Seen(sample(500.))) == Command::Push {
                break;
            }
        }
        f.on(
            ms(710),
            Input::Pushed {
                step: Step::Lost,
                pending: false,
            },
        );
        assert_eq!(f.phase(), Phase::Lost);
        // Return to 0.0: must push again instead of being suppressed by `pushed_at == Some(0.0)`.
        let mut pushed = false;
        for t in [800, 900, 1000, 1100, 1200] {
            if f.on(ms(t), Input::Seen(sample(0.))) == Command::Push {
                pushed = true;
                break;
            }
        }
        assert!(pushed, "returning to 0.0 after Lost must offer a Push");
    }

    /// Scroll anchoring shifts `frontier` and `pushed_at` with the anchored position so a
    /// normal step afterwards does not trip the premature `Phase::Lost` check.
    #[test]
    fn anchored_moves_frontier_and_pushed_at() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut f = ScrollFlow::new(policy(), false, start);
        f.frontier = Some(300.0);
        f.pushed_at = Some(300.0);
        f.anchored(300.0, 600.0);
        // Scrolling to 1200 (600 past anchored 600, < clear_height 900) stays Phase::Hand,
        // whereas 1200 - 300 >= 900 would have flipped to Phase::Lost.
        let cmd = f.on(ms(100), Input::Seen(sample(1200.0)));
        assert!(matches!(cmd, Command::Wait(_)));
        assert_eq!(f.phase(), Phase::Hand);
    }
}
