//! One owner for failed saves. A card and a Windows notification are offers
//! to recover a picture, never owners of it. Only a successful write, a real
//! dismissal or a handoff to an unsaved editor finishes a recovery.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Offer {
    /// Only the first offer of the latest capture can go to Windows.
    New,
    Waiting,
    Windows,
    Card(u64),
    Saving,
    Opening,
    /// No usable renderer, or a game that must not be covered.
    Deferred,
}

pub(super) struct Failure {
    pub(super) source: Kept,
    pub(super) note: PreviewNote,
    pub(super) auto_save: bool,
    editors_waiting: Vec<isize>,
    pub(super) offer: Offer,
}

#[derive(Default)]
pub(super) struct Recoveries {
    #[cfg(test)]
    pub(super) card_action: Option<Box<dyn Fn(PreviewAction)>>,
    pub(super) pending: Vec<Failure>,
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

    pub(super) fn device_changed(&mut self) {
        self.interrupt();
        for f in &mut self.pending {
            if f.offer == Offer::Deferred && f.source.corner_card {
                f.offer = Offer::Waiting;
            }
        }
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

    pub(super) fn card_open(&self) -> bool {
        self.pending
            .iter()
            .any(|f| matches!(f.offer, Offer::Card(_)))
    }

    fn finish(&mut self, id: u64) {
        self.pending.retain(|f| f.source.id != id);
    }
}

impl App {
    pub(super) fn recover(&mut self, last: LastCapture) {
        let id = last.id;
        // A pending ordinary notice may still refer to the same picture.
        // Remove it before handing over the error so eviction can't cancel it.
        if self.kept.take(id).is_some()
            && let Some(n) = self.notifier.as_mut()
        {
            n.withdraw(id);
        }
        let note = last.note();
        let mut source = Kept::new(id, last.bitmap, None, last.corner_card);
        source.warning_area = last.warning_area;
        if let Some(png) = last.clip_png {
            source = source.with_clip_png(png);
        }
        self.recover_source(source, note, last.auto_save, last.editors_waiting);
    }

    pub(super) fn recover_source(
        &mut self,
        source: Kept,
        note: PreviewNote,
        auto_save: bool,
        editors_waiting: Vec<isize>,
    ) {
        if !self.settings.screenshots.preview_errors {
            if let Some(area) = source.warning_area {
                self.waiting.warnings.push_back((source.id, area));
            }
            return;
        }
        let pending = &mut self.waiting.recovery.pending;
        pending.push(Failure {
            source,
            note,
            auto_save,
            editors_waiting,
            offer: Offer::New,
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
        let next = r
            .pending
            .iter()
            .filter(|f| matches!(f.offer, Offer::New | Offer::Waiting))
            .max_by_key(|f| f.source.id)?;
        let id = next.source.id;
        if next.offer == Offer::New
            && id == self.next_capture.saturating_sub(1)
            && self.uses_notification()
        {
            return Some(Show::NotifyFailure(id));
        }
        if r.card_open()
            || self.preview.as_ref().is_some_and(Preview::is_open)
            || self.last.as_ref().is_some_and(|c| c.preview_open)
            || self.clip_card.is_some()
        {
            return None;
        }
        Some(Show::Failure(id))
    }

    pub(super) fn notify_failure(&mut self, id: u64) {
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return;
        };
        f.offer = Offer::Windows;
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
        let Some(f) = self
            .waiting
            .recovery
            .get_mut(id)
            .filter(|f| f.offer == Offer::Windows)
        else {
            return;
        };
        if let Some(notifier) = self.notifier.as_mut() {
            notifier.withdraw(id);
        }
        if dismissed {
            self.waiting.recovery.finish(id);
        } else {
            f.offer = Offer::Waiting;
        }
    }

    pub(super) fn show_failure(&mut self, id: u64) {
        let r = &mut self.waiting.recovery;
        r.generation += 1;
        let ticket = r.generation;
        let Some(f) = r.get_mut(id) else { return };
        f.offer = Offer::Card(ticket);
        if f.source.corner_card {
            let mb = self.mailbox.clone();
            let on_action = move |action| {
                mb.send(Event::Call(Box::new(move |app| {
                    if app
                        .waiting
                        .recovery
                        .get(id)
                        .is_some_and(|f| f.offer == Offer::Card(ticket))
                    {
                        app.on_preview(id, action);
                    }
                })))
            };
            #[cfg(test)]
            if let Some(cards) = &self.test_cards {
                cards.send((id, f.note.clone())).unwrap();
                r.card_action = Some(Box::new(on_action));
                return;
            }
            if let Some(overlay) = self.overlay.as_mut()
                && overlay.device().is_ok()
            {
                let card = Preview::show(
                    &overlay.renderer(),
                    &self.card_slot,
                    f.source.picture(),
                    f.note.clone(),
                    f.auto_save,
                    self.settings.screenshots.preview_seconds,
                    on_action,
                    self.preview.take(),
                );
                if let Ok(card) = card {
                    self.preview = Some(card);
                    return;
                }
            }
        }
        // Avoid spinning on a lost renderer. Quit can still recover the picture.
        f.offer = Offer::Deferred;
        if let Some(area) = f.source.warning_area {
            self.waiting.warnings.push_back((id, area));
        }
    }

    pub(super) fn recovery_action(&mut self, id: u64, action: PreviewAction) {
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return;
        };
        match f.offer {
            Offer::Windows => {
                if let Some(n) = self.notifier.as_mut() {
                    n.withdraw(id);
                }
            }
            Offer::Card(_) => {}
            _ => return,
        }
        // Cancel in the picker, a failed queue, and failed opens must leave
        // a working offer even when no worker answer will come.
        f.offer = Offer::Waiting;
        match action {
            PreviewAction::Dismissed => self.waiting.recovery.finish(id),
            PreviewAction::Open => self.open_recovery(id),
            PreviewAction::SaveElsewhere => self.save_elsewhere(id),
            PreviewAction::Folder | PreviewAction::Copy => {}
        }
    }

