//! Toasts and cards: what waits, in which order it shows.

use super::*;

/// A failed capture can need a toast instead of a card.
#[derive(PartialEq, Eq)]
pub(super) enum Warning {
    Ready,
    Showing,
    Deferred,
}

/// What still has to show after the copy has answered ([`next_show`]).
#[derive(Default)]
pub(super) struct Waiting {
    /// Displaced writes awaiting a result. Failed writes move to recovery.
    pub(super) earlier: Vec<LastCapture>,
    pub(super) recovery: recovery::Recoveries,
    /// Attempt that produced the picture, distinct from its delivery id.
    pub(super) picture_attempt: Option<u64>,
    /// The toast, for a capture with these bounds, and what it says. Set when the picture
    /// is read back, dropped if the copy's answer says no toast ([`toast_wanted`]).
    pub(super) toast: Option<(Rect, ToastSays)>,
    /// The corner card, as [`App::show_card`] decides.
    pub(super) card: bool,
    pub(super) timing: Option<Delivery>,
    /// The toast of capture `.0`, made ready while its copy runs ([`App::stage_toast`]).
    pub(super) staged: Option<(u64, StagedToast)>,
}

impl Waiting {
    pub(super) fn interrupt_warning(&mut self) {
        if let Some(f) = self.recovery.showing_warning() {
            f.warning = Some(Warning::Ready);
        }
    }

    pub(super) fn retry_delivery(&mut self) {
        for f in &mut self.recovery.pending {
            if f.offer == Offer::Deferred && f.source.corner_card {
                f.offer = Offer::Waiting;
                if f.warning != Some(Warning::Showing) {
                    f.warning = None;
                }
            } else if f.warning == Some(Warning::Deferred) {
                f.warning = Some(Warning::Ready);
            }
        }
    }

    pub(super) fn finish_warning(&mut self, failed: bool) {
        if let Some(f) = self.recovery.showing_warning() {
            f.warning = failed.then_some(Warning::Deferred);
            if !failed {
                f.source.warning_area = None;
            }
        }
    }

    /// Accept a picture's answer even when a newer picker or extractor
    /// has already started its own fade.
    pub(super) fn answer_picture(
        &self,
        stage: &mut Stage,
        capture: u64,
        copied: bool,
        fading: Option<u64>,
        hand_back: impl FnOnce(),
    ) -> bool {
        let Some(answer) = stage.answer(capture, copied) else {
            return false;
        };
        *stage = answer;
        // A colour or text confirmation can own the fade without replacing
        // the picture that is waiting for its answer.
        if self.picture_attempt.is_some() && self.picture_attempt == fading {
            hand_back();
        }
        true
    }
}

/// A copy that closes the picker or extractor. A newer capture may already
/// have started by the time the clipboard answers.
#[derive(Clone, Copy)]
pub(super) struct TextNotice {
    pub(super) capture: u64,
    pub(super) at: Rect,
    pub(super) success: Option<ToastSays>,
}

impl TextNotice {
    /// Only the current capture can put up a toast and return the foreground.
    pub(super) fn finish(self, current: u64, copied: bool, waiting: &mut Waiting) -> bool {
        if self.capture != current {
            return false;
        }
        let says = if copied {
            self.success
        } else {
            Some(copy_failed_toast())
        };
        if let Some(says) = says {
            waiting.toast = Some((self.at, says));
        }
        true
    }
}

impl App {
    /// What shows next of what waits ([`next_show`]). During the overlay's exit fade they
    /// show over it: `transient::Host::place` raises each to the top of the topmost
    /// windows, above the overlay's (raised once, when it opened), without the focus.
    pub(super) fn next_waiting(&self) -> Option<Show> {
        if self.away() {
            return None;
        }
        let busy = self
            .overlay
            .as_ref()
            .is_some_and(|o| o.is_open() || o.exit_needs_frames());
        // The clipboard may answer before the picture is in ([`ClipFeed`]).
        let held = self.stage.holds_windows() || self.reading.is_some();
        let next = next_show(self.waiting.toast.is_some(), self.waiting.card, held, busy);
        if next.is_some() || busy || held {
            return next;
        }
        self.next_recovery().or_else(|| {
            (self.held.settings_not_saved && self.toast.is_none()).then_some(Show::SettingsNotSaved)
        })
    }

