//! Opening editors, serving their requests, unsaved pictures and quitting.

use super::*;

/// A round of unsaved-changes questions ([`App::advance_unsaved`]).
pub(super) struct UnsavedRound {
    /// Core quits at its end (`snip quit`, Quit in the tray menu); else the session ends.
    pub(super) quit: bool,
    /// The editors asked so far (their windows).
    pub(super) asked: Vec<isize>,
    /// The first veto starts one bounded grace period, even across repeated queries.
    pub(super) save_deadline: Option<Instant>,
}

impl App {
    /// Opens an editor window on `picture`, saved as `file` if it was, centred on the
    /// monitor of `near` (the corner card's area). Each call opens its own window.
    pub(crate) fn open_editor(
        &mut self,
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        near: Option<Rect>,
    ) -> Result<(), WinError> {
        self.open_editor_while(picture, file, near, EditorSource::Capture, None, &|| true)
    }

    /// File and paste opens have no save target. Their alpha belongs to the artwork.
    pub(crate) fn open_picture_while(
        &mut self,
        (picture, source, name): crate::open_picture::OpenedPicture,
        still_waiting: &dyn Fn() -> bool,
    ) -> Result<(), WinError> {
        self.open_editor_while(picture, None, None, source, name, still_waiting)
    }

    pub(super) fn open_editor_while(
        &mut self,
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        near: Option<Rect>,
        source: EditorSource,
        imported_name: Option<Arc<str>>,
        still_waiting: &dyn Fn() -> bool,
    ) -> Result<(), WinError> {
        // A decoded paste can be queued behind Quit. Once the unsaved
        // editors have been settled, never acknowledge another editor.
        if self.quit {
            return Err(WinError::new(
                "editor: Core is closing",
                windows::Win32::Foundation::E_ABORT.0,
            ));
        }
        self.mailbox.watch.working(Work::PICTURE);
        let options = EditorOptions {
            show: self.overlay.is_some(),
            frame_style: self.frame_memory.style,
            source,
            auto_copy: self.settings.screenshots.auto_copy_edits,
            near,
            style: None,
            animations: None,
            acrylic: None,
            tools: Some(self.tools.clone()),
            text: self.settings.text.enabled,
            pen_hides: self.settings.text.pen_hides_words,
            renderer: self.renderer.clone(),
            picker_copy_on_click: self.settings.screenshots.picker_copy_on_click,
            picker_copy_format: self.settings.screenshots.picker_copy_format,
            pins: self.settings.screenshots.pins,
        };
        let window = Editor::open_while(picture, file, options, still_waiting)?;
        window.set_imported_name(imported_name);
        window.set_save_as_format(saving::save_as_format(&self.settings.screenshots));
        window.set_png_copies(Rc::clone(&self.png_copies));
        let unsaved = window.needs_save_on_exit();
        self.editors.push(window);
        if unsaved {
            EndBlock::protect_until_refresh();
        }
        self.spare_pictures = None;
        // An open editor keeps the idle trim away; it reads nothing back through them. Those
        // of later captures stay: the next one is faster with them.
        snip_capture::release_kept_staging();
        Ok(())
    }