    pub(super) fn retry_answer(&mut self, id: u64, outcome: &SaveOutcome) -> bool {
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return false;
        };
        if f.offer == Offer::Saving {
            match outcome {
                SaveOutcome::Saved(path) => {
                    let editors = std::mem::take(&mut f.editors_waiting);
                    self.waiting.recovery.finish(id);
                    self.tell_editors_saved(&editors, path);
                }
                SaveOutcome::NeedsOtherFolder { reason, kind, .. } => {
                    f.note = PreviewNote::SaveFailed {
                        kind: *kind,
                        reason: reason.clone(),
                    };
                    f.offer = Offer::Waiting;
                }
            }
        }
        true
    }

    /// Hand off one picture at a time. Even a cancelled Quit then leaves
    /// the editor responsible for asking before the picture can be discarded.
    pub(super) fn open_recovery(&mut self, id: u64) {
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return;
        };
        if f.offer == Offer::Windows
            && let Some(n) = self.notifier.as_mut()
        {
            n.withdraw(id);
        }
        if matches!(f.offer, Offer::Card(_)) {
            self.preview = Preview::rest(self.preview.take());
        }
        f.offer = Offer::Opening;
        match f.source.picture() {
            crate::notify::Picture::Whole(picture) => self.recovery_editor(id, Some(picture)),
            crate::notify::Picture::Decode(decode) => {
                if self
                    .spawn_picture(
                        "snip-recover",
                        move || decode.run(),
                        move |app, picture| app.recovery_editor(id, picture),
                    )
                    .is_err()
                {
                    self.recovery_editor(id, None);
                }
            }
        }
    }

    fn recovery_editor(&mut self, id: u64, picture: Option<Arc<Bitmap>>) {
        if self.locked == Some(true) || self.waiting.recovery.paused() {
            if let Some(f) = self.waiting.recovery.get_mut(id) {
                f.offer = Offer::Waiting;
            }
            return;
        }
        if let Some(picture) = picture
            && self
                .open_editor_while(picture, None, None, EditorSource::UnsavedCapture, &|| true)
                .is_ok()
        {
            self.waiting.recovery.finish(id);
        } else if let Some(f) = self.waiting.recovery.get_mut(id) {
            f.offer = Offer::Waiting;
            self.unsaved_round = None;
        }
    }

    pub(super) fn prepare_recovery_for_quit(&mut self) -> bool {
        if self.reading.is_some()
            || !self.pin_saves.is_empty()
            || self.waiting.warning_pending()
            || self.last.as_ref().is_some_and(|c| c.saving)
            || !self.waiting.earlier.is_empty()
        {
            return false;
        }
        let Some(f) = self.waiting.recovery.pending.first() else {
            return true;
        };
        if self.locked == Some(true)
            || !self.waiting.recovery.away.is_empty()
            || matches!(f.offer, Offer::Saving | Offer::Opening)
        {
            return false;
        }
        self.open_recovery(f.source.id);
        false
    }
}