    /// Shows the next window that waits, if it may show now; logs the capture's breakdown
    /// once nothing waits.
    pub(super) fn show_waiting(&mut self) {
        let at = self.waiting.timing.as_ref().map(|d| ms_since(d.confirmed));
        let started = Instant::now();
        let mut next = self.next_waiting();
        if next.is_some() && self.locked.is_none() {
            self.ask_whether_locked(false);
            next = self.next_waiting();
        }
        if next.is_some()
            && self.overlay.as_ref().is_some_and(Overlay::is_fading)
            && let Some(d) = self.waiting.timing.as_mut()
        {
            d.over_fade = true;
        }
        match next {
            Some(Show::Toast) => {
                let mut staged = false;
                if let Some((area, says)) = self.waiting.toast.take() {
                    match self.take_staged_toast(area, says) {
                        Some(s) => {
                            self.toast = Some(s.show());
                            staged = true;
                        }
                        None => self.show_toast(area, says),
                    }
                }
                if let (Some(d), Some(at)) = (self.waiting.timing.as_mut(), at) {
                    d.toast = self.toast.is_some().then(|| (at, ms_since(started)));
                    d.toast_steps = self.toast.as_ref().map(|t| (t.show_steps(), staged));
                }
                // A Windows notification is only handed to its thread (no window of ours to
                // paint on this turn): it goes now, beside the toast, instead of a turn later,
                // which the toast's animation made a frame's wait (median 5 ms in the logs,
                // up to 28 ms).
                if self.waiting.card && self.uses_notification() {
                    let at = self.waiting.timing.as_ref().map(|d| ms_since(d.confirmed));
                    self.show_waiting_card(at, Instant::now());
                }
            }
            Some(Show::Card) => self.show_waiting_card(at, started),
            Some(Show::NotifyFailure(id)) => self.notify_failure(id),
            Some(Show::Failure(id)) => self.show_failure(id),
            Some(Show::SaveWarning(id, area)) => {
                let line = match self.waiting.recovery.get(id).map(|f| &f.note) {
                    Some(PreviewNote::SaveFailed { kind, .. }) => {
                        crate::editor_window::save_failed_text(*kind)
                    }
                    _ => crate::editor_window::SAVE_FAILED,
                };
                let says = ToastSays::Say(snip_render::ToastKind::Problem, line);
                let shown = self.try_toast(area, says);
                let state = if shown {
                    #[cfg(test)]
                    self.toasts_said.push(line);
                    Warning::Showing
                } else {
                    Warning::Deferred
                };
                if let Some(f) = self.waiting.recovery.get_mut(id) {
                    f.warning = Some(state);
                }
            }
            Some(Show::SettingsNotSaved) => {
                self.held.settings_not_saved = false;
                self.problem_toast(SETTINGS_NOT_SAVED);
            }
            None => self.stage_toast(),
        }
        if self.waiting.toast.is_none()
            && !self.waiting.card
            && !self.stage.holds_windows()
            && let Some(d) = self.waiting.timing.take()
        {
            d.log();
        }
    }

    /// Shows the waiting corner card, or hands over the Windows notification
    /// ([`App::show_card`]), for [`App::show_waiting`]: `at` is when, after the confirm, and
    /// `started` the moment it began, for the capture's timing line.
    fn show_waiting_card(&mut self, at: Option<f64>, started: Instant) {
        self.waiting.card = false;
        let shown = self.show_card();
        if let (Some(d), Some(at)) = (self.waiting.timing.as_mut(), at) {
            d.card = shown.then(|| (at, ms_since(started)));
        }
        self.forget_finished_capture();
    }