    /// Keep a picture counted until its window takes over or the job is dropped,
    /// including while its completion waits in the mailbox.
    pub(super) fn spawn_picture<T: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&mut App, T) + Send + 'static,
    ) -> std::io::Result<()> {
        let mb = self.mailbox.clone();
        let opening = CountedWork::picture();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let picture = work();
                mb.send(Event::Call(Box::new(move |app| {
                    let _opening = opening;
                    then(app, picture);
                })));
            })?;
        Ok(())
    }

    /// The external callback for shell_launch::Action::run. Never send
    /// Explorer's file through the normal, mutable recording path.
    pub(crate) fn external_clip(&mut self, path: PathBuf) -> Result<(), &'static str> {
        if self.quit || self.unsaved_round.as_ref().is_some_and(|round| round.quit) {
            return Err("Facet is closing. Try again in a moment");
        }
        let endings = self.recorder.open_external_clip(&path);
        self.show_endings(endings);
        Ok(())
    }

    /// Handles `facet open <file>` when this launch started Core cold: decodes off the UI
    /// thread and opens the editor (or shows a short problem toast if the file cannot open).
    pub(super) fn open_picture_command(&mut self, path: PathBuf) {
        let spawned = self.spawn_picture(
            "facet-open-picture",
            move || crate::open_picture::read_picture_file(&path),
            |app, outcome| {
                if let Err(line) = crate::open_picture::finish_cold_open(outcome, |bitmap| {
                    app.open_picture_while(bitmap, &|| true)
                }) {
                    app.problem_toast(line);
                }
            },
        );
        if let Err(e) = spawned {
            warn!("open: cannot start decode thread: {e}");
            self.problem_toast(crate::open_picture::OPEN_BUSY);
        }
    }

    /// Read the editor's decisions before checking Quit or dropping closed windows.
    pub(super) fn serve_editor_requests(&mut self) {
        let requests: Vec<(usize, EditorRequest)> = self
            .editors
            .iter()
            .enumerate()
            .flat_map(|(i, e)| e.take_requests().into_iter().map(move |r| (i, r)))
            .collect();
        for (i, r) in requests {
            match r {
                EditorRequest::FrameStyle(style) => {
                    if self.frame_memory.choose(style) {
                        self.restart_tool_timer();
                    }
                }
                EditorRequest::CaptureSaving(id) => self.new_attempt(id),
                EditorRequest::CaptureResolved(id, at, path) => self.resolve_capture(id, at, path),
                EditorRequest::Pin => self.pin_from_editor(i),
                EditorRequest::Share | EditorRequest::PollShare => {
                    let allowed = self.accepting_shell();
                    if let Some(editor) = self.editors.get_mut(i) {
                        if let Err(why) = allowed {
                            editor.cancel_share();
                            if r == EditorRequest::Share {
                                editor.share_failed(why);
                            }
                        } else if r == EditorRequest::Share {
                            editor.share_picture(&self.data_dir);
                        } else {
                            editor.poll_share();
                        }
                    }
                }
                EditorRequest::OpenFolder => {
                    let hwnd = self.editors.get(i).map_or(0, Editor::hwnd);
                    // Explorer starts on a thread; its failure comes back to the editor here.
                    let mb = self.mailbox.clone();
                    let failed = move |_| {
                        mb.send(Event::Call(Box::new(move |app: &mut App| {
                            app.editor_folder_failed(hwnd);
                        })));
                    };
                    if self
                        .screenshots_folder()
                        .and_then(|f| open_folder(f, failed))
                        .is_err()
                    {
                        self.editor_folder_failed(hwnd);
                    }
                }
                EditorRequest::OpenSettings => {
                    self.on_command(Command::Window(UiWindow::Settings));
                }
                EditorRequest::PickerCopyOnClick(on) => self.remember_copy_on_click(on),
            }
        }
    }

    pub(super) fn serve_editors(&mut self) {
        self.serve_editor_requests();
        self.advance_unsaved();
        self.editors.retain(Editor::is_open);
        // A recovery can outlive its editor or have no editor at all.
        // Count a capture just once if the editor also has unsaved edits.
        let recovery = &self.waiting.recovery;
        let unsaved = usize::from(self.capture_writes_pending())
            + recovery.pending.len()
            + self
                .editors
                .iter()
                .filter(|e| {
                    e.needs_save_on_exit()
                        && e.capture_id().and_then(|id| recovery.get(id)).is_none()
                })
                .count();
        UNSAVED_EDITORS.set(unsaved);
        let mut block = END_BLOCK.get();
        if block.retry_until.is_some()
            && (unsaved == 0 && !SAVES.with(|s| s.busy())
                || self.unsaved_stamp() != block.retry_stamp)
        {
            block.retry_until = None;
        }
        if block.settle(unsaved) {
            // SAFETY: Core's own window, on its thread.
            if let Err(e) = unsafe { ShutdownBlockReasonDestroy(self.hwnd) } {
                warn!("session end: cannot take the block's reason back: {e}");
            }
            info!("session end: released the block");
        }
        END_BLOCK.set(block);
    }

    /// The screenshots folder the editor window `hwnd` asked for could not be opened
    /// (the detailed reason can contain a path). Tell the editor if still open.
    fn editor_folder_failed(&self, hwnd: isize) {
        warn!("editor: cannot open the screenshots folder");
        if let Some(editor) = self.editors.iter().find(|e| e.hwnd() == hwnd) {
            editor.folder_failed();
        }
    }

    /// An update must not discard a capture that has not reached a file yet.
    /// Quit asks about changed documents and pastes without a file.
    pub(crate) fn has_unsaved_picture(&self) -> bool {
        self.busy()
            || SAVES.with(|s| s.busy())
            || self.capture_writes_pending()
            || self.stage.holds_windows()
            || !self.waiting.recovery.pending.is_empty()
            || self
                .last
                .as_ref()
                .is_some_and(|c| c.saving || c.saved.is_none())
            || !self.closed.is_empty()
            || !self.pin_flattens.is_empty()
            || self.pins.count() != 0
            || PICTURES.with(|p| p.busy())
            || self.unsaved_round.is_some()
            || self.editors.iter().any(Editor::blocks_update)
    }

    pub(crate) fn video_blocks_update(&mut self) -> bool {
        self.recorder.blocks_update(|| {
            // A headless test has its own data directory even with a live helper.
            #[cfg(test)]
            let dir = Some(self.data_dir.clone().into_os_string());
            #[cfg(not(test))]
            let dir = snip_win::test_var_os!(DATA_DIR_VAR).filter(|d| !d.is_empty());
            let name = snip_ipc::video_instance(dir.as_deref().map(Path::new));
            snip_win::wait_for_instance_free(&name, Duration::ZERO)
        })
    }

    pub(super) fn unsaved_editors(&self) -> usize {
        self.editors
            .iter()
            .filter(|e| e.needs_save_on_exit())
            .count()
    }

    /// Asks each editor with unsaved work to close, one after the
    /// other, then quits when `quit` and none is left unsaved. A round already under way
    /// goes on (quitting at its end if either asked for it).
    pub(super) fn ask_unsaved_editors(&mut self, quit: bool) {
        crate::editor_window::KEPT.take();
        match &mut self.unsaved_round {
            Some(round) => round.quit |= quit,
            None => {
                self.unsaved_round = Some(UnsavedRound {
                    quit,
                    asked: Vec::new(),
                    save_deadline: None,
                });
            }
        }
        self.serve_editors();
    }

    /// The round of questions goes on. It ends at once when the user cancels any question, and
    /// when it is for quitting also when any save fails: even a picture without edits may be
    /// nowhere else. Else nothing while an editor asks; when an editor asked is still modified
    /// the round ends there; otherwise the next modified editor asks. Once none is left to
    /// ask, Core quits if the round was for that and no edits are left unsaved. Quitting waits
    /// here for the saves still running, so no answer can change under the questions.
    pub(super) fn advance_unsaved(&mut self) {
        let Some(mut round) = self.unsaved_round.take() else {
            return;
        };
        self.mailbox.watch.working(Work::PICTURE);
        loop {
            let kept = crate::editor_window::KEPT.get();
            if kept.cancelled || (round.quit && kept.save_failed) {
                info!(quit = round.quit, ?kept, "editors asked: cancelled");
                return;
            }
            // Asking an editor to close can join its writer. Never do that
            // during sign-out while the disk may still be busy.
            if !round.quit && (self.capture_writes_pending() || SAVES.with(|s| s.busy())) {
                self.defer_sign_out(round);
                return;
            }
            if self.editors.iter().any(|e| e.is_open() && e.asking()) {
                self.unsaved_round = Some(round);
                return;
            }
            if round.quit && !self.editors.iter().all(Editor::settle_saves) {
                info!("quit: cancelled, a save failed");
                return;
            }
            // A save just settled or a synchronous answer may have resolved a capture.
            self.serve_editor_requests();
            // One that only waits for its save closes by itself (the session's end).
            let needs_question = |e: &&Editor| !e.is_closing() && e.needs_save_on_exit();
            let kept = self
                .editors
                .iter()
                .filter(needs_question)
                .any(|e| round.asked.contains(&e.hwnd()));
            let next = self
                .editors
                .iter()
                .filter(needs_question)
                .find(|e| !round.asked.contains(&e.hwnd()));
            match next {
                Some(e) if !kept => {
                    if self.away() {
                        self.unsaved_round = Some(round);
                        return;
                    }
                    round.asked.push(e.hwnd());
                    let _ = e.ask_close();
                }
                _ => break,
            }
        }
        let unsaved = self.unsaved_editors();
        info!(unsaved, quit = round.quit, "editors asked");
        if !round.quit && self.waiting.recovery.pending.is_empty() {
            return;
        }
        if unsaved != 0 {
            info!(unsaved, "quit: cancelled, edits are unsaved");
            return;
        }
        // Editor saves were joined above. Shutdown drains independent PNG copies.
        if self.capture_writes_pending()
            || (!self.waiting.recovery.pending.is_empty() && self.away())
        {
            self.unsaved_round = Some(round);
        } else if !self.confirm_loss(if round.quit {
            LossAction::Quit
        } else {
            LossAction::SignOut
        }) {
            self.offer_cards(false);
        } else if round.quit {
            self.finish_quit(false);
        }
    }

    /// After either quit check. No further dialogs or queued work can
    /// separate the update deadline check from the decision.
    pub(crate) fn finish_quit(&mut self, update: bool) {
        self.mailbox.watch.stop();
        self.update_quit = update;
        self.quit = true;
        // All questions are resolved. Cancel never gets here.
        self.keys = Keys::default();
        // SAFETY: plain call; it ends this thread's message loop.
        unsafe { PostQuitMessage(0) };
    }
}
