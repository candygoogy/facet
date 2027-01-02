//! Bringing the editor to the front.

use super::*;

/// Posted by the foreground helper thread once an off-thread game foreground switch finishes.
pub(super) const WM_EDITOR_FOREGROUND_DONE: u32 = WM_APP + 0x55;
/// Maximum helper attempts to take foreground over a full-screen game.
const EDITOR_FOREGROUND_RETRIES: u8 = 4;

/// Keep the full-screen verdict tied to its window across show and restore.
/// After a verified game, a null sample or another app rules out an inline take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditorForegroundDecision {
    /// `ShowWindow` already made the editor the foreground window.
    AlreadyInFront { over_game: bool },
    /// Foreground switched away from the verified pre-show game (or became uncertain): skip
    /// takeover completely so focus is never stolen from a foreign app.
    Skip,
    /// A verified full-screen game owns foreground: acquire foreground on the helper thread
    /// targeting this exact verified game HWND.
    HelperThread { game_hwnd: isize },
    /// Normal desktop window (no full-screen game before or after): synchronous takeover is
    /// safe.
    Sync,
}

pub(super) fn decide_editor_foreground(
    editor_hwnd: isize,
    fs_before: Option<isize>,
    after_fg: isize,
    fs_after: impl FnOnce() -> Option<isize>,
    live_fg: impl FnOnce() -> isize,
) -> EditorForegroundDecision {
    use EditorForegroundDecision::*;
    let valid = |&h: &isize| h != 0 && h != editor_hwnd;
    let before = fs_before.filter(valid);
    if after_fg == editor_hwnd {
        return AlreadyInFront {
            over_game: before.is_some(),
        };
    }
    let Some(game_hwnd) = before.or_else(|| fs_after().filter(valid)) else {
        return Sync;
    };
    // A null read may precede a newly detected game. Never substitute a
    // different HWND for a game already identified before ShowWindow.
    if after_fg == game_hwnd || (before.is_none() && after_fg == 0 && live_fg() == game_hwnd) {
        HelperThread { game_hwnd }
    } else {
        Skip
    }
}

/// An in-flight foreground switch queued on the helper thread for an editor opening over a
/// full-screen game.
pub(super) struct EditorForegroundPending {
    generation: usize,
    expected_foreground: isize,
    before: String,
    since: Instant,
    attempts: u8,
    reply: ForegroundReplySlot,
}

/// Win32 foreground/visibility/clip operations used by [`Editor::open_with`],
/// [`Editor::ask_close`], and [`State::on_foreground_done`]. Tests replace these hooks to
/// exercise the real callers without touching the live desktop.
#[derive(Clone, Copy)]
pub(super) struct EditorForegroundHooks {
    pub(super) full_screen_app: fn() -> Option<isize>,
    pub(super) foreground: fn() -> isize,
    pub(super) show_window: fn(HWND, SHOW_WINDOW_CMD),
    pub(super) is_iconic: fn(HWND) -> bool,
    pub(super) is_visible: fn(HWND) -> bool,
    pub(super) set_foreground: fn(HWND) -> bool,
    pub(super) set_focus: fn(HWND),
    pub(super) free_clip: fn(),
    pub(super) bring_shown: fn(isize) -> snip_win::front::Shown,
    pub(super) raise_shown: fn(isize) -> snip_win::front::Raise,
    pub(super) take_foreground_on_helper: fn(ForegroundRequest) -> bool,
    pub(super) describe_window: fn(isize) -> String,
}

