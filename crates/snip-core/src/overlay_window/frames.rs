//! When a frame is painted: frame events, the late latch, pacing, the pointer caught up.

use super::*;

/// Why a window's frame is currently held in [`Window::latch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LatchKind {
    /// Window-mode hover spring late latching.
    Hover,
    /// One-period cooldown after an unfocused game `SyncInterval = 0` present.
    Cooldown,
}

/// A late-latched or cooldown-held frame waiting for its time.
#[derive(Debug, Clone, Copy)]
pub(super) struct Latch {
    /// When it is painted: its margin before the compositor's next frame, or the cooldown end.
    pub(super) at: Instant,
    /// Its time came (the latch timer fired): the window's next frame is this one.
    pub(super) due: bool,
    /// Whether this hold belongs to hover late-latching or immediate-present cooldown.
    pub(super) kind: LatchKind,
}

/// Conservative late-latch margin for Window-mode hover spring animations: hover frames paint
/// in ~0.30 ms (7x headroom), so waking 2.0 ms before the compositor's next refresh cuts fast
/// window-sweep response latency by ~1.5-2.0 ms without risking missed refreshes.
const HOVER_LATCH_MARGIN: Duration = Duration::from_millis(2);

impl Window {
    pub(super) fn arm_cooldown(&mut self, until: Instant) -> bool {
        if self.latch.is_some() {
            return false;
        }
        self.latch = Some(Latch {
            at: until,
            due: false,
            kind: LatchKind::Cooldown,
        });
        true
    }

    /// The target whose frame signal paces this window: the marks layer, which every
    /// change of what the window shows presents a frame of (the picture is painted only
    /// when the overlay shows, without waiting).
    pub(super) fn pacer(&self) -> &Target {
        &self.marks.target
    }

    /// What the layers show is unknown (the window was hidden, or the picture
    /// changed): the next frame paints both whole. The zone line's template does not depend
    /// on the frozen picture and stays warm across captures until [`Overlay::trim_idle`].
    pub(super) fn forget_frames(&mut self) {
        self.picture_shown = false;
        self.picture_part = None;
        self.marks.presented = None;
        self.marks.shown_key = None;
        self.drawing_dirty.clear();
        self.underlay.forget();
        self.underlay_paced_at = None;
        self.idle_paced_at = None;
        self.hint.forget();
        self.immediate_cooldown_until = None;
    }

    /// Cached nominal refresh rate for this window's monitor (queried once per display mode
    /// via `lookup`, shared across entrance lead, late latching, and VRR vblank pacing).
    pub(super) fn refresh_hz(&mut self, lookup: fn(HWND) -> Option<f64>) -> Option<f64> {
        let hwnd = self.hwnd;
        *self.refresh_hz.get_or_insert_with(|| lookup(hwnd))
    }

    /// Populates [`Window::vblank`]'s nominal period from the shared [`Window::refresh_hz`]
    /// cache if not already set, avoiding duplicate `EnumDisplaySettingsW` lookups.
    pub(super) fn ensure_vblank_rate(&mut self, freq: i64, lookup: fn(HWND) -> Option<f64>) {
        if self.vblank.needs_rate() {
            let hz = self.refresh_hz(lookup);
            self.vblank.set_rate(hz, freq);
        }
    }

    /// What the marks layer shows is unknown: its next frame paints it whole.
    pub(super) fn forget_marks(&mut self) {
        // The zone line and selection line are painted again too (a theme's change), where
        // they are.
        self.line.forget();
        self.selection_line.forget();
        self.underlay.forget();
        self.hint.forget();
        self.marks.presented = None;
        self.marks.shown_key = None;
        self.drawing_dirty.clear();
    }
}

/// Whether a window presents a frame now ([`State::paint_windows`]), and why: for the log
/// of highlight changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Go {
    /// It waits for its next frame signal.
    Wait,
    /// The caller paints every window (the first frames).
    Always,
    /// It has shown no frame since it appeared.
    First,
    /// It is not paced.
    Unpaced,
    /// Its frame signal was taken with no frame since.
    Taken,
    /// Its frame signal was there.
    Ready,
    /// The signal was not there, but the display has shown the last frame presented.
    Shown,
}

