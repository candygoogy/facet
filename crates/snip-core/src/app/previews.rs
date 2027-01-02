//! The finished picture as a card or Windows notification, and what a click does.

use super::*;

/// What an editor opened from the corner card starts with.
pub(super) struct EditorFrom {
    pub(super) parts: crate::overlay_window::Retained,
    area: Option<Rect>,
    /// The card's picture: the one copied and saved, shared, not copied again.
    pub(super) picture: Arc<Bitmap>,
    /// The file it was saved to, if it was.
    pub(super) file: Option<PathBuf>,
    /// A save is still under way: the editor opens untitled at once and takes the file's
    /// name when the save ends.
    pub(super) file_coming: bool,
}

/// Choosing "Mark up" or clicking the card of `last`. This is the
/// only way a PrtScn capture or a game's instant capture reaches the editor.
pub(super) fn editor_from_card(last: &LastCapture) -> EditorFrom {
    EditorFrom {
        parts: last.parts.clone(),
        area: last.warning_area,
        picture: Arc::clone(&last.bitmap),
        file: last.saved.clone(),
        file_coming: last.saving && last.saved.is_none(),
    }
}

/// Whether the corner preview (or the Windows notification) shows with this note:
/// `preview` decides for a capture or a recording that went well, `preview_errors` for one
/// with a problem to report. What is hidden is still logged where it happens.
pub(super) fn preview_wanted(note: &PreviewNote, screenshots: &Screenshots) -> bool {
    match note {
        PreviewNote::None
        | PreviewNote::SavedAfterNewerCopy
        | PreviewNote::SavedAs
        | PreviewNote::NewerCopy
        | PreviewNote::ClipSaved { warning: None, .. } => screenshots.preview,
        PreviewNote::CopyFailed
        | PreviewNote::SavedAfterCopyFailure
        | PreviewNote::SaveFailed { .. }
        | PreviewNote::MaybeProtected
        | PreviewNote::HidesItself { .. }
        | PreviewNote::ClipSaved {
            warning: Some(_), ..
        }
        | PreviewNote::ClipMessage { .. } => screenshots.preview_errors,
    }
}