impl EditorForegroundHooks {
    // ShowWindow can synchronously send DPI changes. Borrow the new editor
    // only if a game actually needs a queued switch.
    pub(super) fn after_show(
        self,
        hwnd: HWND,
        fs_before: Option<isize>,
        repeat: Option<&'static str>,
        queue: impl FnOnce(isize, String) -> bool,
    ) {
        let after = (self.foreground)();
        let action = repeat.unwrap_or("show");
        match decide_editor_foreground(
            hwnd.0 as isize,
            fs_before,
            after,
            self.full_screen_app,
            self.foreground,
        ) {
            EditorForegroundDecision::Skip => {
                info!(
                    "editor: foreground switched away from full-screen game during {action}; skipping takeover"
                );
            }
            EditorForegroundDecision::AlreadyInFront { .. } if repeat.is_some() => {}
            EditorForegroundDecision::AlreadyInFront { over_game } => {
                if over_game && (self.foreground)() == hwnd.0 as isize {
                    (self.free_clip)();
                }
                let before = (self.describe_window)(after);
                info!(before, "editor: in front");
            }
            EditorForegroundDecision::HelperThread { game_hwnd } => {
                let before = (self.describe_window)(game_hwnd);
                if !queue(game_hwnd, before.clone()) {
                    if repeat.is_some() {
                        warn!(
                            before,
                            "editor: {action} could not queue foreground switch on helper"
                        );
                    } else {
                        warn!(
                            before,
                            "editor: could not queue foreground switch on helper"
                        );
                    }
                } else if repeat.is_none() {
                    info!(before, "editor: foreground queued on helper");
                }
            }
            EditorForegroundDecision::Sync if repeat.is_some() => {
                let _ = (self.set_foreground)(hwnd);
            }
            // Windows can refuse activation after a notification click.
            // Raise a covered new window now so its entrance plays in front.
            // Nothing will raise it again after the entrance.
            EditorForegroundDecision::Sync => {
                let shown = (self.bring_shown)(hwnd.0 as isize);
                let (front, before) = (shown.front, shown.before);
                if front.ours {
                    info!(?front, before, "editor: in front");
                } else {
                    warn!(?front, before, "editor: shown but not in front");
                }
                match shown.raise {
                    Some(r) if r.raised && r.covered_after.is_empty() => info!(
                        covered_before = ?r.covered_before,
                        "editor: the show left it behind; raised to the top at once"
                    ),
                    Some(r) => warn!(
                        raised = r.raised,
                        covered_before = ?r.covered_before,
                        covered_after = ?r.covered_after,
                        "editor: the show left it behind and the raise did not put it on top"
                    ),
                    None => {}
                }
            }
        }
    }
}

impl Default for EditorForegroundHooks {
    fn default() -> Self {
        Self {
            full_screen_app: snip_win::full_screen_app_hwnd,
            // SAFETY: plain Win32 query.
            foreground: || unsafe { GetForegroundWindow() }.0 as isize,
            show_window: |hwnd, cmd| {
                // SAFETY: our own editor window on this thread.
                let _ = unsafe { ShowWindow(hwnd, cmd) };
            },
            // SAFETY: plain Win32 query on our own window.
            is_iconic: |hwnd| unsafe { IsIconic(hwnd) }.as_bool(),
            // SAFETY: plain Win32 query on our own window.
            is_visible: |hwnd| unsafe { IsWindowVisible(hwnd) }.as_bool(),
            // SAFETY: our own window on this thread.
            set_foreground: |hwnd| unsafe { SetForegroundWindow(hwnd) }.as_bool(),
            set_focus: |hwnd| {
                // SAFETY: our own foreground window on this thread.
                let _ = unsafe { SetFocus(Some(hwnd)) };
            },
            free_clip: || {
                // SAFETY: releases any active cursor clip once foreground ownership is confirmed.
                let _ = unsafe { ClipCursor(None) };
            },
            bring_shown: snip_win::front::bring_shown,
            raise_shown: snip_win::front::raise_shown,
            take_foreground_on_helper,
            describe_window: snip_win::front::describe_window,
        }
    }
}

impl State {
    /// Cancels any queued or retrying helper-thread foreground request for this window.
    pub(super) fn cancel_foreground_helper(&mut self) {
        self.foreground_gate.cancel();
        self.foreground_pending = None;
    }

