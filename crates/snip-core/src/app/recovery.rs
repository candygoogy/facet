//! One owner for failed saves. A card and a Windows notification are offers
//! to recover a picture, never owners of it. Only a successful write, a real
//! dismissal or Don't save finishes a recovery.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Offer {
    /// Only the first offer of the latest capture can go to Windows.
    New,
    Waiting,
    Windows,
    /// An existing ordinary notification still offers Open, never Save elsewhere.
    History,
    Card(u64),
    Opening,
    /// No usable renderer, or a game that must not be covered.
    Deferred,
}

pub(super) struct Failure {
    pub(super) source: Kept,
    /// First failure, unchanged by retries.
    pub(super) since: Instant,
    pub(super) note: PreviewNote,
    pub(super) auto_save: bool,
    /// A retry can still be writing while the user opens the picture.
    pub(super) saving: bool,
    pub(super) offer: Offer,
    pub(super) warning: Option<Warning>,
    /// An explicit request for the local card overrides preview settings.
    pub(super) local: bool,
    /// Only the first attempt can have a Windows error notification.
    pub(super) dismissible: bool,
}

#[derive(Default)]
pub(super) struct Recoveries {
    /// Cancel in the native fallback ends the installer's polling on its next request.
    cancel_update: bool,
    #[cfg(test)]
    pub(super) confirm: bool,
    #[cfg(test)]
    pub(super) questions: Vec<(usize, LossAction)>,
    #[cfg(test)]
    pub(super) card_action: Option<Box<dyn Fn(PreviewAction)>>,
    pub(super) pending: Vec<Failure>,
    /// The masked picture of each open pin whose drawing could not be painted in. Without a
    /// PNG the pin closes when its graphics device is lost, and this is the only copy.
    pub(super) masked: Vec<(PinId, LastCapture)>,
    generation: u64,
    /// Sleep, disconnect and display power can overlap, in any order.
    away: Vec<CloseReason>,
}

impl Recoveries {
    pub(super) fn paused(&self) -> bool {
        !self.away.is_empty()
    }

    pub(super) fn pause(&mut self, reason: CloseReason) {
        if !self.away.contains(&reason) {
            self.away.push(reason);
        }
    }

    pub(super) fn resume(&mut self, reason: CloseReason) {
        self.away.retain(|r| *r != reason);
    }

    pub(super) fn get(&self, id: u64) -> Option<&Failure> {
        self.pending.iter().find(|f| f.source.id == id)
    }

    pub(super) fn get_mut(&mut self, id: u64) -> Option<&mut Failure> {
        self.pending.iter_mut().find(|f| f.source.id == id)
    }

    pub(super) fn interrupt(&mut self) {
        for failure in &mut self.pending {
            if matches!(failure.offer, Offer::Card(_)) {
                failure.offer = Offer::Waiting;
            }
        }
    }

    pub(super) fn showing_warning(&mut self) -> Option<&mut Failure> {
        self.pending
            .iter_mut()
            .find(|f| f.warning == Some(Warning::Showing))
    }

    pub(super) fn card_open(&self) -> bool {
        self.pending
            .iter()
            .any(|f| matches!(f.offer, Offer::Card(_)))
    }
}

impl UnsavedRound {
    /// The query has already returned FALSE. Wait off the window procedure,
    /// for the reply or a single timer, whichever comes first.
    pub(super) fn wait_for_save(&mut self, now: Instant, wake: impl FnOnce() -> bool) -> bool {
        if let Some(deadline) = self.save_deadline {
            return now < deadline;
        }
        self.save_deadline = Some(now + SESSION_END_LIMIT);
        wake()
    }
}

impl App {
    pub(super) fn defer_sign_out(&mut self, mut round: UnsavedRound) {
        if round.wait_for_save(Instant::now(), || {
            self.set_timer(SAVE_QUESTION_TIMER, SESSION_END_LIMIT)
        }) {
            self.unsaved_round = Some(round);
        } else if !self.away() && !self.confirm_loss(LossAction::StillSaving) {
            self.offer_cards(false);
        }
    }

