//! Closing, and the question before it.

use super::*;

impl State {
    pub(super) fn bring_forward(&mut self, action: &'static str) {
        if self.show {
            let fs_before = (self.fg_hooks.full_screen_app)();
            if (self.fg_hooks.is_iconic)(self.hwnd) {
                (self.fg_hooks.show_window)(self.hwnd, SW_RESTORE);
            }
            self.fg_hooks
                .after_show(self.hwnd, fs_before, Some(action), |game, before| {
                    self.queue_foreground_on_helper(game, before)
                });
        }
    }

    pub(super) fn is_modified(&self) -> bool {
        self.saves_out != 0 || self.markup.doc.is_modified() || self.markup.label_modified()
    }

    pub(super) fn needs_file(&self, ending: bool) -> bool {
        self.file.is_none() && (self.failed_save || (ending && self.source == EditorSource::Paste))
    }

    /// The window's close button, Alt+F4: with unsaved changes, asks first (the question in
    /// the window, Windows' task dialog when its swap chain is lost); Save without a file
    /// is Save as. While a save of the drawing as it is still runs, the window only hides, and
    /// closes once the file is written; should that fail, it comes back and says so. A save of
    /// an older drawing is waited for first: the question comes after it.
    pub(super) fn close_asked(&mut self, ending: bool) {
        self.stop_share();
        self.leave_spot();
        if self.asking() || self.closing || self.close_after_save() || !self.finish_saves() {
            return;
        }
        self.auto.note(self.markup.finish_label(true));
        if self.markup.doc.is_modified() || self.needs_file(ending) {
            self.end_press();
            if self.can_ask_in_window() {
                self.ask_unsaved();
                return;
            }
            match snip_win::ask_unsaved(self.hwnd.0 as isize) {
                CloseChoice::Cancel => {
                    note_kept(|k| k.cancelled = true);
                    return;
                }
                CloseChoice::Save => {
                    if !self.save_over_file(Saving::Wait) {
                        note_kept(|k| k.cancelled = true);
                        return;
                    }
                }
                CloseChoice::Discard => self.discard_capture(),
            }
        }
        self.close_now();
    }

    /// Hides the window until the save of its drawing as it is ends, if one still runs;
    /// whether it did.
    fn close_after_save(&mut self) -> bool {
        let running = self.save_running.as_ref().is_some_and(|t| !t.is_finished());
        if !running
            || self.saves_out == 0
            || self.markup.label_modified()
            || self
                .saving_to
                .as_ref()
                .is_none_or(|(_, revision)| self.markup.doc.revision() != revision.drawing)
        {
            return false;
        }
        // SAFETY: our window, on its thread; closing it ends the timer.
        if unsafe { SetTimer(Some(self.hwnd), CLOSING_TIMER, 250, None) } == 0 {
            return false;
        }
        self.closing = true;
        self.cancel_foreground_helper();
        self.flush_closing_copy();
        self.hide_tooltip();
        if self.show {
            (self.fg_hooks.show_window)(self.hwnd, SW_HIDE);
        }
        info!("editor: hidden, closes once its save ends");
        true
    }

    /// The hidden window's save ended, `saved` false when it failed (or it is waited for
    /// here): the window closes only with its drawing in the file. Otherwise it comes back:
    /// with the failure's message, or asking as any close does.
    pub(super) fn finish_closing(&mut self, saved: bool) {
        self.closing = false;
        // SAFETY: our window and timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), CLOSING_TIMER) };
        let saved = saved && self.finish_saves();
        if saved && !self.failed_save && !self.markup.doc.is_modified() {
            self.close_now();
            return;
        }
        warn!("editor: back, its save failed");
        if self.show {
            // Never over a full-screen game: there it only shows again behind it.
            let (game, minimized) = (
                (self.fg_hooks.full_screen_app)().is_some(),
                (self.fg_hooks.is_iconic)(self.hwnd),
            );
            let how = match (game, minimized) {
                (true, _) => SW_SHOWNA,
                (false, true) => SW_RESTORE,
                (false, false) => SW_SHOW,
            };
            (self.fg_hooks.show_window)(self.hwnd, how);
        }
        self.whole = true;
        if saved {
            self.close_asked(false);
        }
    }

    pub(super) fn discard_capture(&mut self) {
        if let Some(id) = self.capture.take() {
            self.requests
                .push(EditorRequest::CaptureResolved(id, Instant::now(), None));
        }
    }

    /// Closes the window, whatever its changes.
    pub(super) fn close_now(&mut self) {
        self.stop_share();
        if let Some(mut uia) = self.automation.take() {
            uia.forget(self.hwnd);
        }
        self.forget_text_reply();
        self.cancel_foreground_helper();
        // A scan under way is dropped: its result never reaches the closed window.
        self.cancel_scan();
        self.flush_closing_copy();
        if let Some(trace) = &mut self.trace {
            trace.flush();
        }
        self.closed = true;
        self.press_boost = None;
        self.anim_boost = None;
        self.pacer.disarm_cooldown();
        // The blurs' scratch bitmaps and the ink tessellations go back to the video memory
        // now, not when Core next drops closed editors.
        if let Some(t) = &mut self.target {
            t.trim();
        }
        // SAFETY: our window, on its thread; the state pointer is cleared first, so the
        // messages of its destruction get the default handling.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TOOLTIP_TIMER);
            let _ = KillTimer(Some(self.hwnd), ZOOM_CHIP_TIMER);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
        info!("editor: closed");
    }
}