impl Go {
    pub(super) fn presents(self) -> bool {
        self != Go::Wait
    }

    /// For the log.
    pub(super) fn name(self) -> &'static str {
        match self {
            Go::Wait => "wait",
            Go::Always => "always",
            Go::First => "first",
            Go::Unpaced => "unpaced",
            Go::Taken => "taken",
            Go::Ready => "ready",
            Go::Shown => "shown",
        }
    }
}

/// Which path took a window's frame signal: the loop's wait ([`State::on_frame`]), or a
/// zero-timeout look ([`Target::frame_ready`]) by input ([`State::redraw`]), an animation
/// frame or the exit's first frame. For the log of highlight changes that wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Taker {
    LoopWait,
    Input,
    Timer,
    Frame,
    Exit,
}

impl Taker {
    /// For the log.
    pub(super) fn name(self) -> &'static str {
        match self {
            Taker::LoopWait => "loop_wait",
            Taker::Input => "input",
            Taker::Timer => "timer",
            Taker::Frame => "frame",
            Taker::Exit => "exit",
        }
    }
}

/// How a highlight change that waited for its window's frame signal is counted in the
/// log: by what had taken the signal since the window's last frame (`None`: nothing did,
/// the signal never came).
pub(super) fn deferred_name(took: Option<Taker>) -> &'static str {
    match took {
        None => "deferred_signal_never_came",
        Some(Taker::LoopWait) => "deferred_taken_by_loop_wait",
        Some(Taker::Input) => "deferred_taken_by_input",
        Some(Taker::Timer) => "deferred_taken_by_timer",
        Some(Taker::Frame) => "deferred_taken_by_frame",
        Some(Taker::Exit) => "deferred_taken_by_exit",
    }
}

/// A highlight change waiting for a window's next frame signal ([`Window::deferred`]).
#[derive(Debug, Clone, Copy)]
pub(super) struct Deferral {
    /// When the move that made it was handled.
    pub(super) moved: Instant,
    /// What had taken the window's signal since its last frame, then.
    pub(super) took: Option<Taker>,
    /// The move was caught by reading the pointer on the compositor's clock, not by a
    /// move message ([`State::hover_watch`]).
    pub(super) by_clock: bool,
}

/// Whether the pointer, at the speed it has, may change the highlight's target `lit` (the
/// window or zone it lights, `None` for none) within [`HOVER_AHEAD`]: it may leave it. With
/// none lit any window it reaches is new. A smaller zone inside the lit one is not looked
/// for: its frame shows a refresh later, as without the latch.
fn target_may_change(lit: Option<Rect>, watch: &PointerWatch) -> bool {
    lit.is_none_or(|r| !r.contains(watch.ahead(HOVER_AHEAD)))
}

/// When a hover late latch or late pointer check should wake on `w` (`margin` before the
/// compositor's next frame `clock`). `None` when the compositor cannot say when its next
/// frame comes, when `w`'s monitor rate does not match the compositor's (e.g. a VRR rate
/// mismatch or another monitor's rate), or when [`late_latch::plan`] says to act now.
fn latch_at(
    w: &mut Window,
    clock: Option<CompositorClock>,
    margin: Duration,
    monitor_hz: fn(HWND) -> Option<f64>,
) -> Option<Instant> {
    let clock = clock?;
    let hz = w.refresh_hz(monitor_hz);
    if !hz.is_some_and(|hz| late_latch::rate_matches(hz, clock.period)) {
        return None;
    }
    let now = Instant::now();
    let target = late_latch::upcoming(clock.next, clock.period, now)?;
    late_latch::plan(now, target, clock.period, margin)
}

/// How a turn of the app's loop that paints a frame came: when its wait returned, and the
/// messages it handled before the frame (none when the frame goes first,
/// [`Overlay::paints_first`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameTurn {
    pub woke: Instant,
    /// `woke` in `QueryPerformanceCounter` ticks, while the frame trace is on
    /// ([`crate::frame_trace`]).
    pub woke_qpc: Option<i64>,
    pub messages: u32,
    pub handling: Duration,
}

