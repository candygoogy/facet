//! Windows locking, signing out and shutting down.

use super::*;

/// WM_QUERYENDSESSION's flag for an end Windows forces (`ENDSESSION_CRITICAL`): nothing can
/// stop it.
pub(super) const ENDSESSION_CRITICAL: isize = 0x4000_0000;

/// Core's answer when Windows asks whether the session may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EndAnswer {
    /// It may end.
    Allow,
    /// Not now: editors have unsaved edits. Each is asked; `set_reason` when the block's
    /// reason (`ShutdownBlockReasonCreate`) is not set yet.
    Block { set_reason: bool },
}

/// The hidden window's session block and any consent to retry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct EndBlock {
    reason_set: bool,
    /// The question follows a veto. Allow one prompt retry for those
    /// same pictures, without giving up their recovery copies.
    pub(super) retry_until: Option<Instant>,
    /// Stamp of the unsaved work covered by `retry_until`.
    pub(super) retry_stamp: u64,
}

impl EndBlock {
    pub(super) fn allow_retry(&mut self, now: Instant, stamp: u64) {
        self.retry_until = Some(now + Duration::from_secs(30));
        self.retry_stamp = stamp;
    }

    pub(super) fn cancel_retry() {
        let mut block = END_BLOCK.get();
        block.retry_until = None;
        END_BLOCK.set(block);
    }

    // A modal loop can admit another query before serve_editors counts
    // a fast editor save's queued reply or a newly failed picture.
    pub(super) fn protect_until_refresh() {
        Self::cancel_retry();
        UNSAVED_EDITORS.set(UNSAVED_EDITORS.get().max(1));
    }

    /// Read in handoff order. A worker acquires the reply count before
    /// releasing its write. A queued answer must be processed even if the
    /// user previously agreed to end the session with a stalled write.
    pub(super) fn query(&mut self, unsaved: usize, lparam: isize) -> EndAnswer {
        if lparam & ENDSESSION_CRITICAL != 0 {
            return EndAnswer::Allow;
        }
        let allowed = self
            .retry_until
            .take()
            .is_some_and(|until| Instant::now() < until);
        let writing = SAVES.with(|s| s.busy());
        if (allowed || unsaved == 0 && !writing) && !SAVE_REPLIES.with(|s| s.busy()) {
            return EndAnswer::Allow;
        }
        let set_reason = !self.reason_set;
        self.reason_set = true;
        EndAnswer::Block { set_reason }
    }

    /// Whether to withdraw the reason after processing the latest replies.
    pub(super) fn settle(&mut self, unsaved: usize) -> bool {
        let destroy = self.reason_set
            && (self.retry_until.is_some()
                || unsaved == 0 && !SAVES.with(|s| s.busy()) && !SAVE_REPLIES.with(|s| s.busy()));
        if destroy {
            self.reason_set = false;
        }
        destroy
    }
}

impl App {
    /// Asks Windows for the lock and unlock notices. While it refuses (its session service
    /// may start after Facet does at a sign-in), [`SESSION_TIMER`] asks again, less and less
    /// often. Whether the session is locked is asked each time, and counts at once: after
    /// registering, so a lock between the two comes as a notice.
    pub(super) fn watch_the_session(&mut self) {
        self.kill_timer(SESSION_TIMER);
        let came = self.session_notices_come;
        if !came {
            match (self.session_notices)(self.hwnd) {
                Ok(()) => self.session_notices_come = true,
                Err(e) => {
                    warn!("session notices: cannot register ({e}); asked again later");
                    self.session_refused = self.session_refused.saturating_add(1);
                    let wait = snip_win::session_notice_retry(self.session_refused);
                    if !self.set_timer(SESSION_TIMER, wait) {
                        warn!("session notices: cannot set the timer to ask again");
                    }
                }
            }
        }
        // They come from now on: an unlock before had none.
        self.ask_whether_locked(!came && self.session_notices_come);
    }

    /// Asks Windows whether the session is locked. A lock no notice told of yet does what
    /// its notice does. A known lock stays while Windows does not say, unless `forget`.
    pub(super) fn ask_whether_locked(&mut self, forget: bool) {
        let Some(locked) = (self.session_locked)() else {
            if forget || self.locked != Some(true) {
                self.set_locked(None);
            }
            return;
        };
        if let Some(gate) = self.notifier.as_ref().and_then(|n| n.gate()) {
            gate.heard(locked);
        }
        if locked && self.locked != Some(true) {
            self.mailbox
                .send(Event::CloseOverlay(CloseReason::SessionLocked));
            self.mailbox
                .send(Event::StopRecording(CloseReason::SessionLocked.describe()));
        }
        self.set_locked(locked);
    }

