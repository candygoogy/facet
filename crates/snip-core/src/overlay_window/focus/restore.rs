//! Return focus only to a target that still belongs to this capture.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum RestoreAt {
    Fade,
    BeforeHide,
    AfterHide,
}

impl State {
    pub(super) fn valid_target(&self, target: isize) -> bool {
        target != 0 && !self.is_overlay_hwnd(target)
    }

    fn overlay_handles(&self) -> Vec<isize> {
        self.windows.iter().map(|w| w.hwnd.0 as isize).collect()
    }

    fn recycle_restore_reply(&mut self, mut slot: snip_win::RestoreReplySlot) {
        if slot.try_reset() || self.reusable_restore_reply.is_none() {
            self.reusable_restore_reply = Some(slot);
        }
    }

    fn queue_restore(
        &mut self,
        target: isize,
        take_generation: usize,
        allow_none_until: Option<Instant>,
        notify_hwnd: isize,
        generation: usize,
    ) -> Option<snip_win::RestoreReplySlot> {
        let reply = self
            .reusable_restore_reply
            .take()
            .and_then(|mut slot| slot.try_reset().then_some(slot))
            .unwrap_or_default();
        let req = snip_win::RestoreForegroundRequest {
            target,
            expected_ours: self.overlay_handles(),
            allow_none_until,
            take_generation,
            notify_hwnd,
            msg: if notify_hwnd != 0 {
                WM_OVERLAY_RESTORE_DONE
            } else {
                0
            },
            wparam: generation,
            token: self.restore_gate.next_token(),
            reply: reply.clone(),
            restore_revoke: self.session_restore_revoke.clone(),
        };
        if (self.restore_foreground_on_helper)(req) {
            return Some(reply);
        }
        self.recycle_restore_reply(reply);
        warn!(
            take_generation,
            "overlay: could not queue game foreground restore on helper"
        );
        None
    }

    // A worker can report success after briefly seeing another app.
    // That switch rules out a retry at hide. A clean failure leaves the
    // target available in case Windows still has our overlay in front.
    pub(in super::super) fn on_restore_done(&mut self, generation: usize, succeeded: bool) {
        let Some(pending) = self
            .exit_restore_pending
            .take_if(|r| generation != 0 && r.generation == generation)
        else {
            return;
        };
        let worker_reply = pending.reply.take();
        self.recycle_restore_reply(pending.reply);
        if pending.session_id != self.current_session_id {
            return;
        }
        let worker_saw_foreign = self.session_restore_revoke.is_revoked()
            || worker_reply
                .as_ref()
                .is_some_and(|rep| self.reply_has_foreign(pending.target, &rep.observed));
        if worker_saw_foreign {
            info!(
                generation,
                "overlay: restore worker observed foreign foreground; revoking restore permanently"
            );
            self.revoke_all_restore();
            return;
        }
        if succeeded {
            if let Some(exit) = self.exit.as_mut()
                && exit.session.session_id == pending.session_id
            {
                exit.session.shown_over = 0;
            }
        } else {
            warn!(
                generation,
                "overlay: close-time game foreground restore did not complete; retaining shown_over for hide check"
            );
        }
    }

    // A worker can finish after Esc. Only undo a switch that actually
    // landed on our windows and still belongs to this closing session.
    pub(super) fn finish_take_after_close(
        &mut self,
        p: &ForegroundPending,
        set: bool,
        waited_ms: f64,
    ) {
        let target = p.shown_over;
        let repair = if p.guarded() {
            match self.live_front(target) {
                Front::Foreign => return,
                Front::Overlay => self.can_repair_after_close(target, p.session_id),
                _ => false,
            }
        } else {
            self.is_overlay_hwnd((self.foreground)()) && self.valid_target(target)
        };
        if repair {
            if p.over_game {
                self.queue_restore(target, p.generation, None, 0, 0);
            } else {
                (self.restore_foreground)(target);
            }
        }
        info!(
            waited_ms,
            set, "overlay: the session ended before the helper's foreground switch"
        );
    }

    fn can_repair_after_close(&self, target: isize, session_id: u64) -> bool {
        !self.revoked()
            && self.valid_target(target)
            && self
                .exit
                .as_ref()
                .is_none_or(|e| e.session.session_id == session_id && e.session.restore_allowed)
    }

