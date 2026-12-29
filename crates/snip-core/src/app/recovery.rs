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
}

#[derive(Default)]
pub(super) struct Recoveries {
    /// Cancel in the native fallback ends the installer's polling on its next request.
    cancel_update: Option<u64>,
    #[cfg(test)]
    pub(super) plain_choice: Option<snip_win::CloseChoice>,
    #[cfg(test)]
    pub(super) plain_reason: String,
    #[cfg(test)]
    pub(super) plain_warnings: usize,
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
}

impl App {
    /// End just the offer, invalidating a local ticket before retiring its window.
    fn retire_offer(&mut self, id: u64) {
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
        let Some(i) = r.pending.iter().position(|f| f.source.id == id) else {
            return;
        };
        r.pending.remove(i);
        if r.cancel_update == Some(id) {
            r.cancel_update = None;
        }
    }

    pub(super) fn recover(&mut self, last: LastCapture) {
        let id = last.id;
        let note = last.note();
        let mut source = Kept::new(id, last.bitmap, None, last.corner_card);
        source.warning_area = last.warning_area;
        if let Some(png) = last.clip_png {
            source = source.with_clip_png(png);
        }
        self.recover_source(source, note, last.auto_save);
    }

    pub(super) fn recover_source(&mut self, source: Kept, note: PreviewNote, auto_save: bool) {
        let since = Instant::now();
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
        if !preview && let Some(area) = source.warning_area {
            self.waiting.warnings.push_back((source.id, area));
        }
        let pending = &mut self.waiting.recovery.pending;
        pending.push(Failure {
            source,
            since,
            note,
            auto_save,
            saving: false,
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

    pub(super) fn next_recovery(&self, installing: bool) -> Option<Show> {
        let r = &self.waiting.recovery;
        if r.pending.is_empty()
            || self.unsaved_round.is_some()
            || (!installing && !self.settings.screenshots.preview_errors)
        {
            return None;
        }
        let mut offers = r.pending.iter().filter(|f| {
            !f.saving
                && (matches!(f.offer, Offer::New | Offer::Waiting)
                    || (installing
                        && matches!(f.offer, Offer::Windows | Offer::History | Offer::Deferred)))
                && !self
                    .editors
                    .iter()
                    .any(|e| e.recovering_capture() == Some(f.source.id))
        });
        // Install follows Quit's queue order. Ordinary previews stay newest first.
        let next = if installing {
            offers.next()
        } else {
            offers.max_by_key(|f| f.source.id)
        }?;
        let id = next.source.id;
        if !installing
            && next.offer == Offer::New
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
        if !self
            .waiting
            .recovery
            .get(id)
            .is_some_and(|f| f.offer == Offer::Windows)
        {
            return;
        }
        if dismissed {
            self.finish_recovery(id);
        } else {
            self.retire_offer(id);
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
        self.defer_failure_card();
    }

    /// A failed paint can also post a close. Retire the ticket without
    /// spinning on the failed renderer, and queue the fallback at most once.
    pub(super) fn defer_failure_card(&mut self) {
        let Some(f) = self
            .waiting
            .recovery
            .pending
            .iter_mut()
            .find(|f| matches!(f.offer, Offer::Card(_)))
        else {
            return;
        };
        f.offer = Offer::Deferred;
        if let Some(area) = f.source.warning_area.take() {
            self.waiting.warnings.push_back((f.source.id, area));
        }
    }

    pub(super) fn recovery_action(&mut self, id: u64, action: PreviewAction) {
        if !self
            .waiting
            .recovery
            .get(id)
            .is_some_and(|f| matches!(f.offer, Offer::Windows | Offer::Card(_)))
        {
            return;
        }
        match action {
            PreviewAction::Dismissed => self.finish_recovery(id),
            PreviewAction::Open => self.open_recovery(id, false),
            PreviewAction::SaveElsewhere => {
                self.retire_offer(id);
                self.save_elsewhere(id);
            }
            PreviewAction::Folder | PreviewAction::Copy => {}
        }
    }

    pub(super) fn retry_answer(&mut self, id: u64, outcome: &SaveOutcome) -> bool {
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return false;
        };
        if f.saving {
            f.saving = false;
            match outcome {
                SaveOutcome::Saved(path) => {
                    self.finish_recovery(id);
                    self.tell_editors_saved(id, path);
                }
                SaveOutcome::NeedsOtherFolder { reason, kind, .. } => {
                    f.note = PreviewNote::SaveFailed {
                        kind: *kind,
                        reason: reason.clone(),
                    };
                    if !self.settings.screenshots.preview_errors
                        && let Some(area) = f.source.warning_area
                    {
                        self.waiting.warnings.push_back((id, area));
                    }
                }
            }
        }
        true
    }

    /// An editor can resolve a recovery, but opening one doesn't resolve it.
    pub(super) fn open_recovery(&mut self, id: u64, installing: bool) {
        if self.locked == Some(true) || self.waiting.recovery.paused() {
            return;
        }
        if self
            .waiting
            .recovery
            .get(id)
            .is_none_or(|f| f.offer == Offer::Opening)
        {
            return;
        }
        self.retire_offer(id);
        let settling = installing || self.unsaved_round.is_some();
        if let Some(e) = self
            .editors
            .iter()
            .find(|e| e.capture_id() == Some(id) && (!settling || e.blocks_update()))
        {
            e.show_capture(true);
            self.wake_quit();
            return;
        }
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return;
        };
        f.offer = Offer::Opening;
        match f.source.picture() {
            crate::notify::Picture::Whole(picture) => {
                self.recovery_editor(id, Some(picture), installing)
            }
            crate::notify::Picture::Decode(decode) => {
                if self
                    .spawn_picture(
                        "snip-recover",
                        move || decode.run(),
                        move |app, picture| app.recovery_editor(id, picture, installing),
                    )
                    .is_err()
                {
                    self.recovery_editor(id, None, installing);
                }
            }
        }
    }

    fn recovery_editor(&mut self, id: u64, picture: Option<Arc<Bitmap>>, installing: bool) {
        let Some(f) = self.waiting.recovery.get_mut(id) else {
            return;
        };
        f.offer = Offer::Waiting;
        if self.locked == Some(true) || self.waiting.recovery.paused() {
            return;
        }
        #[cfg(test)]
        let picture = picture.filter(|_| self.waiting.recovery.plain_choice.is_none());
        if let Some(picture) = picture
            && self
                .open_editor_while(picture, None, None, EditorSource::UnsavedCapture, &|| true)
                .is_ok()
        {
            if let Some(e) = self.editors.last() {
                e.track_capture(id);
            }
        } else if installing || self.unsaved_round.as_ref().is_some_and(|r| r.quit) {
            self.ask_without_renderer(id, installing);
        }
    }

    fn ask_without_renderer(&mut self, id: u64, installing: bool) {
        use snip_win::CloseChoice;
        let which = if id & PIN_SAVE == 0 {
            format!("Capture {id}")
        } else {
            format!("Pin save {}", (id & !PIN_SAVE) + 1)
        };
        let reason = format!("{which}. {}", crate::editor_window::SAVE_FAILED);
        #[cfg(not(test))]
        let choice = snip_win::ask_unsaved_with_text(0, &reason);
        #[cfg(test)]
        {
            self.waiting.recovery.plain_reason = reason;
        }
        #[cfg(test)]
        let choice = self.waiting.recovery.plain_choice.take().unwrap();
        match choice {
            CloseChoice::Discard => {
                self.finish_recovery(id);
                self.wake_quit();
                return;
            }
            CloseChoice::Save if self.save_elsewhere(id) => {
                // A rejected job has no worker reply to wake Quit.
                self.wake_quit();
                return;
            }
            CloseChoice::Save | CloseChoice::Cancel => {}
        }
        self.unsaved_round = None;
        self.waiting.recovery.cancel_update = installing.then_some(id);
    }

    fn plain_warning(&mut self) {
        #[cfg(not(test))]
        snip_win::show_error(crate::editor_window::SAVE_FAILED);
        #[cfg(test)]
        {
            self.waiting.recovery.plain_warnings += 1;
        }
        self.waiting.warnings.pop_front();
        self.waiting.warning = Warning::Ready;
    }

    /// Reply to IPC before attempting to open a window or a modal dialog.
    /// False ends an installation the user cancelled in the native question.
    pub(crate) fn request_update_recovery(&mut self) -> bool {
        if self.waiting.recovery.cancel_update.take().is_some() {
            return false;
        }
        if !self.waiting.recovery.pending.is_empty() || self.waiting.warning_pending() {
            self.mailbox
                .send(Event::Call(Box::new(Self::offer_recovery_for_update)));
        }
        true
    }

    fn offer_recovery_for_update(&mut self) {
        if self.quit
            || self.unsaved_round.is_some()
            || self.busy()
            || self
                .editors
                .iter()
                .any(|e| e.asking() || e.recovering_capture().is_some())
            || self.waiting.warning == Warning::Showing
            || self
                .waiting
                .recovery
                .pending
                .iter()
                .any(|f| f.offer == Offer::Opening)
        {
            return;
        }
        // The installer polls. If every show succeeds but the first visible
        // paint fails, restarting on every poll would keep it waiting forever.
        let failed = self.waiting.warning == Warning::Deferred;
        self.waiting.warning = Warning::Ready;
        match self.next_window(true) {
            Some(Show::SaveWarning) if failed => self.plain_warning(),
            Some(Show::SaveWarning) => {
                self.show_waiting();
                if self.waiting.warning == Warning::Deferred {
                    self.plain_warning();
                }
            }
            Some(Show::Failure(id)) if !self.settings.screenshots.preview_errors => {
                self.open_recovery(id, true);
            }
            Some(Show::Failure(id)) => {
                // A failed card may fail on every first frame. Use the editor
                // for that picture, even when the device hasn't changed.
                let deferred = |app: &App| {
                    app.waiting
                        .recovery
                        .get(id)
                        .is_some_and(|f| f.offer == Offer::Deferred)
                };
                if !deferred(self) {
                    self.retire_offer(id);
                    self.show_failure(id);
                }
                if deferred(self) {
                    self.waiting.warnings.retain(|(capture, _)| *capture != id);
                    self.open_recovery(id, true);
                }
            }
            _ => {}
        }
    }

    pub(super) fn prepare_recovery_for_quit(&mut self) -> bool {
        let away = self.locked == Some(true) || self.waiting.recovery.paused();
        if self.waiting.warning == Warning::Deferred && !away {
            self.plain_warning();
        }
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
        if away || f.saving || f.offer == Offer::Opening {
            return false;
        }
        self.open_recovery(f.source.id, false);
        false
    }
}
