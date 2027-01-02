//! Screen recording and what happens to the finished clip.

use super::*;

impl App {
    /// A recording is under way: starting, counting down, recording, paused or finishing.
    pub fn recording(&self) -> bool {
        self.recorder.active()
    }

    /// The recording helper's report of the recording's state (`Request::RecordingState`),
    /// and what shows when it ended.
    pub fn on_recording_state(&mut self, state: snip_ipc::RecState) {
        if let Some(o) = &mut self.overlay {
            match &state {
                snip_ipc::RecState::Countdown { .. } | snip_ipc::RecState::Recording { .. } => {
                    o.release_record_hold();
                }
                snip_ipc::RecState::Failed { .. }
                | snip_ipc::RecState::Discarded
                | snip_ipc::RecState::TooShort => {
                    o.cancel_record_hold();
                }
                _ => {}
            }
        }
        let endings = self.recorder.on_state(state);
        self.sync_display_hold();
        self.show_endings(endings);
        self.sync_key_routing();
    }

    /// Starts recording `selection` with per-start [`RecordOptions`].
    pub(crate) fn start_recording_with(
        &mut self,
        selection: RecordSelection,
        options: RecordOptions,
    ) -> Result<(), RecordRefusal> {
        let started = self.recorder.start(
            &self.settings,
            &self.data_dir,
            &self.session,
            selection,
            options,
        );
        self.sync_display_hold();
        match started {
            // A recording keeps the idle trim away; it reads nothing back through them.
            Ok(()) => {
                self.spare_pictures = None;
                snip_capture::release_kept_staging();
            }
            Err(RecordRefusal::AlreadyRunning) => self.say_already_running(),
            Err(RecordRefusal::NoFolder) => self.show_endings(vec![Ending::Message {
                title: crate::record_flow::STOPPED_TITLE,
                line: crate::record_flow::failed_line(
                    snip_ipc::StopReason::WriteFailed,
                    !self.settings.recording.auto_save,
                ),
            }]),
            Err(RecordRefusal::NoHelper | RecordRefusal::BadJob) => {
                self.show_endings(vec![Ending::Message {
                    title: crate::record_flow::STOPPED_TITLE,
                    line: crate::record_flow::FAILED,
                }])
            }
            Err(RecordRefusal::Off | RecordRefusal::ZoneTooSmall) => {}
        }
        self.sync_key_routing();
        started
    }