/// Writes the frame trace's lines of the press that just ended ([`frame_trace`]).
pub(super) fn flush_trace(trace: &mut Option<FrameTrace>) {
    if let Some(t) = trace {
        t.flush();
    }
}

impl State {
    /// The session boosts the compositor's clock until it is gone, its exit included
    /// ([`snip_render::ClockBoost`]: Dynamic Refresh Rate displays); asked once the first
    /// frame is up, off its path (about 0.1 ms).
    pub(super) fn boost_clock(&mut self) {
        if let Some(s) = self.session.as_mut()
            && s.clock_boost.is_none()
        {
            s.clock_boost = snip_render::ClockBoost::start();
        }
    }

    /// Whether the pointer drives the picture: the selection is being dragged (made,
    /// moved, resized or drawn). Its frames then come on the frame signal only, at most
    /// one per refresh, with the pointer where it is then; moves never take the signal
    /// ([`present_decision`]). After a pause (the signal taken by a frame with nothing to
    /// paint) the next move presents at once.
    ///
    /// A press in Window or Full screen mode only picks what is under it and drags nothing
    /// ([`Selection::follows_pointer`]): it is never frame driven, and what it changes
    /// shows at once.
    ///
    /// A markup drag ([`Markup::drags`]: a stroke, a shape or blur drawn, moved, resized or
    /// turned, the eraser, a flyout's slider) is frame driven the same way: the pointer
    /// drives the picture just as much.
    pub(super) fn frame_driven(&self) -> bool {
        self.session.as_ref().is_some_and(|s| match s.press {
            Some(Press::Selection) => s.selection.follows_pointer(),
            Some(Press::Markup) => s.markup.drags(),
            _ => false,
        })
    }

    /// Whether an active Window-mode hover animation late-latches its spring ticks so fast
    /// window sweeps sample the live pointer 2.0 ms before the compositor's refresh instead
    /// of at the very start of the interval.
    ///
    /// Returns `false` while a new highlight target is waiting to be painted (or before the
    /// first Window-mode highlight has been shown): highlight switches repaint a larger dirty
    /// area than ongoing spring ticks, so they must paint immediately with the full refresh
    /// interval of headroom rather than waiting until [`HOVER_LATCH_MARGIN`] before vblank.
    /// Only frames after which the pointer may change the target within [`HOVER_AHEAD`]
    /// ([`target_may_change`]) benefit from waiting. Bar animations depend on time,
    /// so they paint as soon as the frame signal arrives.
    pub(super) fn hover_latches(&self) -> bool {
        // Waiting gains nothing for a still pointer. During the entrance the compositor
        // needs the frame earlier than the 2 ms latch margin to fade the dim in.
        let Some(watch) = self.hover_watch.as_ref().filter(|w| w.moved()) else {
            return false;
        };
        self.session.as_ref().is_some_and(|s| {
            !matches!(s.stage, Stage::Entering { .. })
                && s.press.is_none()
                && (s.selection.mode() == Mode::Window
                    || (self.zones_on(s)
                        && (self.zones_light == ZonesLight::Always || s.zones.following())))
                && !s.is_picker()
                && s.highlight_shown == Some(s.selection.hover_rect())
                && target_may_change(s.selection.hover_rect(), watch)
                && !s.motion.running(Instant::now())
        })
    }

    /// Whether `Window::latch` may currently hold a frame until its timer fires.
    pub(super) fn latch_active(&self) -> bool {
        self.frame_driven() || self.hover_latches()
    }

    /// Margin before the compositor's next frame while a hover late-latches, if it does.
    fn latch_margin(&self) -> Option<Duration> {
        self.hover_latches().then_some(HOVER_LATCH_MARGIN)
    }