    /// While a screenshot's copy runs and the overlay no longer needs the UI thread, makes
    /// its "copied" toast ready to show: painted and presented in its hidden window, with no
    /// window call ([`Toast::stage`]). Window calls would compete with the clipboard thread
    /// for the window manager's lock. Once the clipboard answers, name, place and show
    /// the toast together. Only stage when no toast is visible ([`Toast::show`]).
    /// An unwanted toast (another capture, a failed copy or different text) stays hidden
    /// and goes back to its slot.
    pub(super) fn stage_toast(&mut self) {
        let capture = self.waiting.timing.as_ref().map(|d| d.capture);
        // Keep the request until the copy answers (the setting may change),
        // but do not paint and present a hidden toast while it is off.
        let wanted = self
            .waiting
            .toast
            .zip(capture)
            .filter(|_| self.settings.screenshots.copied_toast);
        if let Some((id, s)) = &self.waiting.staged
            && wanted.is_none_or(|((area, says), c)| c != *id || !s.is_for(area, says))
        {
            self.waiting.staged = None;
        }
        let Some(((area, says), id)) = wanted else {
            return;
        };
        let busy = self
            .overlay
            .as_ref()
            .is_none_or(|o| o.is_open() || o.exit_needs_frames());
        if self.waiting.staged.is_some()
            || !matches!(
                says,
                ToastSays::Copied
                    | ToastSays::CopiedAndSaved
                    | ToastSays::WindowCopied
                    | ToastSays::WindowCopiedAndSaved
            )
            || busy
            || !self.stage.holds_windows()
            || self.toast.is_some()
        {
            return;
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        if overlay.device().is_err() {
            return;
        }
        match Toast::stage(&overlay.renderer(), &self.toast_slot, area, says) {
            Ok(s) => self.waiting.staged = Some((id, s)),
            Err(e) => warn!("toast: cannot make it ready ahead: {e}"),
        }
    }

    /// The staged toast ([`App::stage_toast`]) if it is the one to show now for `area`
    /// saying `says` and no toast shows; any other staged one goes.
    fn take_staged_toast(&mut self, area: Rect, says: ToastSays) -> Option<StagedToast> {
        let capture = self.waiting.timing.as_ref().map(|d| d.capture);
        let (id, s) = self.waiting.staged.take()?;
        (capture == Some(id) && s.is_for(area, says) && self.toast.is_none()).then_some(s)
    }

    /// Makes the toast's and the card's windows ahead of their first use: made on the spot,
    /// they took long enough to stall the overlay's exit fade. A failure only loses the head
    /// start; showing makes them then.
    pub(super) fn prepare_transients(&mut self) {
        let Some(overlay) = self.overlay.as_ref() else {
            return;
        };
        let renderer = overlay.renderer();
        let t = Instant::now();
        if let Err(e) = Toast::prepare(&renderer, &self.toast_slot) {
            warn!("toast: cannot prepare its window: {e}");
        }
        let toast_ms = ms_since(t);
        let t = Instant::now();
        if let Err(e) = Preview::prepare(&renderer, &self.card_slot) {
            warn!("preview: cannot prepare its window: {e}");
        }
        info!(toast_ms, card_ms = ms_since(t), "transient windows made");
        if self.settings.screenshots.pins {
            self.pins.prepare_spare(&renderer);
        } else {
            self.pins.defer_spare();
        }
        drop(renderer);
        self.prepare_tray_menu();
    }

    /// Shows the "copied" toast on the monitor that holds most of `area`, saying `says`
    /// as soon as the copy has answered. One still showing gives it its place
    /// (no second entrance; [`Toast::show`]); a capture that opens the overlay drops it at
    /// once before this (`capture`, `clear_for_menu_capture`).
    pub(super) fn show_toast(&mut self, area: Rect, says: ToastSays) {
        if self.locked == Some(true) {
            self.held.toast = Some((area, says));
            return;
        }
        #[cfg(test)]
        if let ToastSays::Say(_, line) = says {
            self.toasts_said.push(line);
        }
        self.waiting.interrupt_warning();
        self.try_toast(area, says);
    }

    fn try_toast(&mut self, area: Rect, says: ToastSays) -> bool {
        #[cfg(test)]
        if let Some(sink) = &self.test_toast {
            return sink.send(says).is_ok();
        }
        let old = self.toast.take();
        let Some(overlay) = self.overlay.as_mut() else {
            return false;
        };
        if let Err(e) = overlay.device() {
            warn!("toast: the renderer is lost: {e}");
            return false;
        }
        match Toast::show(&overlay.renderer(), &self.toast_slot, area, says, old) {
            Ok(t) => self.toast = Some(t),
            Err(e) => warn!("toast: cannot show: {e}"),
        }
        self.toast.is_some()
    }
}