    /// A Record asked for by Home, the tray or `facet.exe record`: the overlay on its
    /// Record side. Refused with recording off, and while a recording runs (with the top
    /// toast).
    pub(crate) fn record_request(&mut self, mode: Option<ModeName>) -> Result<(), &'static str> {
        if !self.settings.recording.enabled {
            return Err(RECORDING_OFF);
        }
        if self.recorder.active() {
            self.say_already_running();
            return Err(ALREADY_RUNNING);
        }
        self.trigger_at = Some(Instant::now());
        self.hook_ms = None;
        self.capture(Start::Record(mode.map(mode_from_name)));
        Ok(())
    }

    /// Windows locked, disconnected, put to sleep or turned off the display (`why`): a
    /// recording under way stops as its Stop button stops it, keeping its file; the helper
    /// discards a countdown.
    pub(super) fn stop_recording_for(&mut self, why: &'static str) {
        if !self.recorder.may_record() {
            return;
        }
        info!(
            why,
            "record: stop, as Windows locked, slept or turned the display off"
        );
        self.recorder.send(snip_ipc::VideoRequest::Stop);
    }

    /// Holds the display on while a recording runs, from its start until it has ended
    /// (kept, discarded, refused or the helper gone): Windows' display timeout never ends
    /// one; the user turning the display off still does ([`Event::StopRecording`]).
    pub(super) fn sync_display_hold(&mut self) {
        let wanted = self.recorder.active();
        if wanted != self.display_held {
            self.display_held = wanted;
            info!(on = wanted, "display: held on while recording");
            (self.display_hold)(wanted);
        }
    }

    /// The recording helper follows the overlay: started ahead of the job once it shows its
    /// Record side, told to end when it closes without a recording
    /// ([`Recorder::sync_ahead`]).
    pub(super) fn sync_record_ahead(&mut self) {
        let (open, record_ready) = self.overlay.as_ref().map_or((false, false), |o| {
            (o.is_open(), o.on_record_side() || o.can_record_selection())
        });
        let offered = self.settings.recording.enabled;
        self.recorder.sync_ahead(open, record_ready, offered);
        if open && record_ready && offered {
            let settled = self
                .overlay
                .as_ref()
                .and_then(crate::overlay_window::Overlay::settled_record_selection);
            self.recorder
                .expect(settled.as_ref(), self.settings.recording.fps);
        }
    }

    fn say_already_running(&mut self) {
        info!("record: a recording is already running");
        self.problem_toast(ALREADY_RUNNING);
    }

    /// Where a recording's toast shows: on the recording's monitor, else the primary one.
    pub(super) fn toast_area(&self) -> Rect {
        self.recorder
            .area()
            .or_else(|| primary_work_area().ok().map(|(r, _)| r))
            .unwrap_or_default()
    }

    pub(super) fn on_video_event(&mut self, event: VideoEvent) {
        let was_active = self.recorder.active();
        let endings = match event {
            VideoEvent::Exited { child, code } => self.recorder.on_exit(child, code),
            VideoEvent::Launched { child, result } => self.recorder.on_launched(child, result),
            VideoEvent::Reply {
                child,
                start,
                clip,
                reply,
                server,
            } => self.recorder.on_reply(child, start, clip, reply, server),
            VideoEvent::Found { reply, server } => self.recorder.on_found(reply, server),
        };
        if was_active
            && !self.recorder.active()
            && let Some(o) = &mut self.overlay
        {
            o.cancel_record_hold();
        }
        self.sync_display_hold();
        self.show_endings(endings);
        self.sync_key_routing();
    }

    /// Shows what a recording ended with, as `[screenshots]` says ([`preview_wanted`]):
    /// the saved clip's notice when `preview` allows it, a message, or a saved clip's
    /// warning, when `preview_errors` does (a warning not allowed leaves the plain notice to
    /// `preview`), as a Windows notification or the corner card; toasts always. A clip the
    /// helper opened for review (`[recording] after_stop = "review"`) has no notice.
    /// A clip made with auto-save off goes on the clipboard first only when not opened for
    /// review; its notice says so, or, when no notice says it (a warning, the preview off),
    /// a toast does. What comes after such a copy shows once the clipboard has answered,
    /// which this thread does not wait for. Their notice's number is given now, so that it
    /// tells which recording ended last, however long the copy takes.
    pub(super) fn show_endings(&mut self, endings: Vec<Ending>) {
        if endings.is_empty() {
            return;
        }
        let id = self.next_clip;
        self.next_clip += 1;
        self.show_endings_after(id, None, endings);
    }

    /// [`App::show_endings`], their notice numbered `id`, and the clip `copied` before them
    /// (or not), if it was to be.
    fn show_endings_after(&mut self, id: u64, copied: Option<CopyEnd>, endings: Vec<Ending>) {
        // Until a notice has said it.
        let mut untold = copied.is_some();
        let mut endings = endings.into_iter();
        while let Some(ending) = endings.next() {
            match ending {
                Ending::Copy {
                    path,
                    temporary: true,
                } => {
                    let rest = endings.collect();
                    self.copy_clip(&path, move |app, copy| {
                        info!(?copy, "record: the clip copied (auto-save off)");
                        app.show_endings_after(id, Some(copy), rest);
                    });
                    return;
                }
                Ending::Copy { path, .. } => self.copy_clip(&path, |_, copy| {
                    info!(?copy, "record: saved game clip also copied to clipboard");
                }),
                Ending::Toast {
                    problem,
                    text,
                    quiet_game,
                } => {
                    if !problem
                        && text == crate::record_flow::TOO_SHORT
                        && quiet_game
                        && self.settings.recording.game_hud != snip_settings::GameHudMode::Off
                    {
                        info!("record: too-short toast suppressed (game HUD shows it)");
                        continue;
                    }
                    let kind = if problem {
                        snip_render::ToastKind::Problem
                    } else {
                        snip_render::ToastKind::Note
                    };
                    let area = self.toast_area();
                    self.show_toast(area, ToastSays::Say(kind, text));
                }
                Ending::Saved {
                    path,
                    thumbnail,
                    mut warning,
                    quiet_game,
                } => {
                    // A warning that says the clip was copied no longer does; the toast says
                    // that a copy failed. With a newer copy the notice says where the clip is.
                    let not_copied = match copied {
                        Some(CopyEnd::Failed) => Some(snip_render::ClipWarning::new(
                            crate::record_flow::COPY_FAILED_TITLE,
                            crate::record_flow::COPY_FAILED,
                        )),
                        Some(CopyEnd::Newer) => Some(crate::record_flow::still_here()),
                        Some(CopyEnd::Copied) | None => None,
                    };
                    if let Some(plain) = not_copied {
                        warning = Some(warning.map_or(plain, crate::record_flow::not_copied));
                    }
                    let temporary =
                        copied.is_some() || snip_ipc::is_temporary_clip(&path, &self.data_dir);
                    let screenshots = &self.settings.screenshots;
                    let note = |warning| PreviewNote::ClipSaved { warning, temporary };
                    if let Some(w) = warning
                        && !preview_wanted(&note(warning), screenshots)
                    {
                        info!(
                            title = w.title,
                            "record: warning not shown (preview_errors off)"
                        );
                        warning = None;
                    }
                    // A clip that is neither saved nor copied has no plain notice: the
                    // toast says the copy failed.
                    let plain_but_not_copied =
                        temporary && copied != Some(CopyEnd::Copied) && warning.is_none();
                    if plain_but_not_copied {
                        continue;
                    }
                    if warning.is_none()
                        && (quiet_game
                            || (self.settings.recording.game_mode
                                && (self.full_screen_check)().is_full_screen_game()))
                    {
                        info!("record: notification suppressed for full-screen game");
                        if copied == Some(CopyEnd::Copied)
                            && quiet_game
                            && self.settings.recording.game_hud != snip_settings::GameHudMode::Off
                        {
                            untold = false;
                        }
                        continue;
                    }
                    if !preview_wanted(&note(warning), screenshots) {
                        continue;
                    }
                    self.clips.push_back((id, path.clone()));
                    while self.clips.len() > crate::notify::KEPT {
                        if let Some((gone, _)) = self.clips.pop_front()
                            && let Some(n) = self.notifier.as_mut()
                        {
                            n.withdraw(gone);
                        }
                    }
                    // Auto-save off: the notice says the clip was copied, or that the copy
                    // failed; another warning in its place leaves that to the toast.
                    let told = match (copied, warning) {
                        (Some(CopyEnd::Copied), None) => true,
                        (Some(CopyEnd::Failed), Some(w)) => {
                            w.title == crate::record_flow::COPY_FAILED_TITLE
                        }
                        _ => false,
                    };
                    let saved = ClipNotice::Saved {
                        path,
                        thumbnail,
                        warning,
                    };
                    self.show_clip_notice(id, saved, !temporary);
                    if told {
                        untold = false;
                    }
                }
                Ending::Message { title, line } => {
                    let mut w = snip_render::ClipWarning::new(title, line);
                    if copied.is_some_and(|c| c != CopyEnd::Copied) {
                        w = crate::record_flow::not_copied(w);
                    }
                    let (title, line) = (w.title, w.line);
                    let note = PreviewNote::ClipMessage(w);
                    if !preview_wanted(&note, &self.settings.screenshots) {
                        info!("record: message not shown (preview_errors off)");
                        continue;
                    }
                    self.show_clip_notice(id, ClipNotice::Message { title, line }, true);
                }
            }
        }
        if untold && let Some(copy) = copied {
            self.say_clip_copied(copy);
        }
    }

    /// The toast that says a clip was copied, or could not be.
    pub(super) fn say_clip_copied(&mut self, copy: CopyEnd) {
        let says = match copy {
            CopyEnd::Copied => {
                ToastSays::Say(snip_render::ToastKind::Done, crate::record_flow::COPIED)
            }
            CopyEnd::Newer => return,
            CopyEnd::Failed => copy_failed_toast(),
        };
        let area = self.toast_area();
        self.show_toast(area, says);
    }

    /// Copies the clip at `path`, and has `then` run here once it is on the clipboard or
    /// could not be put there.
    pub(super) fn copy_clip(
        &self,
        path: &Path,
        then: impl FnOnce(&mut App, CopyEnd) + Send + 'static,
    ) {
        let mb = self.mailbox.clone();
        let done = move |result: Result<(), snip_output::ClipError>| {
            if let Err(e) = &result {
                warn!("record: cannot copy the clip: {e:?}");
            }
            let copy = CopyEnd::from(&result);
            mb.send(Event::Call(Box::new(move |app: &mut App| then(app, copy))));
        };
        (self.copy_file)(path, Box::new(done));
    }

    /// Hands a recording's notice to the notifier, with `[screenshots] notification =
    /// "windows"` ([`App::uses_notification`]); otherwise, or when Windows refuses it, the
    /// corner card shows it.
    /// `auto_save` off says the clip was copied rather than saved.
    pub(super) fn show_clip_notice(&mut self, id: u64, clip: ClipNotice, auto_save: bool) {
        if self.locked.is_none() {
            self.ask_whether_locked(false);
        }
        if self.locked == Some(true) {
            if self.held.clip.as_ref().is_none_or(|held| held.0 < id) {
                self.held.clip = Some((id, clip, auto_save));
            }
            return;
        }
        if id < self.newest_clip {
            return;
        }
        self.newest_clip = id;
        if !self.uses_notification() {
            self.show_clip_card(id, clip, auto_save);
            return;
        }
        // Windows shows no banner over a full-screen browser or video.
        if (self.full_screen_check)().non_game_app {
            let (kind, title) = clip.toast(auto_save);
            self.show_toast(self.toast_area(), ToastSays::Say(kind, title));
        }
        if let Some(notifier) = self.notifier.as_mut() {
            notifier.show(Notice {
                receipt: None,
                capture: id,
                note: PreviewNote::None,
                auto_save,
                picture: Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 })),
                copied_at: None,
                clip: Some(clip),
            });
        }
    }

    /// Shows a recording's notice on the corner card, in its recording layout with the card's motion and `preview_seconds`. One card shows at a time: a
    /// capture's card showing goes.
    pub(super) fn show_clip_card(&mut self, id: u64, clip: ClipNotice, auto_save: bool) {
        let (note, thumbnail) = match clip {
            ClipNotice::Saved {
                thumbnail, warning, ..
            } => (
                PreviewNote::ClipSaved {
                    warning,
                    temporary: !auto_save,
                },
                thumbnail,
            ),
            ClipNotice::Message { title, line } => (
                PreviewNote::ClipMessage(snip_render::ClipWarning::new(title, line)),
                None,
            ),
        };
        // A card still showing gives its place to this one ([`Preview::show_clip`]).
        let old = self.take_preview();
        if let Some(last) = self.last.as_mut() {
            last.preview_open = false;
        }
        self.clip_card = Some((id, note.clone()));
        let Some(overlay) = self.overlay.as_mut() else {
            info!(id, "record: no windows in this run; the card is not shown");
            return;
        };
        if let Err(e) = overlay.device() {
            warn!("record: the renderer is lost; no card: {e}");
            self.clip_card = None;
            return;
        }
        let mb = self.mailbox.clone();
        let shown = Preview::show_clip(
            &overlay.renderer(),
            &self.card_slot,
            note,
            thumbnail,
            auto_save,
            self.settings.screenshots.preview_seconds,
            move |action| mb.send(Event::ClipCard { id, action }),
            old,
        );
        match shown {
            Ok(p) => self.preview = Some(p),
            Err(e) => {
                warn!("record: cannot show the card: {e}");
                self.clip_card = None;
            }
        }
    }

    /// The recording's corner card showing now (or asked for, in a run without windows):
    /// its clip number and what it says; for tests.
    pub fn clip_card(&self) -> Option<(u64, PreviewNote)> {
        self.clip_card.clone()
    }

    /// Share keeps a recording's corner card open. Other actions end it (reported through the
    /// mailbox; tests call it): Open plays the clip, Folder shows it in Explorer, Copy puts
    /// its file on the clipboard, as the notification's buttons do.
    pub fn on_clip_card(&mut self, id: u64, action: PreviewAction) {
        if action == PreviewAction::Share {
            self.begin_card_share(id, true);
            return;
        }
        if self
            .clip_card
            .as_ref()
            .is_some_and(|(shown, _)| *shown == id)
        {
            self.clip_card = None;
            // A click: the card plays its leave and lets its window go by itself.
            if !self.preview.as_ref().is_some_and(Preview::is_open) {
                self.preview = None;
            }
        }
        let click = match action {
            PreviewAction::Open => Click::Clip,
            PreviewAction::Folder => Click::Folder,
            PreviewAction::Copy => Click::CopyFile,
            PreviewAction::Dismissed | PreviewAction::SaveElsewhere | PreviewAction::Share => {
                return;
            }
        };
        self.on_clip_click(id, click);
    }

    /// A click on a recording's notification or card: the clip in the player, in Explorer,
    /// or on the clipboard. Only a clip this run kept, inside the recordings folder, is acted on.
    pub(super) fn on_clip_click(&mut self, id: u64, click: Click) {
        let Some(path) = self
            .clips
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, p)| p.clone())
        else {
            info!(
                id,
                "notification: that clip is no longer kept; nothing opens"
            );
            return;
        };
        // Even a metadata check can wait for an unreachable share. A late answer
        // must not reopen a forgotten clip or overwrite a more recent copy.
        let temporary = snip_ipc::is_temporary_clip(&path, &self.data_dir);
        let folder = self.settings.recording.folder.clone();
        let sequence = (click == Click::CopyFile && self.overlay.is_some())
            .then(snip_output::clipboard_number);
        let mb = self.mailbox.clone();
        let started = std::thread::Builder::new()
            .name("snip-clip-check".into())
            .spawn(move || {
                let allowed = temporary
                    || snip_win::recordings_path(&folder)
                        .is_ok_and(|root| snip_ipc::clip_path_allowed(&path, &root));
                let exists = allowed && path.is_file();
                mb.send(Event::Call(Box::new(move |app| {
                    if !app.clips.iter().any(|(i, p)| *i == id && *p == path) {
                        return;
                    }
                    if !allowed || (!temporary && folder != app.settings.recording.folder) {
                        warn!(id, "notification: the clip is not in the recordings folder");
                        app.clip_problem(crate::record_flow::CLIP_ELSEWHERE);
                    } else if !exists {
                        info!(id, "notification: the clip is no longer there");
                        app.clip_problem(crate::record_flow::CLIP_GONE);
                    } else if sequence.is_none_or(|n| n == snip_output::clipboard_number()) {
                        app.act_on_clip(id, click, &path);
                    }
                })));
            });
        if let Err(e) = started {
            warn!("notification: cannot check the clip: {e}");
            self.clip_problem(crate::record_flow::CANNOT_OPEN);
        }
    }

    fn clip_problem(&mut self, text: &'static str) {
        self.show_endings(vec![Ending::Toast {
            problem: true,
            text,
            quiet_game: false,
        }]);
    }

    fn act_on_clip(&mut self, id: u64, click: Click, path: &Path) {
        info!(id, ?click, "notification: a recording's button");
        match click {
            Click::Clip | Click::Open => {
                let endings = self.recorder.open_clip(path);
                self.show_endings(endings);
            }
            Click::Folder => (self.reveal)(path),
            Click::CopyFile => self.copy_clip(path, App::say_clip_copied),
            Click::SaveElsewhere => {}
        }
    }
}

/// The capture bar's Snip and Record switch for the capture `start` opens: offered while
/// recording is on (`recording.enabled`, read at each capture, so a change made
/// while Core runs shows at the next one), on its Record side for a Record trigger.
pub(super) fn offer_video(overlay: &mut Overlay, settings: &Settings, start: Start) {
    overlay.set_video(
        settings.recording.enabled,
        matches!(start, Start::Record(_)),
    );
    overlay.set_record_countdown(settings.recording.countdown);
    let r = &settings.recording;
    overlay.set_record_sound(r.system_sound, r.microphone);
}

/// Why a recording under way stops on the hidden window's message `msg` with `wparam`,
/// `display` being the session display's state a `PBT_POWERSETTINGCHANGE` carries: the
/// session locks or is disconnected, the PC is going to sleep, or the display turns off
///. A display change is none: the recording goes on, and the
/// helper stops it itself, keeping the file, when its monitor or window is gone.
pub(super) fn recording_stop_reason(
    msg: u32,
    wparam: usize,
    display: Option<u32>,
) -> Option<&'static str> {
    match windows_close_reason(msg, wparam, display)? {
        CloseReason::DisplayChanged => None,
        reason => Some(reason.describe()),
    }
}