    /// Whether a drag's frame catches the pointer up when it is painted
    /// ([`State::catch_up_pointer`]), so the loop paints it before the messages waiting
    /// ([`paints_first`]). Not for ink: a point read now, added before the moves still
    /// queued, would put the stroke's points out of order.
    pub(super) fn catches_up(&self) -> bool {
        self.frame_driven()
            && !self.session.as_ref().is_some_and(|s| {
                s.press == Some(Press::Markup)
                    && s.markup.inking()
                    && !s.ink.as_ref().is_some_and(|i| i.reads)
            })
    }

    /// After a press ends: a frame the drag left for its next frame signal is shown now,
    /// with the input as it is (a release that selected nothing changes the picture too).
    /// The release itself never waits for a frame.
    pub(super) fn show_deferred(&mut self) {
        if self.session.is_some() && self.windows.iter().any(|w| w.stale) {
            self.redraw();
        }
    }

    /// Before a drag's frame: moves the selection to where the pointer is now, when it got
    /// there after the last move message (those waiting were handled just before).
    ///
    /// The same in Window mode with no button held, before the frame of a highlight change
    /// that waited for its window's frame signal ([`Window::deferred`]): the window under
    /// the pointer is looked up again where the pointer is now, so the frame shows the
    /// highlight for there (not over the bars, which take the pointer from the selection).
    pub(super) fn catch_up_pointer(&mut self) {
        let hover_waits = self.session.as_ref().is_some_and(|s| {
            s.press.is_none() && matches!(s.selection.mode(), Mode::Window | Mode::Rectangle)
        }) && self.windows.iter().any(|w| w.deferred.is_some());
        if !self.catches_up() && !hover_waits {
            return;
        }
        let Some(p) = (self.pointer_now)() else {
            return;
        };
        let Some(s) = &mut self.session else { return };
        if s.press == Some(Press::Markup) {
            // A markup drag: the move goes where its moves go; ink takes the path up to
            // where the pointer is, which the moves still queued then add nothing to.
            if s.markup.inking() {
                self.add_ink(MovePoint { at: p, time: 0 }, true);
            } else if s.markup_at != Some(p) {
                self.handle_move(p, true);
            }
            return;
        }
        let still = if self.magnetic_edges
            && s.press == Some(Press::Selection)
            && s.selection.mode() == Mode::Rectangle
        {
            s.magnetic.last_raw == Some(p)
        } else {
            s.selection.pointer() == Some(p)
        };
        // Rectangle mode's zone is looked up as a move would.
        if hover_waits && !still && s.selection.mode() == Mode::Rectangle {
            self.handle_move(p, false);
            return;
        }
        if still || (hover_waits && over_controls(s, p)) {
            // Still: for the drag's log, to tell a pointer held still from a stall.
            if let Some(drag) = &mut s.drag
                && s.press == Some(Press::Selection)
            {
                let now = Instant::now();
                drag.pointer_still(now);
                s.prepare_drag_read(now);
            }
            return;
        }
        // A press that holds a lit zone lets it go here too, once it is a drag.
        let released = self.let_go_zone(p);
        let Some(s) = &mut self.session else { return };
        let (effective, guides_changed) = if s.press == Some(Press::Selection) {
            self.magnetic_snap_point(p, SnapTrigger::Move)
        } else {
            (p, false)
        };
        let Some(s) = &mut self.session else { return };
        let outcome = s.selection.on_pointer(Pointer::Move(effective));
        s.note_window_hover();
        match outcome {
            Outcome::None if guides_changed || released => self.redraw(),
            other => self.apply(other),
        }
    }

    /// Whether the pointer is read at the compositor's next frame ([`State::watch_pointer`]).
    pub(super) fn watching(&self) -> bool {
        self.hover_watch.is_some() && self.hovering()
    }

    /// Whether entrance frame priority applies right now: always during a dim entrance
    /// (`Stage::Entering`), and during a key-opened picker's bar entrance once no ordinary
    /// desktop foreground switch is still pending (so a refused helper switch's reply and its
    /// synchronous `take_foreground` fallback are never delayed past an early Esc).
    fn entrance_priority(&self, now: Instant) -> bool {
        self.session.as_ref().is_some_and(|s| {
            matches!(s.stage, Stage::Entering { .. })
                || (s.picker_by_key()
                    && s.motion.bar_entering(now)
                    && !self.desktop_foreground_pending())
        })
    }