    pub(super) fn repair_cancelled_foreground(&mut self, c: CancelledForeground, set: bool) {
        let reply = c.reply.take();
        self.recycle_take_reply(c.reply);
        let same = c.session_id == self.current_session_id;
        if same && reply.is_some_and(|r| self.reply_has_foreign(c.shown_over, &r.observed)) {
            self.foreign_loss();
            return;
        }
        // Never let a late repair undo a newer pending or confirmed take.
        if c.generation <= self.confirmed_take_generation
            || self
                .foreground_pending
                .as_ref()
                .is_some_and(|p| !same || p.generation > c.generation)
        {
            return;
        }
        if same {
            match self.live_front(c.shown_over) {
                Front::Overlay => {}
                Front::Foreign => return,
                _ => {
                    if self.session.is_some()
                        && self.pending_game_pointer.is_some()
                        && !self.has_unresolved_foreground_job()
                    {
                        self.replay_pending_game_pointer();
                    }
                    return;
                }
            }
        }
        let target = match &self.session {
            None if same && self.can_repair_after_close(c.shown_over, c.session_id) => c.shown_over,
            Some(s)
                if s.activation == Activation::Unfocused
                    && s.restore_allowed
                    && !self.revoked() =>
            {
                // A stale set can land on a reused HWND. Only the new game's
                // verified target can receive focus, and only while we own it.
                let valid = self.valid_target(s.shown_over);
                if !same
                    && (!set
                        || !s.is_game_session()
                        || !valid
                        || !self.is_overlay_hwnd((self.foreground)()))
                {
                    return;
                }
                if valid {
                    s.shown_over
                } else if c.session_id == s.session_id && self.valid_target(c.shown_over) {
                    c.shown_over
                } else {
                    return;
                }
            }
            _ => return,
        };
        // A late reply cannot prove that hiding our own window caused a null foreground.
        self.queue_restore(target, c.generation, None, 0, 0);
        if same {
            info!(
                set,
                over_game = true,
                generation = c.generation,
                "overlay: repaired stray foreground from cancelled helper reply"
            );
        } else {
            info!(
                set,
                generation = c.generation,
                "overlay: repaired stray foreground on reused unfocused game overlay"
            );
        }
    }

    // Only the pre-hide check can grant a second look after hiding. Null
    // before hiding says nothing about who owned the foreground.
    pub(in super::super) fn restore_at(
        &mut self,
        s: &mut Session,
        phase: RestoreAt,
        current: isize,
    ) -> bool {
        let target = s.shown_over;
        // Desktop restore can run inline without polling workers or querying process ownership.
        if !s.is_game_session() {
            if self.can_return_focus(s)
                && self.valid_target(target)
                && (current == 0 || self.is_overlay_hwnd(current))
            {
                s.shown_over = 0;
                (self.restore_foreground)(target);
            }
            return false;
        }
        if self.worker_status() != WorkerSlotsStatus::CleanAndReady {
            if self.revoked() {
                s.revoke_restore();
            }
            return false;
        }
        if !self.can_return_focus(s) || !self.valid_target(target) {
            return false;
        }
        match self.front(target, current) {
            Front::Overlay if phase == RestoreAt::BeforeHide => return true,
            Front::Overlay => {}
            Front::Unknown if phase == RestoreAt::AfterHide => {}
            Front::Foreign => {
                s.revoke_restore();
                self.revoke_all_restore();
                return false;
            }
            Front::Game => {
                s.shown_over = 0;
                return false;
            }
            _ => return false,
        }
        self.restore_generation = self.restore_generation.wrapping_add(1).max(1);
        let generation = self.restore_generation;
        // Hiding our own foreground window can leave a brief null. Only this
        // last check may grant the worker time to wait for Windows to settle.
        if phase == RestoreAt::AfterHide {
            self.queue_restore(
                target,
                0,
                Some(Instant::now() + RESTORE_ALLOW_NONE_WINDOW),
                0,
                generation,
            );
        } else {
            let hwnd = self.windows.first().map_or(0, |w| w.hwnd.0 as isize);
            if let Some(reply) = self.queue_restore(target, 0, None, hwnd, generation) {
                self.exit_restore_pending = Some(PendingRestore {
                    generation,
                    session_id: s.session_id,
                    target,
                    reply,
                });
            }
        }
        false
    }

    pub(in super::super) fn restore_on_fade(&mut self, s: &mut Session) {
        if self.can_return_focus(s) {
            self.restore_at(s, RestoreAt::Fade, (self.foreground)());
        }
    }

    fn can_return_focus(&self, s: &Session) -> bool {
        if s.is_game_session() {
            s.had_focus && s.restore_allowed && !self.revoked()
        } else {
            s.activation == Activation::Focused || s.had_focus
        }
    }

    // A switch during copy can stall delivery. Wait for the output decision
    // and keep the target for hide in case the worker is late, unavailable
    // or skips a minimized or topmost window.
    pub(in super::super) fn hand_back_if_ours(&mut self) {
        let Some(exit) = &self.exit else {
            return;
        };
        let game = exit.session.is_game_session();
        if game && self.worker_status() != WorkerSlotsStatus::CleanAndReady {
            return;
        }
        let Some(exit) = &self.exit else {
            return;
        };
        let target = exit.session.shown_over;
        if !self.can_return_focus(&exit.session) || !self.valid_target(target) {
            return;
        }
        let current = (self.foreground)();
        if self.is_overlay_hwnd(current) {
            (self.hand_back)(
                target,
                self.overlay_handles(),
                self.session_restore_revoke.clone(),
            );
        } else if game && self.front(target, current) == Front::Foreign {
            self.revoke_all_restore();
        }
    }
}