impl App {
    /// Shows one plain notification, so Windows lists Facet in its notification settings
    /// (it lists a program only once it has shown a notification of it): for Settings'
    /// priority notifications button, before it opens Windows' page. Shown whatever the
    /// preview style is; false when this run can't show notifications.
    pub(crate) fn send_first_notification(&mut self) -> bool {
        self.ask_whether_locked(false);
        let unlocked = self.locked == Some(false);
        let notifier = self.notifier.as_mut();
        let Some(notifier) = notifier.filter(|n| unlocked && n.available()) else {
            info!("first notification: notifications are unavailable");
            return false;
        };
        notifier.show(Notice {
            receipt: None,
            capture: FIRST_NOTIFICATION_ID,
            note: PreviewNote::None,
            auto_save: false,
            picture: Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 })),
            copied_at: None,
            clip: Some(ClipNotice::Message {
                title: FIRST_NOTIFICATION_TITLE,
                line: FIRST_NOTIFICATION_LINE,
            }),
        });
        info!("first notification: handed to Windows");
        true
    }

    /// Whether a capture's news goes to a Windows notification rather than the corner card:
    /// `[screenshots] notification = "windows"`, a notifier that works, and a session known
    /// to be unlocked, as Windows shows notifications on the lock screen.
    pub(super) fn uses_notification(&self) -> bool {
        self.settings.screenshots.notification == Notification::Windows
            && self.locked == Some(false)
            && self.notifier.as_ref().is_some_and(|n| n.available())
    }

    /// Shows the corner card of the last capture now, if it should show, or hands its
    /// Windows notification to the notifier ([`App::uses_notification`]). True if either
    /// happened.
    pub(super) fn show_card(&mut self) -> bool {
        if self.uses_notification() {
            return self.notify_last();
        }
        let card = self.last.as_mut().and_then(|last| {
            last.preview_open = false;
            let note = last.note();
            (last.corner_card && preview_wanted(&note, &self.settings.screenshots))
                .then(|| (last.id, note, last.auto_save, Arc::clone(&last.bitmap)))
        });
        let Some((id, note, auto_save, bitmap)) = card else {
            if !self.waiting.recovery.card_open() {
                self.preview = Preview::rest(self.take_preview());
            }
            return false;
        };
        let picture = crate::notify::Picture::Whole(bitmap);
        let shown = self.show_local_card(id, picture, note, auto_save, None);
        if let Some(last) = &mut self.last {
            last.preview_open = shown;
        }
        shown
    }

    /// A replacement takes the old window without a Dismissed callback.
    pub(super) fn take_preview(&mut self) -> Option<Preview> {
        let replacing = self.preview.is_some();
        #[cfg(test)]
        let replacing = replacing || self.test_cards.is_some();
        if replacing {
            self.clip_card = None;
        }
        self.waiting.recovery.interrupt();
        self.preview.take()
    }

    pub(super) fn show_local_card(
        &mut self,
        capture: u64,
        picture: crate::notify::Picture,
        note: PreviewNote,
        auto_save: bool,
        ticket: Option<u64>,
    ) -> bool {
        let old = if ticket.is_some() {
            self.preview.take()
        } else {
            self.take_preview()
        };
        let mb = self.mailbox.clone();
        let on_action = move |action| {
            mb.send(Event::Preview {
                capture,
                ticket,
                action,
            })
        };
        #[cfg(test)]
        if let Some(cards) = &self.test_cards {
            cards.send((capture, note)).unwrap();
            if ticket.is_some() {
                self.waiting.recovery.card_action = Some(Box::new(on_action));
            }
            return true;
        }
        let Some(overlay) = self
            .overlay
            .as_mut()
            .and_then(|o| o.device().ok().map(|_| o))
        else {
            self.preview = Preview::rest(old);
            return false;
        };
        self.preview = Preview::show(
            &overlay.renderer(),
            &self.card_slot,
            picture,
            note,
            auto_save,
            self.settings.screenshots.preview_seconds,
            on_action,
            old,
        )
        .inspect_err(|e| warn!("preview: cannot show: {e}"))
        .ok();
        self.preview.is_some()
    }

    /// Hands the Windows notification of the last capture to the notifier, if `preview`
    /// (or `preview_errors`) wants one: a channel send, the work is the notifier's thread's.
    /// The capture is kept for a click; the one that has to go for it loses its
    /// notification. Unlike the card, it is shown for a game's instant capture too: Windows
    /// holds it back while a full-screen game runs and leaves it in the notification centre.
    fn notify_last(&mut self) -> bool {
        if !self.waiting.recovery.card_open() {
            self.preview = Preview::rest(self.take_preview());
        }
        let (Some(last), Some(notifier)) = (self.last.as_mut(), self.notifier.as_mut()) else {
            return false;
        };
        last.preview_open = false;
        let note = last.note();
        if !preview_wanted(&note, &self.settings.screenshots) {
            return false;
        }
        if let Some(gone) = self.kept.keep(last.kept()) {
            notifier.withdraw(gone);
        }
        notifier.show(Notice {
            receipt: None,
            capture: last.id,
            note,
            auto_save: last.auto_save,
            picture: Arc::clone(&last.bitmap),
            copied_at: last.copied_at.take(),
            clip: None,
        });
        true
    }

    /// `n` did not go to Windows: refused (the notifier is unavailable from now on), or the
    /// session locked meanwhile, or may have. It shows as any notice does now, on the corner
    /// card or at the unlock. Only a failed save can outlive a newer copy. The capture
    /// comes back as the last one from the notice and the kept picture's file if it was
    /// already let go.
    pub(super) fn on_notification_returned(&mut self, n: Notice) {
        if n.capture == FIRST_NOTIFICATION_ID {
            info!("first notification: not shown");
            return;
        }
        self.ask_whether_locked(false);
        if let Some(clip) = n.clip {
            if n.capture >= self.newest_clip {
                self.show_clip_notice(n.capture, clip, n.auto_save);
            }
            return;
        }
        if matches!(n.note, PreviewNote::SaveFailed { .. }) {
            self.windows_failure_ended(n.capture, false);
            return;
        }
        if self.waiting.recovery.get(n.capture).is_some()
            || n.capture != self.next_capture.saturating_sub(1)
            || self.last.as_ref().is_some_and(|l| l.id != n.capture)
        {
            return;
        }
        let Some(kept) = self.kept.get(n.capture) else {
            return;
        };
        let (saved, card, area) = (kept.saved.clone(), kept.corner_card, kept.warning_area);
        let last = self.last.get_or_insert_with(|| {
            let picture = Arc::clone(&n.picture);
            let mut l = LastCapture::new(n.capture, picture, false, n.auto_save, card);
            l.saved = saved;
            l.parts = kept.parts.clone();
            l.warning_area = area;
            l
        });
        match n.note {
            PreviewNote::SaveFailed { .. } => return,
            PreviewNote::CopyFailed | PreviewNote::SavedAfterCopyFailure => {
                last.copy = CopyEnd::Failed
            }
            PreviewNote::NewerCopy | PreviewNote::SavedAfterNewerCopy => last.copy = CopyEnd::Newer,
            PreviewNote::MaybeProtected => last.black = true,
            note @ PreviewNote::HidesItself { .. } => last.hidden = Some(note),
            PreviewNote::None
            | PreviewNote::SavedAs
            | PreviewNote::ClipSaved { .. }
            | PreviewNote::ClipMessage { .. } => {}
        }
        self.show_preview();
    }

    /// A click on a Windows notification, with the arguments of the part clicked: opens the
    /// editor on that capture as a click on the card does, or asks where to save it after a
    /// failed save. A capture no longer kept (Core started again since, or more captures
    /// came after it) opens nothing; that is logged.
    pub(super) fn on_notification(&mut self, args: &str) {
        let Some((session, capture, click)) = parse_launch(args) else {
            log_rejected_notification(args);
            return;
        };
        let earlier_run = session != self.session;
        if !earlier_run && matches!(click, Click::Clip | Click::Folder | Click::CopyFile) {
            self.on_clip_click(capture, click);
            return;
        }
        if !earlier_run && let Some(f) = self.waiting.recovery.get(capture) {
            if click == Click::Open {
                self.open_kept(capture);
                return;
            }
            if click == Click::SaveElsewhere && f.offer == Offer::Windows {
                self.on_preview(capture, PreviewAction::SaveElsewhere);
            }
            return;
        }
        // Only a live Windows failure offer can request another write.
        if click == Click::SaveElsewhere {
            return;
        }
        if earlier_run || self.kept.get(capture).is_none() {
            info!(
                capture,
                earlier_run, "notification: that capture is no longer kept; nothing opens"
            );
            // As a recording's notice says when its clip is gone.
            self.problem_toast(crate::record_flow::CANNOT_OPEN);
            return;
        }
        info!(capture, ?click, "notification: clicked");
        if self.capture_mut(capture).is_some() {
            self.on_preview(capture, PreviewAction::Open);
            return;
        }
        self.open_kept(capture);
    }

    /// Opens an editor on a notification's `picture` (saved as `file` if it was), near the
    /// notification: Windows shows those on the primary monitor.
    pub(super) fn open_notified_editor(
        &mut self,
        id: u64,
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        area: Option<Rect>,
        parts: crate::overlay_window::Retained,
    ) {
        if let Some(editor) = self.editors.iter().find(|e| e.capture_id() == Some(id)) {
            editor.show_capture();
            return;
        }
        self.retire_offer(id);
        match self.open_editor(picture, file, None) {
            Ok(()) => {
                if let Some(e) = self.editors.last() {
                    e.captured(area, parts);
                    e.track_capture(id);
                }
            }
            Err(e) => warn!("notification: cannot open the editor: {e}"),
        }
    }

    pub(super) fn on_preview(&mut self, capture: u64, action: PreviewAction) {
        if let Some(f) = self.waiting.recovery.get(capture) {
            if matches!(f.offer, Offer::Windows | Offer::Card(_)) {
                match action {
                    PreviewAction::Dismissed => self.finish_recovery(capture),
                    PreviewAction::Open => self.open_kept(capture),
                    PreviewAction::SaveElsewhere => {
                        self.retire_offer(capture);
                        self.save_elsewhere(capture);
                    }
                    PreviewAction::Folder | PreviewAction::Copy | PreviewAction::Share => {}
                }
            }
            return;
        }
        let Some(last) = self.capture_mut(capture) else {
            return;
        };
        if action == PreviewAction::Share {
            self.begin_card_share(capture, false);
            return;
        }
        let from = (action == PreviewAction::Open).then(|| editor_from_card(last));
        last.preview_open = false;
        // The capture's card has ended; a clicked one plays its leave and lets its window go
        // by itself. A recording's card shown since (it took the card's place, as each card
        // shows alone) stays.
        if self.clip_card.is_none() && !self.preview.as_ref().is_some_and(Preview::is_open) {
            self.preview = None;
        }
        match action {
            PreviewAction::Dismissed
            | PreviewAction::Folder
            | PreviewAction::Copy
            | PreviewAction::Share => {}
            PreviewAction::Open => {
                let Some(from) = from else { return };
                if from.file_coming || self.kept.get(capture).is_some() {
                    self.open_notified_editor(
                        capture,
                        from.picture,
                        from.file,
                        from.area,
                        from.parts,
                    );
                } else if let Err(e) = self.open_editor(from.picture, from.file, None) {
                    warn!("preview: cannot open the editor: {e}");
                } else if let Some(e) = self.editors.last() {
                    e.captured(from.area, from.parts);
                }
            }
            PreviewAction::SaveElsewhere => {
                self.save_elsewhere(capture);
            }
        }
        self.forget_finished_capture();
    }

    pub(super) fn save_elsewhere(&mut self, capture: u64) {
        // The dialog is modal: an overlay still fading out would stop under it.
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.end_exit();
        }
        let suggested = file_name(
            Kind::Screenshot,
            local_now(),
            extension(self.settings.screenshots.format),
        );
        let Some((path, format)) = self.choose_save_path(&suggested) else {
            return;
        };
        self.queue_save(
            capture,
            SaveTarget::Exact(Replacement::checked(path)),
            format,
        );
    }

    pub(super) fn choose_save_path(&self, suggested: &str) -> Option<(PathBuf, ImageFormat)> {
        #[cfg(test)]
        if self.test_cards.is_some() || self.overlay.is_none() {
            return self
                .test_save_elsewhere
                .clone()
                .map(|path| (path, ImageFormat::Png));
        }
        snip_output::save_as_dialog_in(0, suggested, None)
    }
}

fn log_rejected_notification(args: &str) {
    if args.is_empty() {
        info!("notification: activated without arguments");
    } else {
        warn!("notification: a click with arguments Facet does not know");
    }
}