    fn entrance_paints_first_at(&self, now: Instant) -> bool {
        self.entrance_priority(now)
            && self.windows.iter().any(|w| w.stale && w.image.is_some())
            && !(self.input_waiting)()
    }

    /// Whether the entrance's next frame goes before the messages waiting: the dim rises,
    /// a window needs a frame for an animation and no input waits (input first, so its
    /// frame shows it, as at other times). Those messages (the foreground switch's answer
    /// and the activation it brings, the bars' warm-up, zones coming in, the hidden-window
    /// scan, timers) can delay an entrance frame just as they can a drag frame
    /// (see [`paints_first`]).
    pub(super) fn entrance_paints_first(&self) -> bool {
        self.entrance_paints_first_at(Instant::now())
    }

    /// The overlay showed its first frame with the pointer at `cursor` (`now`): during the
    /// entrance the pointer is read at each of the compositor's frames from here
    /// ([`State::watch_pointer`]), and a turn of the loop woken by one paints a move before
    /// the messages waiting ([`paints_first`]), as after a move message. Without it the
    /// watch began with the first move message, whose turn handled the activation and the
    /// overlay's posted work before the frame. A still pointer ends the watch after
    /// [`crate::pointer_watch::STILL_FOR`] with nothing painted; it begins with no move
    /// ([`PointerWatch::moved`]), so no hover frame is late latched for it.
    pub(super) fn watch_from_show(&mut self, cursor: Option<Point>, now: Instant) {
        let Some(p) = cursor else { return };
        let entering = self
            .session
            .as_ref()
            .is_some_and(|s| matches!(s.stage, Stage::Entering { .. }));
        if entering && self.hover_watch.is_none() && self.hovering() {
            self.hover_watch = Some(PointerWatch::after(Some(p), p, now));
        }
    }

    /// Before the activation (`WM_ACTIVATE`) or the overlay's own posted work (the bars'
    /// warm-up, zones coming in) during the entrance: a watched
    /// pointer is read now and a move shows at once where its window can take a frame
    /// ([`State::watch_pointer`]), and a frame a window waits for (the highlight's flight)
    /// is painted if its display can take it, so the work runs after that frame instead of
    /// before it. With nothing waiting, only the pointer is read. Not during a drag, whose
    /// frames come at the loop's frame signals only ([`State::frame_driven`]).
    pub(super) fn entrance_pointer_first(&mut self) {
        self.entrance_pointer_first_at(Instant::now());
    }

    fn entrance_pointer_first_at(&mut self, now: Instant) {
        if !self.entrance_priority(now) || self.frame_driven() {
            return;
        }
        if self.watching() {
            self.watch_pointer();
        }
        if !self.windows.iter().any(|w| w.stale && w.image.is_some()) {
            return;
        }
        let painted = self.paint_windows(
            Taker::Frame,
            |w| w.stale,
            // A window's first frame is the show's ([`State::first_visible_frame`]).
            |t, shown, taken, _| {
                if !shown {
                    Go::Wait
                } else if taken {
                    Go::Taken
                } else if t.frame_ready() {
                    Go::Ready
                } else {
                    Go::Wait
                }
            },
        );
        if painted.is_err() {
            self.cancel_by(Cancel::Broken("a frame failed to paint"));
        }
    }

    /// At a compositor frame while the pointer moves in Window mode: reads where it is and,
    /// when it moved since the last look or message, handles the move as a message would
    /// (a highlight change presents at once on a window that can take a frame; a move that
    /// changes nothing paints nothing). The watch ends once the pointer has stood still for
    /// [`crate::pointer_watch::STILL_FOR`].
    fn watch_pointer(&mut self) {
        if !self.hovering() {
            self.hover_watch = None;
            return;
        }
        let pointer = (self.pointer_now)();
        let now = Instant::now();
        let Some(watch) = &mut self.hover_watch else {
            return;
        };
        match watch.look(pointer, now) {
            Look::Moved(p) => {
                self.move_at = Some(now);
                self.move_by_clock = true;
                self.handle_move(p, false);
                self.move_at = None;
                self.move_by_clock = false;
            }
            Look::Still => {}
            Look::Done => self.hover_watch = None,
        }
    }