    pub(super) fn away(&self) -> bool {
        self.locked == Some(true) || self.waiting.recovery.paused()
    }

    /// End just the offer, invalidating a local ticket before retiring its window.
    pub(super) fn retire_offer(&mut self, id: u64) {
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return;
        };
        match std::mem::replace(&mut f.offer, Offer::Waiting) {
            Offer::Windows | Offer::History => {
                if let Some(n) = self.notifier.as_mut() {
                    n.withdraw(id);
                }
            }
            Offer::Card(_) => self.preview = Preview::rest(self.preview.take()),
            _ => {}
        }
    }

    /// The picture was saved, or the user explicitly dismissed or discarded it.
    /// Retire the corresponding offer as well, including callbacks already in flight.
    pub(super) fn finish_recovery(&mut self, id: u64) {
        self.retire_offer(id);
        let r = &mut self.waiting.recovery;
        if let Some(i) = r.pending.iter().position(|f| f.source.id == id) {
            r.pending.remove(i);
            if r.pending.is_empty() {
                r.cancel_update = false;
            }
        }
    }

    pub(super) fn recover(&mut self, last: LastCapture) {
        self.recover_source(last.kept(), last.note(), last.auto_save);
    }

    /// The graphics device took these pins: what only they still showed is offered.
    pub(super) fn recover_masked(&mut self, closed: &[PinId]) {
        let masked = &mut self.waiting.recovery.masked;
        let lost: Vec<_> = masked
            .extract_if(.., |(pin, _)| closed.contains(pin))
            .collect();
        for (_, last) in lost {
            self.recover(last);
        }
    }

    pub(super) fn recover_source(&mut self, source: Kept, note: PreviewNote, auto_save: bool) {
        EndBlock::protect_until_refresh();
        let since = Instant::now();
        if self.waiting.recovery.get(source.id).is_some() {
            return;
        }
        let preview = self.settings.screenshots.preview_errors;
        // Transfer an ordinary notice out of the three-entry history so a later
        // capture can't evict it. Only a replacement error should withdraw it.
        let ordinary = self.kept.take(source.id).is_some();
        if ordinary
            && preview
            && let Some(n) = self.notifier.as_mut()
        {
            n.withdraw(source.id);
        }
        let pending = &mut self.waiting.recovery.pending;
        pending.push(Failure {
            warning: (!preview && source.warning_area.is_some()).then_some(Warning::Ready),
            source,
            since,
            note,
            auto_save,
            saving: false,
            dismissible: false,
            local: false,
            offer: if preview {
                Offer::New
            } else if ordinary {
                Offer::History
            } else {
                Offer::Waiting
            },
        });
        // The same off-thread PNG storage as notification history, without
        // eviction. Each additional failure puts just one older picture away.
        if let Some(i) = pending.len().checked_sub(crate::notify::KEPT + 1) {
            pending[i].source.let_go();
        }
    }

    pub(super) fn next_recovery(&self) -> Option<Show> {
        let r = &self.waiting.recovery;
        if r.pending.is_empty() || self.unsaved_round.is_some() {
            return None;
        }
        if self.toast.is_none()
            && let Some(f) = r.pending.iter().find(|f| f.warning.is_some())
            && f.warning == Some(Warning::Ready)
            && let Some(area) = f.source.warning_area
        {
            return Some(Show::SaveWarning(f.source.id, area));
        }
        let latest = self.next_capture.saturating_sub(1);
        let card_busy = r.card_open()
            || self.preview.as_ref().is_some_and(Preview::is_open)
            || self.last.as_ref().is_some_and(|c| c.preview_open)
            || self.clip_card.is_some();
        let mut next = None;
        for f in &r.pending {
            if f.saving
                || !matches!(f.offer, Offer::New | Offer::Waiting)
                || !(f.local || self.settings.screenshots.preview_errors)
            {
                continue;
            }
            let id = f.source.id;
            if !f.local && f.offer == Offer::New && id == latest && self.uses_notification() {
                return Some(Show::NotifyFailure(id));
            }
            if !card_busy && !self.editors.iter().any(|e| e.capture_id() == Some(id)) {
                next = Some(id.max(next.unwrap_or(0)));
            }
        }
        next.map(Show::Failure)
    }

    pub(super) fn notify_failure(&mut self, id: u64) {
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return;
        };
        f.offer = Offer::Windows;
        f.dismissible = true;
        let mb = self.mailbox.clone();
        let receipt = crate::notify::Receipt::new(move |dismissed| {
            mb.send(Event::Call(Box::new(move |app| {
                app.windows_failure_ended(id, dismissed)
            })));
        });
        if let Some(notifier) = self.notifier.as_mut() {
            notifier.show(Notice {
                capture: id,
                note: f.note.clone(),
                auto_save: f.auto_save,
                // Errors use no hero image. Do not retain pixels in the worker's inbox.
                picture: Arc::new(Bitmap::new(snip_geometry::Size { w: 0, h: 0 })),
                clip: None,
                copied_at: None,
                receipt: Some(receipt),
            });
        }
    }

    pub(super) fn windows_failure_ended(&mut self, id: u64, dismissed: bool) {
        if dismissed {
            // An editor can have started another save on this same turn.
            self.serve_editor_requests();
        }
        let Some(f) = self.waiting.recovery.get(id) else {
            return;
        };
        // A withdrawal or replacement can overtake a genuine click in the mailbox.
        if dismissed && f.dismissible {
            self.finish_recovery(id);
        } else if f.offer == Offer::Windows {
            self.retire_offer(id);
        }
    }

    pub(super) fn show_failure(&mut self, id: u64) {
        let r = &mut self.waiting.recovery;
        r.generation += 1;
        let ticket = r.generation;
        let Some(f) = r.get_mut(id) else { return };
        f.offer = Offer::Card(ticket);
        let (corner, picture, note, auto) = (
            f.source.corner_card,
            f.source.picture(),
            f.note.clone(),
            f.auto_save,
        );
        if !corner || !self.show_local_card(id, picture, note, auto, Some(ticket)) {
            self.defer_failure_card();
        }
    }

    /// A failed paint can also post a close. Retire the ticket without
    /// spinning on the failed renderer, and queue the fallback at most once.
    pub(super) fn defer_failure_card(&mut self) {
        let pending = &mut self.waiting.recovery.pending;
        let Some(f) = pending
            .iter_mut()
            .find(|f| matches!(f.offer, Offer::Card(_)))
        else {
            return;
        };
        f.offer = Offer::Deferred;
        if !f.local && f.source.warning_area.is_some() {
            f.warning = Some(Warning::Ready);
        }
    }

    /// A notification and a recovery card both open an ordinary editor.
    pub(super) fn open_kept(&mut self, id: u64) {
        let recovery = &self.waiting.recovery;
        if self.away() || recovery.get(id).is_some_and(|f| f.offer == Offer::Opening) {
            return;
        }
        self.retire_offer(id);
        let editor = self.editors.iter().find(|e| e.capture_id() == Some(id));
        let (source, recovery) = if let Some(f) = self.waiting.recovery.get_mut(id) {
            f.local = true;
            if editor.is_none() {
                f.offer = Offer::Opening;
            }
            (&f.source, true)
        } else if let Some(k) = self.kept.get(id) {
            (k, false)
        } else {
            return;
        };
        if let Some(e) = editor {
            e.show_capture();
            return;
        }
        let file = source.saved.clone();
        let area = source.warning_area;
        let parts = source.parts.clone();
        match source.picture() {
            crate::notify::Picture::Whole(picture) => {
                self.open_notified_editor(id, picture, file, area, parts)
            }
            crate::notify::Picture::Decode(decode) => {
                let open = move |app: &mut App, picture| {
                    if recovery && app.waiting.recovery.get(id).is_none() {
                        return;
                    }
                    app.retire_offer(id);
                    if let Some(picture) = picture
                        && !app.away()
                    {
                        app.open_notified_editor(id, picture, file, area, parts);
                    }
                };
                if self
                    .spawn_picture("snip-notify-decode", move || decode.run(), open)
                    .is_err()
                {
                    self.retire_offer(id);
                }
            }
        }
    }

    /// Refuse first. Never block the installer's IPC request on a window.
    pub(crate) fn request_update_recovery(&mut self) -> bool {
        if std::mem::take(&mut self.waiting.recovery.cancel_update) {
            return false;
        }
        if !self.waiting.recovery.pending.is_empty() {
            self.mailbox
                .send(Event::Call(Box::new(Self::offer_recovery_for_update)));
        }
        true
    }

    fn offer_recovery_for_update(&mut self) {
        if self.quit
            || self.unsaved_round.is_some()
            || self.busy()
            || self.away()
            || self.editors.iter().any(Editor::asking)
            || SAVES.with(|s| s.busy())
            || self.capture_writes_pending()
            || self.waiting.recovery.cancel_update
        {
            return;
        }
        self.offer_cards(true);
        let pending = &self.waiting.recovery.pending;
        if pending.iter().any(|f| f.offer == Offer::Deferred)
            && !self.confirm_loss(LossAction::Install)
        {
            self.waiting.recovery.cancel_update = true;
        }
    }

    pub(super) fn offer_cards(&mut self, install: bool) {
        for f in &mut self.waiting.recovery.pending {
            // Cancel is a fresh request. Repeated installer polls are not.
            if f.offer == Offer::Deferred && (!install || !f.local) {
                f.offer = Offer::Waiting;
            }
            f.local = true;
            f.warning = None;
            if matches!(f.offer, Offer::Windows | Offer::History) {
                if let Some(n) = self.notifier.as_mut() {
                    n.withdraw(f.source.id);
                }
                f.offer = Offer::Waiting;
            }
        }
        if matches!(self.next_waiting(), Some(Show::Failure(_))) {
            self.show_waiting();
        }
    }

    pub(super) fn capture_writes_pending(&self) -> bool {
        self.reading.is_some()
            || !self.pin_saves.is_empty()
            || self.last.as_ref().is_some_and(|c| c.saving)
            || !self.waiting.earlier.is_empty()
            || self.waiting.recovery.pending.iter().any(|f| f.saving)
    }

    /// Stamp of every unsaved picture or pending save currently known to Core.
    pub(super) fn unsaved_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.reading.as_ref().map(|r| r.id).hash(&mut h);
        self.last
            .as_ref()
            .filter(|c| c.saving)
            .map(|c| c.id)
            .hash(&mut h);
        self.waiting.earlier.len().hash(&mut h);
        for c in &self.waiting.earlier {
            (c.id, c.saving).hash(&mut h);
        }
        self.pin_saves.len().hash(&mut h);
        for (job, kept) in &self.pin_saves {
            (job, kept.id).hash(&mut h);
        }
        self.waiting.recovery.pending.len().hash(&mut h);
        for f in &self.waiting.recovery.pending {
            (f.source.id, f.saving).hash(&mut h);
        }
        let mut editors = 0usize;
        for e in &self.editors {
            if let Some(stamp) = e.unsaved_stamp() {
                editors += 1;
                stamp.hash(&mut h);
            }
        }
        editors.hash(&mut h);
        h.finish()
    }

    pub(super) fn confirm_loss(&mut self, action: LossAction) -> bool {
        let count = self.waiting.recovery.pending.len();
        if count == 0 && action != LossAction::StillSaving {
            return true;
        }
        let before = matches!(action, LossAction::SignOut | LossAction::StillSaving)
            .then(|| self.unsaved_stamp());
        #[cfg(not(test))]
        let confirmed = snip_win::confirm_loss(count, action);
        #[cfg(test)]
        let confirmed = {
            let r = &mut self.waiting.recovery;
            r.questions.push((count, action));
            std::mem::take(&mut r.confirm)
        };
        if let Some(stamp) = before {
            let mut block = END_BLOCK.get();
            if confirmed && self.unsaved_stamp() == stamp {
                block.allow_retry(Instant::now(), stamp);
            } else {
                block.retry_until = None;
            }
            END_BLOCK.set(block);
        } else if confirmed {
            while let Some(f) = self.waiting.recovery.pending.last() {
                self.finish_recovery(f.source.id);
            }
        }
        confirmed
    }
}
