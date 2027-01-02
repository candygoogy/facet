//! Desktop input need not wait for the foreground worker. Over a game, the
//! worker can see a switch away and back between two UI samples. Its answer
//! therefore gates input, results and the return of focus through hide.

use super::*;

mod restore;
pub(super) use restore::RestoreAt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Front {
    Overlay,
    // A flyout or editor belongs to Facet but cannot prove overlay ownership.
    Facet,
    Game,
    Foreign,
    // A null sample or missing binding proves neither ownership nor a switch.
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerSlotsStatus {
    CleanAndReady,
    // A published take still needs dispatch. An older cancelled job can veto it.
    WaitingForTake,
    WaitingForCancelled,
    Cancelled,
}

pub(super) enum DragEvent {
    Move(Point, bool),
    Up(Point),
}

impl ForegroundPending {
    fn guarded(&self) -> bool {
        self.over_game || self.purpose == ForegroundPurpose::Promote
    }
}

// A result can come from keys, a toolbar, accessibility or a delayed action.
// Keep the token constructor and slot private so none can bypass the guard.
// Cancellation itself never needs foreground ownership.
#[must_use]
pub(super) struct CommitToken(());

#[derive(Default)]
pub(super) struct ResultSlot(Option<(OverlayResult, CaptureSource)>);

impl ResultSlot {
    pub(super) fn take(&mut self) -> Option<(OverlayResult, CaptureSource)> {
        self.0.take()
    }

    pub(super) fn commit_result(
        &mut self,
        result: OverlayResult,
        source: CaptureSource,
        _: CommitToken,
    ) {
        debug_assert!(!matches!(result, OverlayResult::Cancelled));
        self.0 = Some((result, source));
    }

    pub(super) fn commit_cancelled(&mut self, frozen: Frozen) {
        self.0 = Some((OverlayResult::Cancelled, frozen.into()));
    }
}

pub(super) struct Opening {
    pub(super) previous_foreground: isize,
    pub(super) bound_foreground: isize,
    pub(super) over_game: bool,
    pub(super) game_check_unverified: bool,
    // An instant recording must not take over a session that was already closing.
    unopened: bool,
}

impl State {
    // A game can lose the foreground during freeze. Keep the verdict with
    // the exact non-Facet HWND we checked, even if a different app is now
    // full screen. An unverified hint gives no permission to take focus.
    pub(super) fn begin_pre_show_check(
        &self,
        checked: Option<(isize, bool)>,
        hint: bool,
    ) -> Option<Opening> {
        let unopened = self.session.is_none() && self.exit.is_none();
        let previous = (self.foreground)();
        let valid = |&h: &isize| h != 0 && !self.is_app_hwnd(h);
        let game = match checked {
            Some((h, true)) => {
                let verified = Some(h).filter(valid);
                if verified.is_some() && self.front(h, previous) == Front::Foreign {
                    return None;
                }
                verified
            }
            // An unchanged desktop needs neither an owner lookup nor another full-screen check.
            Some((h, false)) if h != 0 && h == previous => None,
            _ => (self.full_screen_check)().filter(valid).or_else(|| {
                (checked.is_none() && hint)
                    .then_some(previous)
                    .filter(valid)
            }),
        };
        let unverified = game.is_none() && checked.map_or(hint, |(_, game)| game);
        Some(Opening {
            previous_foreground: previous,
            bound_foreground: game.unwrap_or(if unverified { 0 } else { previous }),
            over_game: game.is_some(),
            game_check_unverified: unverified,
            unopened,
        })
    }

    pub(super) fn cancel_before_show(&mut self, frozen: Frozen) {
        self.picker_next = false;
        self.video_next = false;
        if let Some(zones) = self.zone_source.as_mut() {
            zones.drop_ahead();
        }
        self.result.commit_cancelled(frozen);
    }

    pub(super) fn record_before_show(
        &mut self,
        opening: Opening,
        zone: Rect,
        app: Option<Option<Rect>>,
        frozen: Frozen,
    ) {
        let Opening {
            unopened,
            bound_foreground,
            over_game,
            game_check_unverified,
            ..
        } = opening;
        // An instant recording has no later focus check. Only a positive match
        // can authorize it over a game, even if no other app has been seen.
        let closed = unopened && self.session.is_none() && self.exit.is_none();
        if !closed
            || game_check_unverified
            || (over_game && self.live_front(bound_foreground) != Front::Game)
        {
            self.cancel_before_show(frozen);
            info!(
                bound = bound_foreground != 0,
                over_game,
                game_check_unverified,
                "overlay: unified full-screen recording did not confirm game foreground; cancelling"
            );
            return;
        }
        let monitors = self.layout.monitors().iter().map(|m| m.bounds).collect();
        let selection = crate::record_flow::RecordSelection::Zone { zone, monitors };
        self.record_from_start_bar = false;
        self.record_bar_reveal_delay_ms = 0;
        self.record_quiet_game = record::selection_is_quiet_game(&selection, app);
        self.record_countdown_override = None;
        self.result.commit_result(
            OverlayResult::Record(selection),
            frozen.into(),
            CommitToken(()),
        );
    }

    // Classify the sample the caller acted on. Reading again could hide a brief switch.
    pub(super) fn front(&self, bound: isize, hwnd: isize) -> Front {
        if hwnd == 0 {
            Front::Unknown
        } else if self.is_overlay_hwnd(hwnd) {
            Front::Overlay
        } else if (self.owns_window)(hwnd) {
            Front::Facet
        } else if hwnd == bound {
            Front::Game
        } else if bound == 0 || self.is_app_hwnd(bound) {
            Front::Unknown
        } else {
            Front::Foreign
        }
    }

    fn live_front(&mut self, bound: isize) -> Front {
        let front = self.front(bound, (self.foreground)());
        if front == Front::Foreign {
            self.foreign_loss();
        }
        front
    }

    fn revoked(&self) -> bool {
        self.restore_revoked || self.session_restore_revoke.is_revoked()
    }

    fn guarded_take(&self) -> Option<&ForegroundPending> {
        self.foreground_pending.as_ref().filter(|p| {
            p.guarded() && (self.session.is_none() || p.session_id == self.current_session_id)
        })
    }

    // A desktop Show cannot veto a capture. Avoid worker polls and extra
    // foreground reads there, even while the helper is busy.
    pub(super) fn needs_bound_guard(&self) -> bool {
        self.session.as_ref().is_some_and(Session::is_game_session)
            || self.has_unresolved_foreground_job()
    }

    pub(super) fn has_unresolved_foreground_job(&self) -> bool {
        self.guarded_take().is_some()
            || self
                .cancelled_foreground
                .iter()
                .any(|c| c.session_id == self.current_session_id && !c.reply.is_ready())
    }

    // A published slot stays ready until the UI takes it. Snapshot readiness
    // first so a reply arriving between passes can veto an action this turn
    // without turning an unchecked slot into approval.
    fn worker_status(&mut self) -> WorkerSlotsStatus {
        let mut waiting = false;
        let mut expired = false;
        for c in &self.cancelled_foreground {
            if c.session_id == self.current_session_id && !c.reply.is_ready() {
                waiting = true;
                expired |= c.cancelled_at.elapsed() >= CANCELLED_FOREGROUND_GRACE;
            }
        }
        if self.poll_worker_observations() {
            return WorkerSlotsStatus::Cancelled;
        }
        // A cancelled set can still change windows. A stalled worker cannot
        // authorize output just because its grace period has elapsed.
        if expired {
            info!(
                session_id = self.current_session_id,
                "overlay: cancelled game foreground worker exceeded grace period; closing with no result"
            );
            self.foreign_loss();
            return WorkerSlotsStatus::Cancelled;
        }
        if waiting {
            WorkerSlotsStatus::WaitingForCancelled
        } else if self.guarded_take().is_some() {
            WorkerSlotsStatus::WaitingForTake
        } else {
            WorkerSlotsStatus::CleanAndReady
        }
    }

    fn reply_has_foreign(&self, bound: isize, observed: &[isize]) -> bool {
        observed
            .iter()
            .any(|&h| self.front(bound, h) == Front::Foreign)
    }

    // Posting a completion message can fail or trail input. Even a cancelled
    // worker can report a switch, and a pending restore can outlive the session.
    pub(super) fn poll_worker_observations(&mut self) -> bool {
        let foreign = |target, slot: &snip_win::ForegroundReplySlot| {
            slot.inspect(|r| self.reply_has_foreign(target, &r.observed))
                .unwrap_or(false)
        };
        if self
            .foreground_pending
            .as_ref()
            .is_some_and(|p| p.guarded() && foreign(p.shown_over, &p.reply))
            || self
                .cancelled_foreground
                .iter()
                .any(|c| c.session_id == self.current_session_id && foreign(c.shown_over, &c.reply))
        {
            self.foreign_loss();
            return true;
        }

        if let Some(p) = &self.exit_restore_pending
            && let Some((lost, restored)) = p
                .reply
                .inspect(|r| (self.reply_has_foreign(p.target, &r.observed), r.restored))
            && (lost || restored)
        {
            self.on_restore_done(p.generation, restored);
            if lost {
                return true;
            }
        }
        if self.session_restore_revoke.is_revoked() && !self.restore_revoked {
            if self.open_over_game() {
                self.cancel_foreign_loss();
                return true;
            }
            self.revoke_all_restore();
            return self.session.is_none();
        }
        false
    }

    fn open_over_game(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.restore_over_game
                || s.full_screen_game.is_some()
                || self
                    .foreground_pending
                    .as_ref()
                    .is_some_and(|p| p.over_game)
        })
    }

    // Focused describes how we opened. Until ownership is confirmed the
    // game may still receive every key, including Esc.
    pub(super) fn wants_hook_escape(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Focused && !s.had_focus)
            && self.open_over_game()
    }

    // Clearing the open target alone leaves the fade, a late reply or a
    // queued worker free to steal focus back after a switch.
    pub(super) fn revoke_all_restore(&mut self) {
        self.restore_revoked = true;
        self.session_restore_revoke.revoke();
        self.restore_gate.cancel();
        self.exit_restore_pending = None;
        if let Some(s) = self.session.as_mut() {
            s.revoke_restore();
        }
        if let Some(e) = self.exit.as_mut() {
            e.session.revoke_restore();
        }
        if let Some(p) = self.foreground_pending.as_mut() {
            p.shown_over = 0;
        }
        for c in &mut self.cancelled_foreground {
            c.shown_over = 0;
        }
    }

    fn foreign_loss(&mut self) {
        if self.session.is_some() {
            self.cancel_foreign_loss();
        } else {
            self.revoke_all_restore();
        }
    }

    pub(super) fn cancel_foreign_loss(&mut self) {
        self.pending_game_pointer = None;
        let was_promoting = self
            .foreground_pending
            .as_ref()
            .is_some_and(|p| p.purpose == ForegroundPurpose::Promote);
        self.cancel_foreground_helper(true);
        self.revoke_all_restore();
        // Promotion temporarily enabled activation by click on a reused window.
        if was_promoting {
            self.set_windows_no_activate(true);
        }
        self.cancel(CloseReason::ForegroundChanged);
    }

    pub(super) fn guard_game_input(&mut self, escape: bool) -> bool {
        if !self.needs_bound_guard() {
            return self.session.is_some();
        }
        let status = self.worker_status();
        if status == WorkerSlotsStatus::Cancelled {
            return false;
        }
        let Some(s) = &self.session else {
            return false;
        };
        let focused = s.activation == Activation::Focused;
        // Escape must still work while focus is unknown or a take is pending.
        // A switch already cancelled the session, so reject even that key.
        match self.live_front(s.shown_over) {
            Front::Foreign => false,
            _ if escape => true,
            _ if status != WorkerSlotsStatus::CleanAndReady => false,
            Front::Game | Front::Overlay => true,
            Front::Facet => focused,
            Front::Unknown => false,
        }
    }

    // A forced finish preserves a drawing without a confirming click.
    // A focus loss must never turn another program's click into a copy.
    pub(super) fn closed_commit_token(reason: CloseReason) -> Option<CommitToken> {
        reason.finishes_drawing().then_some(CommitToken(()))
    }

    // Focus may change between accepting input and producing its result.
    pub(super) fn guard_commit_result(&mut self) -> Option<CommitToken> {
        self.guard_game_input(false).then_some(CommitToken(()))
    }

    // A published Show or successful Promote can precede its notification.
    // Wait for the message on refusal so a click cannot start an instant copy.
    fn dispatch_published_foreground_reply(&mut self) {
        if self.guarded_take().is_none()
            || self.worker_status() != WorkerSlotsStatus::WaitingForTake
        {
            return;
        }
        if let Some(p) = &self.foreground_pending
            && let Some(set) = p.reply.inspect(|r| r.set)
            && (p.purpose == ForegroundPurpose::Show || set)
        {
            self.on_foreground_done(p.generation, set);
        }
    }

    pub(super) fn allow_pointer_input(&mut self) -> bool {
        if !self.needs_bound_guard() {
            return true;
        }
        self.dispatch_published_foreground_reply();
        self.guard_game_input(false)
    }

    // A press can beat publication as well as the notification. Letting it
    // through could copy before the worker reports a switch. Dropping it
    // would lose the first drag after the game releases the pointer.
    pub(super) fn allow_press(&mut self, down: Point) -> bool {
        if !self.needs_bound_guard() {
            return true;
        }
        self.dispatch_published_foreground_reply();
        if !self.needs_bound_guard() {
            return self.session.is_some();
        }
        match self.worker_status() {
            WorkerSlotsStatus::Cancelled => return false,
            WorkerSlotsStatus::CleanAndReady => return self.guard_game_input(false),
            _ => {}
        }
        let Some(s) = &self.session else {
            return false;
        };
        let session_id = s.session_id;
        self.pending_game_pointer = match self.live_front(s.shown_over) {
            Front::Overlay | Front::Game => Some(PendingGamePointer {
                session_id,
                since: Instant::now(),
                down,
                shift: self.mouse_shift,
                moves: Vec::new(),
                up: None,
            }),
            _ => None,
        };
        false
    }

    fn expire_drag(&mut self) {
        if self.pending_game_pointer.as_ref().is_some_and(|b| {
            self.session
                .as_ref()
                .is_none_or(|s| s.session_id != b.session_id)
                || b.since.elapsed() > PENDING_GAME_POINTER_MAX_AGE
        }) {
            self.pending_game_pointer = None;
        }
    }

    // Consume this event while its press is waiting, or resume normal input
    // after dispatch has replayed the drag up to this point.
    pub(super) fn buffer_drag(&mut self, event: DragEvent) -> bool {
        self.expire_drag();
        self.dispatch_published_foreground_reply();
        if self.pending_game_pointer.is_none() {
            return self.session.is_none();
        }
        match self.worker_status() {
            WorkerSlotsStatus::Cancelled => self.pending_game_pointer = None,
            WorkerSlotsStatus::CleanAndReady => {
                self.replay_pending_game_pointer();
                return self.session.is_none();
            }
            _ => {
                let bound = self.session.as_ref().map_or(0, |s| s.shown_over);
                if self.live_front(bound) == Front::Foreign {
                    return true;
                }
                if let Some(b) = self.pending_game_pointer.as_mut() {
                    match event {
                        DragEvent::Up(p) => b.up = Some(p),
                        _ if b.up.is_some() => {}
                        DragEvent::Move(_, false) => self.pending_game_pointer = None,
                        DragEvent::Move(p, true) => {
                            if b.moves.len() < PENDING_GAME_POINTER_MAX_MOVES {
                                b.moves.push(p);
                            } else if let Some(last) = b.moves.last_mut() {
                                // Keep the latest endpoint even when the move budget is spent.
                                *last = p;
                            }
                        }
                    }
                }
            }
        }
        true
    }

    fn replay_pending_game_pointer(&mut self) {
        self.expire_drag();
        let Some(buf) = self.pending_game_pointer.take() else {
            return;
        };
        if self.revoked()
            || self.worker_status() != WorkerSlotsStatus::CleanAndReady
            || !self.guard_game_input(false)
        {
            return;
        }
        // Replay the press with its original modifier. The physical key may
        // already have changed while we waited for the worker.
        let saved_shift = self.mouse_shift;
        self.mouse_shift = buf.shift;
        self.on_down(buf.down);
        for pt in buf.moves {
            if self.session.is_none() {
                break;
            }
            self.on_move_handled(pt, true, None, Instant::now());
        }
        if let Some(up) = buf.up
            && self.session.is_some()
        {
            self.on_up(up);
        }
        self.mouse_shift = saved_shift;
    }

    // Activation sometimes leaves the keyboard elsewhere. Recheck foreground
    // even after a clean watch tick, since a switch in between also vetoes
    // restoration. Desktop repair needs only our own HWNDs.
    pub(super) fn repair_focus(&mut self) {
        if self.session.is_none() {
            return;
        }
        let guarded = self.needs_bound_guard();
        if guarded && self.worker_status() != WorkerSlotsStatus::CleanAndReady {
            return;
        }
        let Some(s) = &self.session else {
            return;
        };
        if s.activation != Activation::Focused
            || !s.had_focus
            || (!guarded && self.foreground_pending.is_some())
        {
            return;
        }
        let front = (self.foreground)();
        if self.is_overlay_hwnd(front) {
            if !self.is_overlay_hwnd((self.focus_now)()) {
                info!("overlay: the focus had not come with the activation; set it");
                (self.set_focus)(front);
            }
        } else if guarded
            && (s.is_game_session() || s.handover.is_none())
            && self.front(s.shown_over, front) == Front::Foreign
        {
            self.cancel_foreign_loss();
        }
    }

    // A delayed desktop helper may fall back to hook keys. A stalled game
    // take may still report a switch, so it must not produce a result.
    fn wait_for_take(&mut self, guarded: bool, foreground: isize) -> bool {
        let Some(p) = &self.foreground_pending else {
            return false;
        };
        if guarded && self.front(p.shown_over, foreground) == Front::Foreign {
            self.cancel_foreign_loss();
            return true;
        }
        if p.since.elapsed() < FOREGROUND_HELPER_WAIT {
            return true;
        }
        let (purpose, over_game, attempts) = (p.purpose, p.over_game, p.attempts);
        self.cancel_foreground_helper(true);
        if !guarded {
            return false;
        }
        if purpose == ForegroundPurpose::Promote {
            self.set_windows_no_activate(true);
        }
        info!(
            ?purpose,
            over_game,
            attempts,
            "overlay: game foreground helper timed out unresolved; closing with no result"
        );
        self.cancel(CloseReason::ForegroundChanged);
        true
    }

    pub(super) fn focus_moved(&mut self, foreground: isize, timer: bool) {
        let guarded = self.needs_bound_guard()
            || self
                .exit
                .as_ref()
                .is_some_and(|e| e.session.is_game_session())
            || self.exit_restore_pending.is_some();
        if guarded {
            if self.worker_status() == WorkerSlotsStatus::Cancelled {
                return;
            }
            self.expire_drag();
        }
        if self.session.is_some() && self.wait_for_take(guarded, foreground) {
            return;
        }
        let Some(s) = self.session.as_mut() else {
            if guarded
                && let Some(e) = &self.exit
                && e.session.restore_allowed
                && self.front(e.session.shown_over, foreground) == Front::Foreign
            {
                self.revoke_all_restore();
            }
            return;
        };
        // During dismissal the shell briefly owns the foreground. Its timer
        // handles the handover, including a disappearing launcher.
        if s.shell != ShellCheck::Idle {
            return;
        }
        s.handover = s.handover.filter(|h| h.on(Instant::now()));
        let (activation, had_focus, shown_over, handover) =
            (s.activation, s.had_focus, s.shown_over, s.handover);
        let front = self.front(if guarded { shown_over } else { 0 }, foreground);
        let ours = front == Front::Overlay;
        let app = ours || front == Front::Facet;
        let step = watch_step(
            activation,
            had_focus,
            shown_over,
            foreground,
            ours,
            app,
            handover.is_some(),
            self.full_screen_check,
        );
        // Activation messages can arrive during our own entrance. Only react
        // to immediate focus loss there and leave other changes to the watch.
        if !timer && !matches!(step, WatchStep::FocusLeft | WatchStep::Retake) {
            return;
        }
        match step {
            WatchStep::Stay if ours && !had_focus => {
                if !guarded {
                    self.release_clip_on_focus();
                } else if self.confirm_foreground_ownership_with(foreground, None) {
                    self.notify_routing_changed();
                }
            }
            WatchStep::Stay => {
                // A game can go windowed without changing HWND. Return that output
                // to normal pacing and stop treating recordings as quiet.
                if activation == Activation::Unfocused
                    && let Some(s) = self.session.as_mut()
                    && s.full_screen_game.is_some()
                    && (self.full_screen_check)() != Some(shown_over)
                {
                    s.full_screen_game = None;
                    s.full_screen_app = None;
                }
            }
            WatchStep::KeysFromHook => {
                if guarded && front == Front::Foreign && self.open_over_game() {
                    self.cancel_foreign_loss();
                    return;
                }
                // The watch checked full screen only if we once had focus. Otherwise
                // a desktop window may have become a game during a slow Show.
                if !guarded && !app && (had_focus || (self.full_screen_check)() == Some(foreground))
                {
                    self.adopt_game_window(foreground);
                }
                info!(
                    had_focus,
                    "overlay: not in front; its keys come from the keyboard hook"
                );
                self.fallback_to_unfocused();
            }
            WatchStep::Close(CloseReason::ForegroundChanged) if guarded => {
                self.cancel_foreign_loss()
            }
            WatchStep::Close(reason) => self.cancel(reason),
            WatchStep::FocusLeft => self.cancel_by(Cancel::FocusLeft),
            WatchStep::Retake => self.retake(guarded, foreground, app),
        }
    }

    fn retake(&mut self, guarded: bool, foreground: isize, app: bool) {
        let handover = self.session.as_ref().and_then(|s| s.handover);
        // Only a real shell handover warrants taking focus back. Tests must
        // never activate a window on the desktop.
        let tried = handover
            .filter(|_| !self.test_mode)
            .map(|h| snip_win::try_foreground(h.target));
        let retaken =
            tried.is_some_and(|t| t.ours) && (!guarded || self.confirm_foreground_ownership(None));
        if retaken {
            self.set_windows_no_activate(false);
            if let Some(s) = self.session.as_mut() {
                s.cursor_trap = None;
            }
            if !guarded {
                self.release_clip_on_focus();
            }
            self.raw_input.remove();
            self.start_slow_pointer();
            self.set_activation(Activation::Focused);
        } else {
            // The next watch must leave hook input over the new desktop window.
            // A bound game can never adopt a replacement.
            if !guarded
                && !app
                && let Some(s) = self.session.as_mut()
            {
                s.shown_over = foreground;
            }
            self.fallback_to_unfocused();
        }
        info!(
            has_foreground = foreground != 0,
            retaken,
            keys_from_hook = !retaken,
            attach_tried = tried.map(|t| t.attach_tried),
            attached = tried.map(|t| t.attached),
            set_foreground = tried.map(|t| t.set),
            since_in_front_ms = handover
                .map(|h| snip_capture::ms(Instant::now().saturating_duration_since(h.since))),
            "overlay: focus left during the shell handover; kept"
        );
    }

    pub(super) fn release_clip_on_focus(&mut self) {
        if let Some(s) = self.session.as_mut() {
            s.had_focus = true;
        }
        (self.free_clip)();
    }

    fn confirm_foreground_ownership_with(
        &mut self,
        live_fg: isize,
        take_generation: Option<usize>,
    ) -> bool {
        if (self.needs_bound_guard() && self.worker_status() != WorkerSlotsStatus::CleanAndReady)
            || self.revoked()
            || !self.is_overlay_hwnd(live_fg)
        {
            return false;
        }
        // An older repair must not undo this acquisition. Only confirmed
        // overlay ownership lets us release a game's cursor clip.
        self.restore_gate.cancel();
        let generation = take_generation.unwrap_or(self.foreground_generation);
        self.confirmed_take_generation = self.confirmed_take_generation.max(generation);
        self.release_clip_on_focus();
        true
    }

    pub(super) fn confirm_foreground_ownership(&mut self, take_generation: Option<usize>) -> bool {
        self.confirm_foreground_ownership_with((self.foreground)(), take_generation)
    }

    // Ownership can change between the worker reply and clip release.
    // Classify the exact failed confirmation, even if focus has returned.
    pub(super) fn accept_game_focus(
        &mut self,
        target: isize,
        generation: Option<usize>,
        purpose: ForegroundPurpose,
    ) -> bool {
        let live = (self.foreground)();
        if self.confirm_foreground_ownership_with(live, generation) {
            return true;
        }
        if self.front(target, live) == Front::Foreign {
            // Restore the click policy before cancellation hides and resets the windows.
            if purpose == ForegroundPurpose::Promote {
                self.set_windows_no_activate(true);
            }
            self.foreign_loss();
        }
        false
    }

    // A set already inside Windows can still land. On close the pending
    // reply can return focus directly. On reuse or downgrade keep it for
    // repair, even though the token prevents any further attempts.
    pub(super) fn cancel_foreground_helper(&mut self, clear_pending: bool) {
        self.foreground_gate.cancel();
        if clear_pending && let Some(p) = self.foreground_pending.take() {
            if p.guarded() {
                if self.cancelled_foreground.len() >= 16 {
                    self.cancelled_foreground.pop_front();
                }
                self.cancelled_foreground.push_back(CancelledForeground {
                    generation: p.generation,
                    session_id: p.session_id,
                    shown_over: p.shown_over,
                    cancelled_at: Instant::now(),
                    reply: p.reply,
                });
            } else {
                let _ = p.reply.take();
                self.recycle_take_reply(p.reply);
            }
        }
    }

    fn recycle_take_reply(&mut self, mut slot: snip_win::ForegroundReplySlot) {
        if slot.try_reset() || self.reusable_take_reply.is_none() {
            self.reusable_take_reply = Some(slot);
        }
    }

    // Attaching to a busy game can block the UI thread, including paint and
    // Esc. The worker must check the same target before every retry.
    pub(super) fn queue_foreground_on_helper(
        &mut self,
        target: HWND,
        shown_over: isize,
        since: Instant,
        attempts: u8,
        purpose: ForegroundPurpose,
        over_game: bool,
    ) -> bool {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.game_check_unverified && !s.restore_over_game)
        {
            return false;
        }
        // Any newer foreground acquisition immediately invalidates queued repairs or
        // restores so a stale restore can never undo the new take.
        self.restore_gate.cancel();
        self.foreground_generation = self.foreground_generation.wrapping_add(1).max(1);
        let generation = self.foreground_generation;
        let session_id = self.current_session_id;
        let is_game_job = over_game || purpose == ForegroundPurpose::Promote;
        let reply = self
            .reusable_take_reply
            .take()
            .and_then(|mut slot| slot.try_reset().then_some(slot))
            .unwrap_or_default();
        let req = snip_win::ForegroundRequest {
            hwnd: target.0 as isize,
            msg: WM_OVERLAY_FOREGROUND,
            wparam: generation,
            expected_foreground: shown_over,
            token: self.foreground_gate.next_token(),
            reply: reply.clone(),
            restore_revoke: is_game_job.then(|| self.session_restore_revoke.clone()),
            over_game: is_game_job,
        };
        if !(self.take_foreground_on_helper)(req) {
            self.recycle_take_reply(reply);
            return false;
        }
        self.foreground_pending = Some(ForegroundPending {
            generation,
            session_id,
            target,
            shown_over,
            since,
            attempts,
            purpose,
            over_game,
            reply,
        });
        true
    }

    pub(super) fn on_foreground_done(&mut self, generation: usize, set: bool) {
        if let Some(p) = self
            .foreground_pending
            .take_if(|p| p.generation == generation)
        {
            let reply = p.reply.take();
            if p.session_id == self.current_session_id {
                self.finish_take(&p, set, reply.as_ref());
            }
            self.recycle_take_reply(p.reply);
        } else if let Some(pos) = self
            .cancelled_foreground
            .iter()
            .position(|c| c.generation == generation)
            && let Some(c) = self.cancelled_foreground.remove(pos)
        {
            self.repair_cancelled_foreground(c, set);
        }
    }

    fn finish_take(
        &mut self,
        p: &ForegroundPending,
        set: bool,
        reply: Option<&snip_win::ForegroundReply>,
    ) {
        let waited_ms = snip_capture::ms(p.since.elapsed());
        let guarded = p.guarded();
        let promote = p.purpose == ForegroundPurpose::Promote;
        if guarded {
            if let Some(reply) = reply
                && self.reply_has_foreign(p.shown_over, &reply.observed)
            {
                if promote {
                    self.set_windows_no_activate(true);
                }
                if self.session.is_some() {
                    info!(
                        waited_ms,
                        set,
                        observations = reply.observed.len(),
                        attempts = p.attempts,
                        "overlay: helper observed foreign foreground switch; cancelling"
                    );
                }
                self.foreign_loss();
                return;
            }
            if self.worker_status() == WorkerSlotsStatus::Cancelled {
                if promote {
                    self.set_windows_no_activate(true);
                }
                return;
            }
            if self.session_restore_revoke.is_revoked() {
                self.foreign_loss();
                return;
            }
        }
        let Some(s) = &self.session else {
            self.finish_take_after_close(p, set, waited_ms);
            return;
        };
        // A late Show must not activate an unfocused overlay and minimize the game.
        let expected = if promote {
            Activation::Unfocused
        } else {
            Activation::Focused
        };
        if s.activation != expected {
            return;
        }
        if !guarded {
            // A successful desktop Show needs just one read and no owner lookup.
            // Activation brings keyboard focus, with repair on the next watch.
            let target = p.target.0 as isize;
            let had_focus =
                (set && (self.foreground)() == target) || (self.take_foreground)(target);
            if had_focus {
                self.release_clip_on_focus();
            } else if !self.test_mode
                && let Some(s) = self.session.as_mut()
            {
                arm_shell_check(s, p.target);
            }
            info!(
                waited_ms,
                set, had_focus, "overlay: foreground taken on the helper thread"
            );
            return;
        }
        self.finish_guarded_take(p, set, reply, waited_ms);
    }

    fn finish_guarded_take(
        &mut self,
        p: &ForegroundPending,
        set: bool,
        reply: Option<&snip_win::ForegroundReply>,
        waited_ms: f64,
    ) {
        let promote = p.purpose == ForegroundPurpose::Promote;
        let front = self.front(p.shown_over, (self.foreground)());
        match front {
            Front::Foreign => {
                if promote {
                    self.set_windows_no_activate(true);
                } else {
                    info!(
                        waited_ms,
                        set,
                        attempts = p.attempts,
                        "overlay: foreground moved to another app during helper acquisition; cancelling"
                    );
                }
                self.cancel_foreign_loss();
            }
            Front::Overlay => {
                if promote {
                    if self.finish_promote_succeeded(p.shown_over, Some(p.generation)) {
                        info!(
                            waited_ms,
                            set,
                            attempts = p.attempts,
                            "overlay: cursor-trap promotion took foreground on helper thread"
                        );
                    }
                } else if self.accept_game_focus(p.shown_over, Some(p.generation), p.purpose) {
                    // Activation stayed Focused, but the hook must stop taking Esc.
                    self.notify_routing_changed();
                    info!(
                        waited_ms,
                        set,
                        had_focus = true,
                        attempts = p.attempts,
                        "overlay: foreground taken on the helper thread"
                    );
                    self.replay_pending_game_pointer();
                }
            }
            Front::Game
                if p.attempts < FOREGROUND_HELPER_MAX_ATTEMPTS
                    && self.queue_foreground_on_helper(
                        p.target,
                        p.shown_over,
                        p.since,
                        p.attempts + 1,
                        p.purpose,
                        p.over_game,
                    ) =>
            {
                if promote {
                    info!(
                        waited_ms,
                        set,
                        attempt = p.attempts,
                        "overlay: retrying cursor-trap promotion on the helper thread"
                    );
                } else {
                    info!(
                        waited_ms,
                        set,
                        attempt = p.attempts,
                        "overlay: retrying foreground on the helper thread"
                    );
                }
            }
            _ if promote => {
                if front == Front::Game
                    && let Some(token) = self.validate_final_worker_refusal(p, reply)
                {
                    self.finish_promote_refused(token);
                } else {
                    self.recover_unfocused_after_uncertain_promote();
                }
            }
            _ => self.finish_show_without_focus(p, front, set, reply, waited_ms),
        }
    }

    fn finish_show_without_focus(
        &mut self,
        p: &ForegroundPending,
        front: Front,
        set: bool,
        reply: Option<&snip_win::ForegroundReply>,
        waited_ms: f64,
    ) {
        // A null foreground can be fleeting. Keep the original target and
        // hook Esc until the watch can tell who owns the keyboard.
        if front == Front::Unknown {
            info!(
                waited_ms,
                set,
                had_focus = false,
                attempts = p.attempts,
                "overlay: null foreground on game helper reply; keeping hook Esc active"
            );
            return;
        }
        // A clean Show refusal still leaves hook input available for this
        // drag. Foreign observations were rejected before dispatch.
        let replay = front == Front::Game && reply.is_some_and(|r| !r.observed.is_empty());
        if replay {
            self.fallback_to_unfocused_keeping_pointer();
        } else {
            self.fallback_to_unfocused();
        }
        info!(
            waited_ms,
            set,
            had_focus = false,
            attempts = p.attempts,
            over_game = true,
            "overlay: foreground taken on the helper thread"
        );
        if replay {
            self.replay_pending_game_pointer();
        }
    }

    // Only a definite last Promote refusal can authorize an instant monitor
    // capture. Silence, a successful set, or even one uncertain sample
    // cannot. Confirm the same game once more before issuing the token.
    pub(super) fn validate_final_worker_refusal(
        &mut self,
        p: &ForegroundPending,
        reply: Option<&snip_win::ForegroundReply>,
    ) -> Option<CommitToken> {
        if self.worker_status() != WorkerSlotsStatus::CleanAndReady
            || p.purpose != ForegroundPurpose::Promote
            || p.attempts < FOREGROUND_HELPER_MAX_ATTEMPTS
            || self.revoked()
            || p.shown_over == 0
            || !self
                .session
                .as_ref()
                .is_some_and(|s| s.session_id == p.session_id && s.shown_over == p.shown_over)
        {
            return None;
        }
        let reply = reply?;
        if reply.set || reply.observed.is_empty() {
            return None;
        }
        for &h in &reply.observed {
            match self.front(p.shown_over, h) {
                Front::Game => {}
                Front::Foreign => {
                    self.cancel_foreign_loss();
                    return None;
                }
                _ => return None,
            }
        }
        (self.live_front(p.shown_over) == Front::Game).then_some(CommitToken(()))
    }

    // The game may still have the pointer. Keep Esc and raw input working
    // so another real trap can retry without a click activating the overlay.
    fn recover_unfocused_after_uncertain_promote(&mut self) {
        self.pending_game_pointer = None;
        self.set_windows_no_activate(true);
        if let Some(s) = self.session.as_mut() {
            s.cursor_trap = Some(cursor_trap::CursorTrap::default());
            s.had_focus = false;
        }
        self.start_cursor_trap_raw_input();
        self.notify_activation(Activation::Unfocused);
    }

    pub(super) fn promote_to_focused(&mut self) {
        let status = self.worker_status();
        if status == WorkerSlotsStatus::Cancelled {
            return;
        }
        let Some(s) = &self.session else {
            return;
        };
        let bound = s.shown_over;
        if status != WorkerSlotsStatus::CleanAndReady {
            self.live_front(bound);
            return;
        }
        if s.activation != Activation::Unfocused
            || (s.game_check_unverified && !s.restore_over_game)
        {
            return;
        }
        let (bar, over_game) = (s.bar_window, s.is_game_session());
        match self.live_front(bound) {
            Front::Overlay => {
                self.finish_promote_succeeded(bound, None);
                return;
            }
            Front::Game => {}
            _ => return,
        }
        let Some(target) = self
            .windows
            .get(bar)
            .or_else(|| self.windows.first())
            .map(|w| w.hwnd)
        else {
            return self.recover_unfocused_after_uncertain_promote();
        };
        if let Some(s) = self.session.as_mut() {
            // Pause repeat trap signals during the take. Previous ownership
            // is stale because the game has the foreground again.
            s.cursor_trap = None;
            s.had_focus = false;
        }
        self.set_windows_no_activate(false);
        // A queue failure says nothing about whether Windows would refuse the take.
        if !self.queue_foreground_on_helper(
            target,
            bound,
            Instant::now(),
            1,
            ForegroundPurpose::Promote,
            over_game,
        ) {
            warn!(
                "overlay: could not enqueue promotion on helper; staying unfocused with hook keys"
            );
            self.recover_unfocused_after_uncertain_promote();
        }
    }

    fn finish_promote_succeeded(&mut self, shown_over: isize, generation: Option<usize>) -> bool {
        if !self.accept_game_focus(shown_over, generation, ForegroundPurpose::Promote) {
            if self.session.is_some() {
                self.recover_unfocused_after_uncertain_promote();
            }
            return false;
        }
        let valid = self.valid_target(shown_over);
        if let Some(s) = self.session.as_mut() {
            s.cursor_trap = None;
            if s.restore_allowed && valid {
                s.shown_over = shown_over;
            }
        }
        self.raw_input.remove();
        self.start_slow_pointer();
        self.set_activation(Activation::Focused);
        self.cursor_set.set(None);
        self.cursor_fresh.set(false);
        self.set_cursor();
        info!("overlay: pointer trapped by foreground app; taking focus");
        self.replay_pending_game_pointer();
        true
    }

    fn finish_promote_refused(&mut self, token: CommitToken) {
        let Some(s) = self
            .session
            .as_ref()
            .filter(|s| s.activation == Activation::Unfocused)
        else {
            return;
        };
        // A monitor fallback would silently lose a selection or drawing.
        if (s.is_snip() || s.is_recording()) && (s.selection.region().is_some() || has_work(s)) {
            return self.recover_unfocused_after_uncertain_promote();
        }
        self.pending_game_pointer = None;
        self.set_windows_no_activate(true);
        let bounds = (self.pointer_now)()
            .and_then(|p| self.layout.monitor_at(p))
            .map(|m| m.bounds)
            .or(s.full_screen_game.flatten())
            .or(s.full_screen_app.flatten())
            .or_else(|| {
                self.windows
                    .get(s.bar_window)
                    .or_else(|| self.windows.first())
                    .map(|w| w.monitor.bounds)
            });
        match bounds {
            Some(bounds) if s.is_snip() => {
                info!("overlay: pointer trapped and foreground refused; capturing monitor at once");
                self.finish_result(OverlayResult::Copy(Region::Rect(bounds), None), token);
            }
            Some(zone) if s.is_recording() => {
                let monitors = self.layout.monitors().iter().map(|m| m.bounds).collect();
                let selection = crate::record_flow::RecordSelection::Zone { zone, monitors };
                info!(
                    "overlay: pointer trapped and foreground refused in video mode; recording monitor at once"
                );
                self.record_from_start_bar = false;
                self.record_bar_reveal_delay_ms = 0;
                self.record_quiet_game = true;
                self.record_countdown_override = Some(false);
                self.finish_instant_record(OverlayResult::Record(selection), token);
            }
            _ => {
                self.recover_unfocused_after_uncertain_promote();
                warn!(
                    "overlay: pointer trapped and foreground refused; staying unfocused with hook keys"
                );
            }
        }
    }
}