    /// A turn of the loop's wait for frames: `signalled` is the handle that woke it, `None`
    /// when it timed out.
    ///
    /// While a Window-mode hover late-latches ([`late_latch`], [`State::hover_latches`]), a
    /// window whose frame signal comes with a frame to paint does not paint it now: it waits
    /// for the latch timer, set for the compositor's next frame less the margin
    /// ([`latch_at`]); moves meanwhile only mark it stale. When the timer fires, the
    /// pointer is sampled and the frame painted.
    pub(super) fn on_frame(&mut self, signalled: Option<HANDLE>) {
        // The lens's clock, waited on with the frame signals while something animates: its
        // moment, and nothing else of a frame's turn.
        if signalled.is_some() && signalled == self.lens_clock_wait() {
            self.on_lens_clock(Instant::now());
            return;
        }
        let timer_signalled = self
            .latch
            .as_ref()
            .is_some_and(|t| signalled == Some(t.handle()));
        if let Some(timer) = &mut self.latch
            && timer_signalled
        {
            timer.fired();
        }
        let latch_active = self.latch_active();
        let hover_latches = self.hover_latches();
        if timer_signalled {
            // Wakeup solely for a non-blocking late hover pointer check (no blocking Hover
            // or Cooldown latch is due yet): stay in the same compositor frame turn so a
            // crossing replaces the early commit in place via `marks_times`, and re-commit
            // only if the pointer actually crossed into a new hover target.
            let now = Instant::now();
            let blocking_due = self.windows.iter().any(|w| {
                w.latch.is_some_and(|l| {
                    l.due
                        || (l.at <= now + late_latch::DUE_SLACK
                            && (latch_active || l.kind == LatchKind::Cooldown))
                })
            });
            if !blocking_due {
                let mut check_due = false;
                for w in &mut self.windows {
                    if !hover_latches {
                        w.hover_check = None;
                    } else if w
                        .hover_check
                        .is_some_and(|at| at <= now + late_latch::DUE_SLACK)
                    {
                        w.hover_check = None;
                        check_due = true;
                    }
                }
                if check_due {
                    self.extractor_due(now);
                    self.watch_pointer();
                }
                self.arm_latch_timer();
                return;
            }
        }
        self.frame_turns = self.frame_turns.wrapping_add(1);
        // The Text extractor's next step, at the first frame it is due.
        self.extractor_due(Instant::now());
        let frame_driven = self.frame_driven();
        let latch_margin = self.latch.as_ref().and_then(|_| self.latch_margin());
        let latching = latch_margin.is_some();
        let mut held_now = false;
        let mut cooldown_held = false;
        let monitor_hz = self.monitor_hz;
        #[cfg(test)]
        let compositor_clock = self.compositor_clock;
        #[cfg(not(test))]
        let compositor_clock = Layers::compositor_clock;
        let woke = self.turn.map(|t| t.woke);
        let woke_qpc = self.turn.and_then(|t| t.woke_qpc);
        let trace_on = frame_trace::on();
        let clock_signalled =
            signalled.is_some() && snip_render::window::transient::is_frame(signalled);
        for w in &mut self.windows {
            if clock_signalled {
                w.hover_check = None;
            }
            if clock_signalled
                || signalled.is_none()
                || (signalled.is_some() && w.pacer().frame_waitable() == signalled)
            {
                w.underlay_paced_at = None;
                w.idle_paced_at = None;
            }
            // The wait took this signal: the display can take a frame, whether or not this
            // window paints one now (the next input may paint it at once).
            if signalled.is_some() && w.pacer().frame_waitable() == signalled {
                w.signal_taken = true;
                let seen = Instant::now();
                w.took = Some((Taker::LoopWait, seen));
                w.signal_seen = Some(woke.unwrap_or(seen));
                if trace_on {
                    w.signal_qpc = Some(woke_qpc.unwrap_or_else(vblank_guard::qpc_now));
                    w.guard_look = None;
                }
                // Keep `w.immediate_cooldown_until` intact across clean signals so a move
                // arriving inside the same nominal refresh cannot bypass the cooldown via
                // `Go::Taken`; arm a cooldown latch timer ONLY when pending work (`w.stale`)
                // already exists.
                if let Some(until) =
                    paint::active_immediate_cooldown(w.immediate_cooldown_until, seen)
                {
                    if w.stale {
                        cooldown_held |= w.arm_cooldown(until);
                    }
                    continue;
                }
                w.immediate_cooldown_until = None;
                // Latch only swap-chain frames. Presenting early spends the single frame credit.
                // A DComp-only commit can still be replaced in the same compositor frame, so
                // delaying it only leaves less time to meet the refresh deadline.
                if let Some(margin) = latch_margin
                    && w.stale
                    && w.marks_waiting
                    && w.latch.is_none()
                {
                    let clock = compositor_clock(&w.stack);
                    w.latch = latch_at(w, clock, margin, monitor_hz).map(|at| Latch {
                        at,
                        due: false,
                        kind: LatchKind::Hover,
                    });
                    held_now |= w.latch.is_some();
                }
            }
        }
        if held_now && let Some(s) = &mut self.session {
            s.hover_latched = s.hover_latched.saturating_add(1);
        }
        // Late-latched and cooldown-held frames whose time has come: the timer fired (or the
        // wait timed out).
        let now = Instant::now();
        let mut due = false;
        for w in &mut self.windows {
            if paint::active_immediate_cooldown(w.immediate_cooldown_until, now).is_none() {
                w.immediate_cooldown_until = None;
            }
            if !hover_latches
                || w.hover_check
                    .is_some_and(|at| at <= now + late_latch::DUE_SLACK)
            {
                w.hover_check = None;
            }
            if !latch_active && w.latch.is_some_and(|l| l.kind == LatchKind::Hover) {
                // The drag or hover sweep ended while a hover latch waited: show as other frames do.
                w.latch = None;
            } else if let Some(l) = &mut w.latch
                && !l.due
                && l.at <= now + late_latch::DUE_SLACK
            {
                l.due = true;
                due = true;
            }
        }
        let any_held = held_now || cooldown_held;
        // Window mode: a highlight change since the last frame shows now, if its window can
        // take a frame. Skip when we just armed a late-latch timer so the live pointer is
        // sampled when the timer fires 2 ms before the compositor's refresh.
        if !any_held {
            self.watch_pointer();
        }
        // The frame of a window that paints now shows the pointer where it is now; not
        // needed when the window signalled waits for its time.
        if due || (signalled.is_some() && !any_held) {
            self.catch_up_pointer();
        }
        // A drag's frame whose signal came just before the display's next refresh waits
        // until just past it, then shows the pointer where it is then ([`vblank_guard`]).
        if frame_driven && !latching && !any_held && self.wait_past_vblank(signalled) {
            self.catch_up_pointer();
        }
        if self.animating() {
            // When the wait timed out, only windows whose display can take a frame paint one
            // (or that showed none yet): presenting to one that cannot would block the
            // thread until it can.
            let painted = self.paint_windows(
                Taker::Frame,
                |w| w.stale,
                |t, shown, taken, _| {
                    if taken {
                        Go::Taken
                    } else if t.frame_ready() {
                        Go::Ready
                    } else if signalled.is_none() && !shown {
                        Go::First
                    } else {
                        Go::Wait
                    }
                },
            );
            if painted.is_err() {
                self.cancel_by(Cancel::Broken("a frame failed to paint"));
                self.end_exit(false);
            }
        }
        // A due frame with nothing to paint (the pointer back where it was) is done with.
        for w in &mut self.windows {
            if w.latch.is_some_and(|l| l.due) {
                w.latch = None;
            }
        }
        // After an early compositor-clock commit (or idle watch tick) while approaching an
        // edge, arm a non-blocking late pointer check at `HOVER_LATCH_MARGIN` before the
        // compositor's next frame. Uses `latch_at`, so VRR rate mismatches skip it.
        if clock_signalled
            && let Some(margin) = self.latch.as_ref().and_then(|_| self.latch_margin())
        {
            let pointer_window = self
                .session
                .as_ref()
                .and_then(|s| s.last_pointer)
                .and_then(|p| {
                    self.windows
                        .iter()
                        .position(|w| w.image.is_some() && w.monitor.bounds.contains(p))
                });
            for (idx, w) in self.windows.iter_mut().enumerate() {
                if pointer_window.is_some_and(|i| i != idx) {
                    continue;
                }
                if w.image.is_some() && w.latch.is_none() && !w.marks_waiting {
                    let clock = compositor_clock(&w.stack);
                    w.hover_check = latch_at(w, clock, margin, monitor_hz);
                }
            }
        }
        self.arm_latch_timer();
    }

