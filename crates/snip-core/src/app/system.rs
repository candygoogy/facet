//! What Facet changes in Windows and puts back.

use super::*;

/// The Windows settings Core has changed, and where they are changed.
pub(super) struct System {
    pub(super) journal: Option<Journal>,
    pub(super) store: Box<dyn Store>,
    pub(super) apply: bool,
    /// Tell the shell when link associations change: only with the real desktop.
    pub(super) notify_shell: bool,
    /// The exit work has run.
    pub(super) exited: bool,
}

impl System {
    pub(super) fn apply_choices(
        &mut self,
        settings: &Settings,
        paused: bool,
    ) -> Option<AlwaysStatus> {
        let links = settings.shortcuts.always_win_shift_s;
        let notices = settings.screenshots.notification == Notification::Windows;
        let startup = settings.general.start_at_sign_in;
        let print_screen = settings.shortcuts.take_print_screen && !paused;
        let exe = (links || notices || startup).then(std::env::current_exe);
        if self.apply
            && let Some(journal) = self.journal.as_mut()
            && exe.as_ref().is_some_and(Result::is_ok)
            && let Err(e) = journal.record_first_start(
                self.store.as_ref(),
                links,
                notices,
                startup,
                print_screen,
            )
        {
            error!("Windows settings not changed: {e}");
            return links.then(|| AlwaysStatus::Failed(e.to_string()));
        }
        // The shared Print Screen value follows the durable checkpoint immediately.
        if print_screen {
            self.set(&PRINT_SCREEN, "0");
        } else {
            self.restore(&PRINT_SCREEN);
        }
        let always = self.screenclip(links);
        self.notification(notices);
        match exe.filter(|_| startup) {
            Some(Ok(exe)) => self.set(&STARTUP, &format!("\"{}\"", exe.display())),
            Some(Err(e)) => warn!("startup entry: the program's path is unknown: {e}"),
            None => self.restore(&STARTUP),
        }
        always
    }

    fn pending(&self, id: &str) -> bool {
        self.journal
            .as_ref()
            .is_some_and(|j| j.recorded(id).is_some())
    }

    /// Makes `s` hold `data`, recording the old value first.
    fn set(&mut self, s: &SystemSetting, data: &str) {
        // A first change needs the original even if it matches. The
        // journal will read and verify it, so do not query it here too.
        if self.pending(s.id) && self.store.read(s.key, s.value).as_deref() == Some(data) {
            return;
        }
        if !self.apply {
            info!(
                id = s.id,
                "no system changes: would set {}\\{}", s.key, s.value
            );
            return;
        }
        let Some(journal) = self.journal.as_mut() else {
            warn!(id = s.id, "no journal: the setting is left alone");
            return;
        };
        match journal.change(self.store.as_mut(), s.id, s.key, s.value, Some(data)) {
            Ok(()) => info!(id = s.id, "Windows setting changed"),
            Err(e) => error!(id = s.id, "Windows setting not changed: {e}"),
        }
    }

    /// Puts `s` back as it was before Core changed it.
    fn restore(&mut self, s: &SystemSetting) {
        if !self.pending(s.id) {
            return;
        }
        if !self.apply {
            info!(
                id = s.id,
                "no system changes: would restore {}\\{}", s.key, s.value
            );
            return;
        }
        let Some(journal) = self.journal.as_mut() else {
            return;
        };
        match journal.restore(self.store.as_mut(), s.id) {
            Ok(()) => info!(id = s.id, "Windows setting restored"),
            Err(e) => error!(id = s.id, "Windows setting not restored: {e}"),
        }
    }

    /// Makes snip's handler of `ms-screenclip:` links registered when `on` and
    /// gone otherwise, through the journal. Where the switch stands afterwards, or `None`
    /// when nothing was looked at: off with nothing recorded, no system changes, no journal.
    pub(super) fn screenclip(&mut self, on: bool) -> Option<AlwaysStatus> {
        if !on && !screenclip::journal_ids().any(|id| self.pending(id)) {
            return None;
        }
        if !self.apply {
            info!(
                on,
                "no system changes: would switch Facet's ms-screenclip handler"
            );
            return None;
        }
        let Some(journal) = self.journal.as_mut() else {
            warn!("no journal: Facet's ms-screenclip handler is left alone");
            return None;
        };
        let was = screenclip::is_registered(self.store.as_ref());
        let status = if on {
            match std::env::current_exe() {
                Ok(exe) => {
                    screenclip::enable(journal, self.store.as_mut(), &exe.display().to_string())
                }
                Err(e) => {
                    AlwaysStatus::Failed(format!("the program\u{2019}s path is unknown: {e}"))
                }
            }
        } else {
            screenclip::disable(journal, self.store.as_mut())
        };
        if self.notify_shell && was != screenclip::is_registered(self.store.as_ref()) {
            screenclip::associations_changed();
        }
        match &status {
            AlwaysStatus::Failed(why) => error!(on, "ms-screenclip handler: {why}"),
            s => info!(on, status = %s, "ms-screenclip handler"),
        }
        Some(status)
    }

    /// Makes snip's notification activator registered when `on` and gone
    /// otherwise, through the journal: Windows starts snip with it for a click on a
    /// notification while Core is not running. Nothing without system changes or a journal,
    /// or when off with nothing recorded.
    fn notification(&mut self, on: bool) {
        if !on && !notification::journal_ids().any(|id| self.pending(id)) {
            return;
        }
        if !self.apply {
            info!(
                on,
                "no system changes: would switch the notification's activator"
            );
            return;
        }
        let Some(journal) = self.journal.as_mut() else {
            warn!("no journal: the notification's activator is left alone");
            return;
        };
        let done = if on {
            match std::env::current_exe() {
                Ok(exe) => {
                    notification::enable(journal, self.store.as_mut(), &exe.display().to_string())
                }
                Err(e) => Err(format!("the program's path is unknown: {e}")),
            }
        } else {
            notification::disable(journal, self.store.as_mut())
        };
        match done {
            Ok(()) => info!(on, "notification activator"),
            Err(why) => error!(on, "notification activator: {why}"),
        }
    }

    /// The work on exit and at the end of the session: the clipboard's delayed formats are
    /// rendered. No Windows setting is restored (while Core is not running, PrtScn
    /// stays as Core set it until the next start, and the startup entry is what starts Core
    /// at the next sign-in). A setting goes back only when the user turns its switch off, or
    /// at uninstall.
    /// `limit` is the session's end's: a clipboard that does not answer holds nothing else up.
    pub(super) fn exit(&mut self, limit: Option<Duration>) {
        if std::mem::replace(&mut self.exited, true) {
            return;
        }
        match limit {
            None => {
                if !snip_output::flush_clipboard() {
                    warn!("exit: the clipboard may lose a pending copy or its PNG");
                }
            }
            Some(limit) => {
                if !snip_output::flush_clipboard_within(limit) {
                    warn!("session end: the clipboard may lose its PNG");
                }
            }
        }
    }
}