    /// The session is locked, or not, or nobody knows any more: once it is not known to be
    /// locked, what came meanwhile shows, once.
    pub(super) fn set_locked(&mut self, locked: impl Into<Option<bool>>) {
        let locked = locked.into();
        let before = std::mem::replace(&mut self.locked, locked);
        if before == locked {
            return;
        }
        info!(?locked, "session");
        if locked == Some(true) {
            self.waiting.interrupt_warning();
        }
        if locked == Some(true) && self.waiting.recovery.card_open() {
            self.preview = Preview::rest(self.take_preview());
        }
        if before != Some(true) {
            return;
        }
        self.waiting.retry_delivery();
        self.schedule_device_retry();
        if let Some((id, clip, auto_save)) = self.held.clip.take() {
            self.show_clip_notice(id, clip, auto_save);
        }
        if let Some((area, says)) = self.held.toast.take() {
            self.show_toast(area, says);
        }
        if self.held.settings_not_saved
            || self.waiting.card
            || !self.waiting.recovery.pending.is_empty()
        {
            self.show_waiting();
        }
    }
}

/// Why an open overlay closes on the hidden window's message `msg` with `wparam`: the user
/// left ([`snip_win::away_reason`]; `display` is the session display's state a
/// `PBT_POWERSETTINGCHANGE` carries), or the display changes. `None` for every other notice,
/// unlock and resume included.
pub(super) fn windows_close_reason(
    msg: u32,
    wparam: usize,
    display: Option<u32>,
) -> Option<CloseReason> {
    if msg == WM_DISPLAYCHANGE {
        return Some(CloseReason::DisplayChanged);
    }
    snip_win::away_reason(msg, wparam, display).map(|away| match away {
        snip_win::Away::Locked => CloseReason::SessionLocked,
        snip_win::Away::Disconnected => CloseReason::SessionDisconnected,
        snip_win::Away::Suspending => CloseReason::Suspending,
        snip_win::Away::DisplayOff => CloseReason::DisplayOff,
    })
}

/// The longest the session's end waits for the settings file's writer; a write takes
/// milliseconds.
const SESSION_END_SETTINGS_WAIT: Duration = Duration::from_millis(500);

/// The session ends (WM_ENDSESSION) and Windows may end the process once the message
/// returns: Core's choices still on their way to the settings file are written first,
/// waiting at most [`SESSION_END_SETTINGS_WAIT`]. Whether nothing was left unwritten.
pub(super) fn flush_settings_for_session_end() -> bool {
    SETTINGS_FLUSH.with(|cell| {
        let Ok(slot) = cell.try_borrow() else {
            return false;
        };
        let all = slot
            .as_ref()
            .is_none_or(|f| f.flush_within(SESSION_END_SETTINGS_WAIT));
        if !all {
            warn!("session end: a setting may not be written in time");
        }
        all
    })
}

/// How long everything done at the session's end may take together. Windows gives a program
/// five seconds to answer WM_ENDSESSION.
pub(super) const SESSION_END_LIMIT: Duration = Duration::from_secs(4);
/// The clipboard's part of it at most, so that a save always has some of the time left.
pub(super) const SESSION_END_CLIPBOARD_WAIT: Duration = Duration::from_secs(2);

/// The session ends (WM_ENDSESSION): waits for the pictures still being saved, at most
/// `limit`. Whether all were.
pub(crate) fn finish_saves_for_session_end(limit: Duration) -> bool {
    let left = SAVES.with(|saves| saves.wait(limit));
    if left > 0 {
        warn!(left, "session end: a picture may not be saved in time");
    }
    left == 0
}

/// Waits for the Open with change under way, at most `limit`. Whether it is done: one cut
/// short is made good at the next start, which applies the saved choice again.
pub(crate) fn finish_open_with(limit: Duration) -> bool {
    let done = OPEN_WITH.with(|work| work.wait(limit)) == 0;
    if !done {
        warn!("Open with: the change is left to the next start");
    }
    done
}