    /// During a drag, before the frame of the window whose frame signal the loop's wait
    /// just took (`signalled`): when that window will paint and the display's next refresh
    /// is less than [`vblank_guard::GUARD_US`] away, waits until just past it
    /// ([`vblank_guard`]). Whether it waited.
    pub(super) fn wait_past_vblank(&mut self, signalled: Option<HANDLE>) -> bool {
        if signalled.is_none() {
            return false;
        }
        let game_ctx = self
            .session
            .as_ref()
            .map(|s| (s.activation, s.full_screen_game));
        let freq = vblank_guard::qpc_freq();
        let now = vblank_guard::qpc_now();
        let trace_on = frame_trace::on();
        let mut until = None;
        for w in &mut self.windows {
            if !w.stale || w.pacer().frame_waitable() != signalled {
                continue;
            }
            if let Some((activation, game)) = game_ctx
                && !paint::use_vblank_guard(
                    activation,
                    paint::window_on_game_output(w.monitor.bounds, game),
                )
            {
                if trace_on {
                    w.guard_look = Some(GuardLook {
                        at: now,
                        until: None,
                    });
                }
                continue;
            }
            until = w.vblank.wait_until(now, freq);
            if trace_on {
                w.guard_look = Some(GuardLook { at: now, until });
            }
            if until.is_some() {
                break;
            }
        }
        let Some(until) = until else {
            return false;
        };
        vblank_guard::spin_until(until);
        if let Some(drag) = self.session.as_mut().and_then(|s| s.drag.as_mut()) {
            drag.waited_for_vblank();
        }
        true
    }