    /// Initial requests and retries each need a fresh token and generation.
    fn submit_foreground_request(
        &mut self,
        expected_foreground: isize,
    ) -> Option<(usize, ForegroundReplySlot)> {
        self.foreground_gen = self.foreground_gen.wrapping_add(1).max(1);
        let generation = self.foreground_gen;
        let token = self.foreground_gate.next_token();
        let reply = ForegroundReplySlot::new();
        let req = ForegroundRequest {
            hwnd: self.hwnd.0 as isize,
            msg: WM_EDITOR_FOREGROUND_DONE,
            wparam: generation,
            expected_foreground,
            token,
            reply: reply.clone(),
            restore_revoke: None,
            over_game: true,
        };
        if !(self.fg_hooks.take_foreground_on_helper)(req) {
            self.foreground_gate.cancel();
            return None;
        }
        Some((generation, reply))
    }

    /// Queues an off-thread foreground acquisition over `expected_foreground` so the UI
    /// thread never attaches to a full-screen game's input queue.
    pub(super) fn queue_foreground_on_helper(
        &mut self,
        expected_foreground: isize,
        before: String,
    ) -> bool {
        let Some((generation, reply)) = self.submit_foreground_request(expected_foreground) else {
            self.foreground_pending = None;
            return false;
        };
        self.foreground_pending = Some(EditorForegroundPending {
            generation,
            expected_foreground,
            before,
            since: Instant::now(),
            attempts: 1,
            reply,
        });
        true
    }

    /// Finishes an off-thread foreground acquisition once the helper posts
    /// [`WM_EDITOR_FOREGROUND_DONE`]. Raises the editor above the game and releases any
    /// game cursor clip only once foreground ownership is confirmed.
    pub(super) fn on_foreground_done(&mut self, generation: usize, set: bool) {
        if self.closed {
            self.foreground_pending = None;
            return;
        }
        // Match the generation BEFORE removing `foreground_pending` so a stale reply from an
        // earlier request never discards a newer acquisition (e.g. from `ask_close`).
        let Some(p) = self
            .foreground_pending
            .take_if(|p| p.generation == generation)
        else {
            return;
        };
        // Inspect every HWND observed by the worker during backoff/attach/settle;
        // any foreign observation aborts takeover even if the game returned before dispatch.
        let worker_reply = p.reply.take();
        if let Some(reply) = worker_reply
            && reply.observed.iter().any(|&worker_fg| {
                worker_fg != 0
                    && worker_fg != self.hwnd.0 as isize
                    && worker_fg != p.expected_foreground
            })
        {
            info!(
                observations = reply.observed.len(),
                attempts = p.attempts,
                "editor: foreground worker observed foreign switch; aborting takeover"
            );
            return;
        }
        let (visible, current) = (
            (self.fg_hooks.is_visible)(self.hwnd),
            (self.fg_hooks.foreground)(),
        );
        if !visible {
            return;
        }
        let waited_ms = p.since.elapsed().as_secs_f64() * 1000.0;
        if current == self.hwnd.0 as isize {
            let r = (self.fg_hooks.raise_shown)(self.hwnd.0 as isize);
            if (self.fg_hooks.foreground)() == self.hwnd.0 as isize {
                (self.fg_hooks.set_focus)(self.hwnd);
                (self.fg_hooks.free_clip)();
                info!(
                    waited_ms,
                    attempts = p.attempts,
                    set,
                    before = p.before,
                    raised = r.raised,
                    covered_before = ?r.covered_before,
                    covered_after = ?r.covered_after,
                    "editor: in front (helper)"
                );
            } else {
                warn!(
                    waited_ms,
                    attempts = p.attempts,
                    set,
                    before = p.before,
                    raised = r.raised,
                    "editor: foreground left during raise_shown; keeping clip and focus untouched"
                );
            }
            return;
        }
        if p.attempts < EDITOR_FOREGROUND_RETRIES
            && p.expected_foreground != 0
            && current == p.expected_foreground
            && let Some((generation, reply)) = self.submit_foreground_request(p.expected_foreground)
        {
            self.foreground_pending = Some(EditorForegroundPending {
                generation,
                reply,
                attempts: p.attempts + 1,
                ..p
            });
            return;
        }
        warn!(
            waited_ms,
            attempts = p.attempts,
            set,
            before = p.before,
            "editor: shown but not in front (helper)"
        );
    }
}
