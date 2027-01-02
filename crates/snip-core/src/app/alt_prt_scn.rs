//! Windows' own Alt+PrtScn.

use super::*;

/// What the toast says once Windows' Alt+PrtScn has copied the active window: that it was
/// copied; or, when that window hides itself from screenshots (`hidden`), so that what was
/// copied is what is behind it or black, that, as a problem.
pub(super) fn window_copy_says(hidden: Option<&snip_win::HiddenWindow>) -> ToastSays {
    let Some(h) = hidden else {
        return ToastSays::WindowCopied;
    };
    let name = snip_render::hidden_window_name(&h.name, h.titled);
    let line = snip_render::hides_itself_line(&name, h.hides == snip_win::Hides::Black);
    ToastSays::Say(
        snip_render::ToastKind::Problem,
        snip_render::kept_line(line).unwrap_or(snip_render::HIDES_ITSELF_TEXT),
    )
}

impl App {
    /// Alt+PrtScn went to Windows at `seen`: the first clipboard update with a bitmap within
    /// [`crate::window_copy::WINDOW_COPY_WAIT`] shows "Window copied to clipboard" on the
    /// monitor of the active window, which Windows copies. Only while the clipboard is
    /// listened to ([`App::sync_clipboard_listener`]: `copied_toast` on, not paused).
    pub(super) fn on_window_copy(&mut self, seen: Instant) {
        if !self.clipboard_listening || self.overlay.is_none() {
            return;
        }
        let Some(area) = snip_win::active_window_area() else {
            return;
        };
        self.note_window_copy_hidden();
        self.window_copy.arm(seen, area);
    }

    /// The window Windows copies, while it is still the active one: one affinity read, its
    /// name only when it hides; the toast says so ([`window_copy_says`]).
    fn note_window_copy_hidden(&mut self) {
        self.window_copy_hidden = snip_win::foreground_hides();
        if let Some(h) = &self.window_copy_hidden {
            warn!(
                pid = h.pid,
                black = h.hides == snip_win::Hides::Black,
                "alt+prtscn: the active window hides itself from screenshots"
            );
        }
    }

    /// The clipboard changed. While an Alt+PrtScn the hook saw waits, the toast if it now
    /// holds a bitmap another program placed (only the formats and the owner are asked).
    /// Otherwise, over an administrator window, acknowledge Windows' own copy.
    /// Its size alone can never justify another capture, an overlay or a save.
    pub(super) fn on_clipboard_changed(&mut self) {
        if !self.clipboard_listening || self.overlay.is_none() {
            return;
        }
        if self.window_copy.is_armed() {
            let shown = self
                .window_copy
                .on_update(Instant::now(), snip_win::clipboard_has_foreign_bitmap());
            if let Some((seen, area)) = shown {
                self.show_window_copy_toast(area, Some(ms_since(seen)));
                return;
            }
            if self.window_copy.is_armed() {
                // Something else was copied first; the key's copy may still come.
                return;
            }
        }
        let Some((kind, area, sequence)) = snip_win::elevated_copy(|| {
            if self.settings.shortcuts.take_print_screen
                && !self.delay_pending()
                && !self.routing.escape
                && !self.routing.keys
            {
                self.overlay.as_ref().map(|o| o.layout().virtual_bounds())
            } else {
                None
            }
        }) else {
            return;
        };
        if !self.window_copy.first_notice(sequence) {
            return;
        }
        match kind {
            snip_win::CopyKind::Window => {
                self.note_window_copy_hidden();
                self.show_window_copy_toast(area, None);
            }
            snip_win::CopyKind::Screen => {
                self.show_toast(area, ToastSays::Copied);
                info!(
                    shown = self.toast.is_some(),
                    "prtscn: administrator screen copy notice"
                );
            }
        }
    }

    /// "Window copied to clipboard" (or that the window hides itself) over `area`;
    /// `copied_ms` from the key to the copy when the hook saw the key.
    fn show_window_copy_toast(&mut self, area: Rect, copied_ms: Option<f64>) {
        let t = Instant::now();
        let says = window_copy_says(self.window_copy_hidden.as_ref());
        self.show_toast(area, says);
        info!(
            copied_ms,
            elevated = copied_ms.is_none(),
            hidden = self.window_copy_hidden.is_some(),
            toast_ms = ms_since(t),
            shown = self.toast.is_some(),
            "alt+prtscn: toast"
        );
    }

    /// Listens to the clipboard while copy notices can show: `copied_toast` on, not
    /// paused, keys in use and first run done (the hook's keys stand then). Each copy then
    /// wakes Core for two format queries, so an administrator window's copy, whose key the
    /// hook cannot see, is heard too. Call after anything that changes those.
    pub(super) fn sync_clipboard_listener(&mut self) {
        let wanted = self.settings.screenshots.copied_toast
            && !self.paused
            && self.use_keys
            && self.first_run_done;
        if wanted == self.clipboard_listening {
            return;
        }
        match snip_win::listen_to_clipboard(self.hwnd.0 as isize, wanted) {
            Ok(()) => self.clipboard_listening = wanted,
            Err(e) if wanted => warn!("alt+prtscn: cannot listen to the clipboard: {e}"),
            // Removing failed: the window no longer listens anyway.
            Err(_) => self.clipboard_listening = false,
        }
        if !self.clipboard_listening {
            self.window_copy.disarm();
        }
    }
}