    /// Arms the latch timer for the earliest late-latched, cooldown-held, or late hover
    /// pointer-check deadline, or disarms it when none waits.
    pub(super) fn arm_latch_timer(&mut self) {
        let latch_active = self.latch_active();
        let hover_latches = self.hover_latches();
        let next = self
            .windows
            .iter()
            .flat_map(|w| {
                let latch = w
                    .latch
                    .filter(|l| {
                        !l.due && (latch_active || (l.kind == LatchKind::Cooldown && w.stale))
                    })
                    .map(|l| l.at);
                let check = hover_latches.then_some(w.hover_check).flatten();
                [latch, check].into_iter().flatten()
            })
            .min();
        if let Some(timer) = &mut self.latch {
            match next {
                Some(at) => timer.arm(at),
                None => timer.disarm(),
            }
        }
    }

    /// A drag or hover sweep starts or ends: hover late latches clear while active cooldown
    /// deadlines remain enforced until they expire.
    pub(super) fn reset_latches(&mut self) {
        for w in &mut self.windows {
            if w.latch.is_some_and(|l| l.kind == LatchKind::Hover) {
                w.latch = None;
            }
            w.hover_check = None;
        }
        self.arm_latch_timer();
    }

    /// Session ended: drop every latch and cooldown deadline and disarm the latch timer.
    pub(super) fn clear_all_latches(&mut self) {
        for w in &mut self.windows {
            w.latch = None;
            w.hover_check = None;
            w.immediate_cooldown_until = None;
        }
        if let Some(timer) = &mut self.latch {
            timer.disarm();
        }
    }
}
