//! Closing the overlay: the end of a session, the windows hidden or faded out, and the
//! fade's timer.

use std::time::{Duration, Instant};

use snip_geometry::{Rect, Region};
use snip_render::{CubicCurve, snipping_dim, snipping_dim_curve};
use snip_win::WinError;

use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, SET_WINDOW_POS_FLAGS, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
    SWP_NOZORDER, SWP_SHOWWINDOW, SetTimer, ShowWindow,
};

use super::logging::{log_fade, log_highlight};
use super::zones::PANEL_TIMER;
use super::{
    Cancel, Closing, CommitToken, DIM_TIME, EXIT_TIME, EXTRACT_TIMER, Exit, FADE_TIMER, Go,
    HINT_TIMER, LOUPE_TIMER, Overlay, OverlayResult, SHELL_TIMER, Session, SessionMode, Stage,
    State, TOOLTIP_TIMER, Taker, WATCH_TIMER,
};
use crate::frame_pacing::FadeFrames;

/// Only shell dismissal can use the focus window. All other session timers,
/// including a pending panel read, are armed on the first window.
fn session_input_timers(first: bool, tip_armed: bool) -> impl Iterator<Item = usize> {
    let timers: &[usize] = if first {
        &[
            WATCH_TIMER,
            TOOLTIP_TIMER,
            HINT_TIMER,
            EXTRACT_TIMER,
            LOUPE_TIMER,
            PANEL_TIMER,
            SHELL_TIMER,
        ]
    } else {
        &[SHELL_TIMER]
    };
    timers
        .iter()
        .copied()
        .filter(move |&timer| timer != TOOLTIP_TIMER || tip_armed)
}

/// How long after a fade's curve ends its layers change or the windows hide: the
/// compositor's frame at the end, with room.
const FADE_MARGIN: Duration = Duration::from_millis(20);

/// The longest the overlay holds its dim while waiting for `facet-video.exe` to paint and
/// report its countdown border/bar during the recording hand-off (covers the 220 ms pill
/// morph plus IPC slack).
const RECORD_HANDOFF_MAX: Duration = Duration::from_millis(320);
/// Milliseconds `facet-video.exe` waits before cross-fading its pre-warmed record bar into
/// place during the 220 ms pill morph (~15 ms IPC + 195 ms delay = ~210 ms, landing right as
/// the morph settles and finishing its 36 ms fade right as `end_hold` clears the overlay pill).
const RECORD_BAR_REVEAL_DELAY_MS: u32 = snip_geometry::design::motion::RECORD_REVEAL_MS;

/// How the hand-back makes a fading window a pixel shorter, and the hide makes it whole
/// again: the size only, nothing else changes.
const RESIZE_FLAGS: SET_WINDOW_POS_FLAGS =
    SET_WINDOW_POS_FLAGS(SWP_NOMOVE.0 | SWP_NOZORDER.0 | SWP_NOACTIVATE.0 | SWP_NOOWNERZORDER.0);

/// `monitor` without its bottom row of pixels: a window of that size no longer covers its
/// monitor, so Windows stops taking it for a full-screen program (`QUNS_BUSY`).
pub(super) fn short_of(monitor: Rect) -> Rect {
    Rect {
        bottom: (monitor.bottom - 1).max(monitor.top + 1),
        ..monitor
    }
}

/// `monitor`'s bottom row of pixels: where the edge strip goes ([`short_of`] leaves it).
pub(super) fn strip_of(monitor: Rect) -> Rect {
    Rect {
        top: short_of(monitor).bottom,
        ..monitor
    }
}

/// How the edge strip is shown: topmost (above the overlay's window, shown last), never
/// activated.
const STRIP_SHOW_FLAGS: SET_WINDOW_POS_FLAGS =
    SET_WINDOW_POS_FLAGS(SWP_SHOWWINDOW.0 | SWP_NOACTIVATE.0 | SWP_NOOWNERZORDER.0);

/// The longest the clearing of the marks at the exit's end waits for the graphics card
/// ([`State::clear_marks`]).
const CLEAR_WAIT: Duration = Duration::from_millis(4);

/// Waits up to [`CLEAR_WAIT`] for the graphics card to finish `clear_marks()`'s transparent
/// frame. Injected on [`State::clear_wait`] so tests do not depend on live GPU timing.
pub(super) fn clear_wait_gpu(target: &mut snip_render::Target) -> bool {
    target.wait_for_gpu(CLEAR_WAIT)
}

/// Calls `DwmFlush` after `clear_marks()` presents a transparent frame. Injected on
/// [`State::dwm_flush`] so tests can deterministically exercise success and failure.
pub(super) fn dwm_flush_win32() -> bool {
    // SAFETY: plain call. On failure a window may only keep its last frame, which the
    // next show holds back anyway.
    unsafe { DwmFlush() }.is_ok()
}

impl Overlay {
    /// Finish the copy's exit on the same turn, whether the first poll had pixels or not.
    /// True if this call took the pending exit.
    pub(crate) fn finish_copy_exit(&mut self) -> bool {
        let mut state = self.state.borrow_mut();
        if let Some(exit) = &mut state.exit
            && std::mem::take(&mut exit.session.copy_exit_pending)
        {
            state.stop_session_input();
            if state.paint_exit().is_err() {
                state.end_exit(false);
            }
            return true;
        }
        false
    }

    /// The result of a confirm whose fade keeps the foreground is delivered (on the
    /// clipboard, or a pin shown): the fading windows go non-activating and a helper
    /// thread gives the foreground back to the program the overlay opened over
    /// ([`super::hand_back`]), while the fade plays. Nothing when no such fade runs or it
    /// was done already.
    pub fn hand_back_now(&mut self) {
        self.state.borrow_mut().hand_back_now();
    }

    /// The attempt that owns the current fade, even if a later shortcut
    /// failed before it could replace the overlay.
    pub(crate) fn fading_attempt(&self) -> Option<u64> {
        self.state
            .borrow()
            .exit
            .as_ref()
            .map(|exit| exit.session.zone_log.attempt)
    }
}

impl State {
    /// Closes the overlay with a non-`Cancelled` `result`, requiring a [`CommitToken`]
    /// minted by the foreground guard.
    pub(super) fn finish_result(&mut self, result: OverlayResult, token: CommitToken) {
        self.close_with_result(result, Closing::User, token);
    }

    /// Closes the overlay as cancelled by the user (Esc, Close, Discard, Alt+F4).
    pub(super) fn finish_cancelled(&mut self) {
        self.close_cancelled(Closing::User);
    }

    /// Closes the overlay as `OverlayResult::Cancelled`, never committing a capture or
    /// recording.
    pub(super) fn close_cancelled(&mut self, how: Closing) {
        let Some(s) = &self.session else { return };
        let fade = !s.windows_hidden
            && fades_out(
                how,
                &OverlayResult::Cancelled,
                s.animations,
                self.record_fades,
            );
        let Some(mut session) = self.end_session(Some(&OverlayResult::Cancelled)) else {
            return;
        };
        if let Some(frozen) = session.frozen.take() {
            self.commit_cancelled(frozen);
        }
        log_highlight(&session, self);
        if fade {
            self.start_exit(session, None, None, false, false, None, false, true, true);
        } else {
            self.hide(session);
        }
    }

    /// Closes the overlay with a non-`Cancelled` `result` backed by a guard-minted
    /// [`CommitToken`], then fades out or hides the windows as [`fades_out`] decides.
    pub(super) fn close_with_result(
        &mut self,
        result: OverlayResult,
        how: Closing,
        token: CommitToken,
    ) {
        debug_assert!(
            !matches!(result, OverlayResult::Cancelled),
            "close_with_result is only for non-Cancelled results; use close_cancelled"
        );
        let Some(s) = &mut self.session else { return };
        let fade = !s.windows_hidden && fades_out(how, &result, s.animations, self.record_fades);
        // A window can be chosen and copied before the next paint.
        s.sync_screenshot_pointer();
        // Submit before releasing the pointer. Only a settled, unmarked picture is final.
        let read = match (&result, &s.frozen) {
            (OverlayResult::Copy(region, None), Some(frozen)) => {
                super::DragRead::start(frozen, region, &mut s.drag_read)
            }
            _ => None,
        };
        s.copy_exit_pending = fade
            && matches!(result, OverlayResult::Copy(Region::Rect(_), None))
            && matches!(&read, Some(Ok(r)) if !r.off_thread());
        let Some(mut session) = self.end_session(Some(&result)) else {
            return;
        };
        if matches!(result, OverlayResult::SaveAs(..)) {
            // Save as opens a modal file dialog immediately; don't push focus back to the
            // previous app right before it.
            session.revoke_restore();
            self.revoke_all_restore();
        }
        let restore_now = !matches!(
            result,
            OverlayResult::Copy(..)
                | OverlayResult::Pin(..)
                | OverlayResult::ColorCopied { .. }
                | OverlayResult::TextCopied { .. }
        );
        // A pin is made before the windows let clicks through: click-through from the
        // confirm hands the pointer to the program under them, which may give it another
        // shape just as the pin's windows show (suspected cause of a pin's rare 9.4 ms more).
        let click_through_now = !matches!(result, OverlayResult::Pin(..));
        if let Some(frozen) = session.frozen.take() {
            self.commit_result(
                result,
                super::CaptureSource {
                    parts: session.captured_parts.take(),
                    frozen,
                    read,
                    attempt: Some(session.zone_log.attempt),
                },
                token,
            );
        }
        log_highlight(&session, self);
        if fade {
            self.start_exit(
                session,
                None,
                None,
                false,
                false,
                None,
                false,
                restore_now,
                click_through_now,
            );
        } else {
            self.hide(session);
        }
    }

    /// Closes the overlay immediately into an instant recording (no hold, no dim fade) so
    /// the overlay's dim never appears in frame 1 when countdown is overridden to off.
    pub(super) fn finish_instant_record(&mut self, result: OverlayResult, token: CommitToken) {
        self.record_bar_reveal_delay_ms = 0;
        let Some(mut session) = self.end_session(Some(&result)) else {
            return;
        };
        if let Some(frozen) = session.frozen.take() {
            self.commit_result(result, frozen.into(), token);
        }
        log_highlight(&session, self);
        self.hide(session);
    }

    /// The Text extractor closed with `result` before its glow had shown long enough: the
    /// result goes to the caller at once (the text to the clipboard), the bars go, and the
    /// glow keeps turning until `until`; then the windows fade out (or hide, without
    /// Windows' "Animation effects") as [`State::close_with_result`] has them ([`State::end_hold`]).
    pub(super) fn finish_held(
        &mut self,
        result: OverlayResult,
        until: Instant,
        token: CommitToken,
    ) {
        if until <= Instant::now() {
            self.finish_result(result, token);
            return;
        }
        let Some(mut session) = self.end_session(Some(&result)) else {
            return;
        };
        if let Some(frozen) = session.frozen.take() {
            self.commit_result(result, frozen.into(), token);
        }
        log_highlight(&session, self);
        self.start_exit(
            session,
            Some(until),
            None,
            false,
            true,
            None,
            false,
            false,
            true,
        );
    }

    /// Closes the overlay into a recording: when counting down with animations enabled, holds
    /// the dim while:
    /// - with a standing overlay toolbar (`morph_target` `Some` — either combined capture
    ///   mode's mark-up toolbar or standard mode's Start bar), morphing that toolbar's acrylic
    ///   pill smoothly into the counting record bar over [`snip_render::RECORD_MORPH_MS`]
    ///   (220 ms) while retracting/fading the selection frame over
    ///   [`snip_render::MARKS_EXIT_MS`] (167 ms), and delaying `facet-video.exe`'s settled
    ///   record bar by [`RECORD_BAR_REVEAL_DELAY_MS`] so it lands pixel-for-pixel;
    /// - otherwise (instant-record selection without a standing toolbar), retracting/fading
    ///   the selection frame into the arriving accent border while fading out the capture bar.
    ///
    /// Without a countdown or animations, hides immediately as [`State::finish_result`].
    pub(super) fn finish_record_handoff(
        &mut self,
        result: OverlayResult,
        morph_target: Option<(snip_render::Bar, snip_render::RecordBarState)>,
        token: CommitToken,
    ) {
        let should_hold = self.session.as_ref().is_some_and(|s| {
            self.record_fades
                && s.animations
                && !self.record_quiet_game
                && self.record_countdown_override != Some(false)
        });
        if !should_hold {
            if self.record_countdown_override == Some(false) {
                self.finish_instant_record(result, token);
            } else {
                self.record_bar_reveal_delay_ms = 0;
                self.finish_result(result, token);
            }
            return;
        }
        let Some(mut session) = self.end_session(Some(&result)) else {
            self.record_bar_reveal_delay_ms = 0;
            return;
        };
        if let Some(frozen) = session.frozen.take() {
            self.commit_result(result, frozen.into(), token);
        }
        log_highlight(&session, self);
        let now = Instant::now();
        let show_capture_bar = !super::misclick::bar_away(&session);
        let morph = if let Some(from) = session.markup.shown_toolbar()
            && let Some((to, state)) = morph_target
        {
            Some(super::RecordMorphExit {
                from: std::sync::Arc::new(from.clone()),
                to: std::sync::Arc::new(to),
                state,
                since: now,
            })
        } else {
            None
        };
        let min_duration = if morph.is_some() {
            self.record_bar_reveal_delay_ms = RECORD_BAR_REVEAL_DELAY_MS;
            Duration::from_millis(snip_render::RECORD_MORPH_MS)
        } else {
            self.record_bar_reveal_delay_ms = 0;
            Duration::from_millis(snip_render::MARKS_EXIT_MS)
        };
        self.start_exit(
            session,
            Some(now + RECORD_HANDOFF_MAX),
            Some(now + min_duration),
            true,
            show_capture_bar,
            morph,
            true,
            true,
            true,
        );
    }

    /// Releases an active recording hand-off hold once `facet-video.exe` has painted its
    /// border and countdown, letting any leaving toolbar finish its
    /// [`snip_render::QUICK_LEAVE`] glide first so nothing pops mid-flight.
    pub(super) fn release_record_hold(&mut self) {
        let Some(exit) = &mut self.exit else {
            return;
        };
        if !exit.record_handoff || exit.held.is_none() {
            return;
        }
        let now = Instant::now();
        match exit.min_hold {
            Some(min) if now < min => {
                exit.held = Some(min);
                self.fade_end = None;
                self.extend_fade(min);
            }
            _ => {
                self.end_hold();
            }
        }
    }

    /// Aborts an active recording hand-off hold immediately when recording fails to start,
    /// skipping `min_hold` so a failing recording does not finish morphing into a fake
    /// counting Record bar.
    pub(super) fn cancel_record_hold(&mut self) {
        let Some(exit) = &mut self.exit else {
            return;
        };
        if !exit.record_handoff || exit.held.is_none() {
            return;
        }
        exit.min_hold = None;
        exit.record_morph = None;
        self.end_hold();
    }

    /// The Text extractor's glow has been held long enough after the overlay closed
    /// ([`State::finish_held`]): the fade starts from where the dim is, the glow fading out
    /// with it. True when there was a hold.
    pub(super) fn end_hold(&mut self) -> bool {
        let Some(exit) = &mut self.exit else {
            return false;
        };
        if exit.held.take().is_none() {
            return false;
        }
        if !exit.session.animations {
            self.end_exit(true);
            return true;
        }
        let now = Instant::now();
        exit.from = super::session_dim_opacity(&exit.session, now);
        self.stop_fade_timer();
        if !self.extend_fade(now + EXIT_TIME) {
            return true;
        }
        for w in &mut self.windows {
            w.stale = true;
            w.fade = None;
        }
        if self.paint_exit().is_err() {
            self.end_exit(false);
        }
        true
    }

    /// Ends the session, if any, and hides the windows at once, with no result.
    pub(super) fn close(&mut self) {
        if let Some(session) = self.end_session(None) {
            log_highlight(&session, self);
            self.hide(session);
        }
        self.end_exit(false);
    }

    /// Ends the session, if any: its choices are remembered, the watch stops, input is no
    /// longer handled. The windows still show it.
    fn end_session(&mut self, result: Option<&OverlayResult>) -> Option<Session> {
        let mut session = self.session.take()?;
        for w in &self.windows {
            crate::ime::leave(w.hwnd);
        }
        self.cancel_foreground_helper(false);
        self.last_hidden_scan_clear = session.hidden_scan_clear;
        let now = Instant::now();
        let log = &mut session.zone_log;
        log.finish(now, result);
        let trigger = log.trigger.unwrap_or(now);
        log.list = if let Some(window) = &log.window {
            Some(window.report(trigger, now))
        } else {
            self.zone_source
                .as_ref()
                .and_then(|src| src.report(trigger, now))
        };
        session.captured_parts = result.and_then(|out| self.capture_parts(&session, out));
        self.end_zones(&mut session);
        // The wheel goes back to the program in front at once, not after the fade.
        session.wheel_sink = None;
        // Restore client-area animations at once instead of holding them across the exit fade.
        session.shell_anim = None;
        self.release_slow();
        self.hover_watch = None;
        self.clear_all_latches();
        // Its words go with it; a result still to come is dropped.
        self.text.cancel();
        // The Text extractor's rectangle is not a choice the next capture starts with, nor
        // the Record side's mode (Freeform there becomes Rectangle): the Snip side keeps its
        // own. Never report a previous session's choices again: settings may have
        // changed since it closed.
        self.last_choices = None;
        match &session.mode {
            SessionMode::Snip { quick_markup, .. } => {
                self.last_choices = Some((session.bar.mode, *quick_markup));
            }
            SessionMode::Record { .. } => {}
            SessionMode::Extractor {
                return_to_snip: None,
                ..
            } => {}
            SessionMode::Extractor {
                return_to_snip: Some(ret),
                ..
            } => {
                self.last_choices = Some((ret.capture_bar.mode, ret.quick_markup));
            }
            SessionMode::Picker {
                picker,
                quick_markup,
                ..
            } => {
                // Opened by its own key, its unseen capture bar was nobody's choice.
                if picker.can_return {
                    self.last_choices = Some((picker.capture_bar.mode, *quick_markup));
                }
                self.picker_format = picker.format;
            }
        }
        self.pending_game_pointer = None;
        self.markup_style = *session.markup.tools.style();
        // Closed before the entrance's fade ended: log what there was.
        if let Some(mut p) = session.pacing.take()
            && matches!(session.stage, Stage::Entering { .. })
        {
            if crate::frame_trace::on()
                && let Some(w) = self.windows.get(session.bar_window)
            {
                p.sample_first_sync(|| w.marks.target.swap_sample());
            }
            log_fade("entrance", DIM_TIME, &p, false);
        }
        crate::turn_watch::stop();
        self.stop_fade_timer();
        if !session.copy_exit_pending {
            self.stop_session_input();
        }
        // SAFETY: plain call; releasing a capture we do not hold does nothing.
        unsafe {
            let _ = ReleaseCapture();
        }
        Some(session)
    }

    /// Unregister raw input and stop the session's timers before pumping messages again.
    fn stop_session_input(&mut self) {
        self.raw_input.remove();
        let tip_armed = self.tip_timer_armed.replace(false);
        for (index, w) in self.windows.iter().enumerate() {
            for timer in session_input_timers(index == 0, tip_armed) {
                // SAFETY: our own window. Killing a timer it does not have fails harmlessly.
                let _ = unsafe { KillTimer(Some(w.hwnd), timer) };
            }
        }
        if let Some(clock) = &mut self.lens_clock {
            clock.disarm();
        }
    }

    /// Hides the windows and lets their pictures go; the device's GPU priority and, with
    /// `session` dropped, the process's priorities go back.
    fn hide(&mut self, mut session: Session) {
        self.pending_game_pointer = None;
        let over_game = session.is_game_session();
        if over_game {
            self.poll_worker_observations();
        }
        self.cancel_foreground_helper(false);
        if let Some(before) = session.gpu_priority_before {
            self.renderer.set_gpu_priority(before);
        }
        // A hand-back not done yet would take the foreground from what comes next.
        self.hand_back_due = false;
        super::hand_back::windows_hidden();
        self.stop_fade_timer();
        // On multi-monitor setups, add `WS_EX_NOACTIVATE` to every window before hiding so
        // hiding `windows[0]` never transiently activates `windows[1]`.
        if self.windows.len() > 1 {
            for w in &self.windows {
                super::set_no_activate(w.hwnd, true);
            }
        }
        // The edge strips go first: the dim is out by now (or everything goes at once for a
        // new capture), and the row they cover shows the same picture.
        for w in &mut self.windows {
            if let Some(strip) = w.strip.filter(|_| w.strip_shown) {
                // SAFETY: our own window.
                let _ = unsafe { ShowWindow(strip, SW_HIDE) };
                w.strip_shown = false;
            }
        }
        // Single pre-hide foreground read: used for deciding `fg_index` and, on ordinary
        // desktop sessions, running synchronous restore before hiding. For game sessions,
        // prove `Facet { overlay: true }` BEFORE hiding, hide the overlay windows first, and
        // ONLY THEN re-check live foreground and queue the final hide helper restore (with
        // `allow_none_until`) if foreground did not move to a foreign app or back to the game.
        // That eliminates any race window where a helper worker with `allow_none_until` runs
        // before the post-hide foreign check completes.
        let fg = (self.foreground)();
        let fg_index = self.windows.iter().position(|w| w.hwnd.0 as isize == fg);
        let pre_hide_game_ours = if over_game {
            self.can_queue_hide_game_restore(&mut session, fg)
        } else {
            let _ = self.restore_foreground_if_ours_with(&mut session, true, fg);
            false
        };
        let place = self.place;
        let hide_one = |w: &mut super::Window| {
            // The zone line, selection line, underlay and hint layer show nothing; small
            // virtual surfaces stay warm across captures until `trim_idle` releases them.
            let _ = w.line_hidden();
            let _ = w.selection_line_hidden();
            let _ = w.underlay_hidden();
            let _ = w.hint_hidden();
            let _ = w.stack.show_light_cover(None);
            w.image = None;
            w.backdrop.clear();
            w.stale = false;
            w.marks_waiting = false;
            w.underlay_paced_at = None;
            w.idle_paced_at = None;
            w.fade = None;
            w.forget_frames();
            // The blurs' scratch bitmaps and the ink tessellations go back to the video
            // memory; the next session makes again what it needs.
            w.marks.target.trim();
            w.picture.trim();
            // SAFETY: our own window.
            unsafe {
                let _ = ShowWindow(w.hwnd, SW_HIDE);
            }
            // Reset style bits while hidden so the next focused `show_with()` starts clean.
            super::set_ex_style(w.hwnd, false, false);
            // Made a pixel shorter by the hand-back: whole again while hidden, off the next
            // show's way.
            let b = w.monitor.bounds;
            if w.placed.is_some_and(|p| p != b) && place(w.hwnd, b, RESIZE_FLAGS) {
                w.placed = Some(b);
            }
        };
        for (i, w) in self.windows.iter_mut().enumerate() {
            if Some(i) != fg_index {
                hide_one(w);
            }
        }
        if let Some(i) = fg_index
            && let Some(w) = self.windows.get_mut(i)
        {
            hide_one(w);
        }
        // Final hide check for game sessions: only reached when Facet owned the foreground
        // right before `ShowWindow(SW_HIDE)`. Re-read foreground AFTER hiding:
        // - `Foreign(_)`: permanently revoke restore, NEVER queue a worker job.
        // - `Game(_)`: Windows already restored the game, no helper job needed.
        // - `Unknown` (null `0` caused by hiding our own foreground window) or still
        //   `Facet { overlay: true }`: queue the single final hide restore with bounded
        //   `allow_none_until`.
        if pre_hide_game_ours {
            let after_fg = (self.foreground)();
            self.finish_hide_game_restore(&mut session, after_fg);
        }
        // Left out of captures for a pointer-free picture: they are retired, never set back
        // to `WDA_NONE` (after an excluded window was hidden and set back,
        // other programs' pop-ups stopped opening until Facet ended). Core makes them again
        // when idle ([`Overlay::retired`]); a capture before that opens on them as they are.
        if self.capture_excluded {
            self.retire_noted = true;
            tracing::info!(
                windows = self.windows.len(),
                "overlay: windows left out of captures retired; made again when idle"
            );
        }
    }

    /// Starts the fade of a closed `session`'s windows. The bars and marks go at once: each
    /// window that can take a frame now gets a frame of its marks layer without them before
    /// the caller handles the result, the others at their next frame. Then the compositor
    /// fades the dim out on each, from where it got to, with no more frames.
    ///
    /// With `held`, the Text extractor's glow is held until then first: its bar fades out
    /// over [`snip_render::QUICK_LEAVE`] (at once without "Animation effects") while the
    /// "Text copied" toast comes in, the glow keeps turning, and the fade starts only then
    /// ([`State::end_hold`]).
    #[allow(
        clippy::too_many_arguments,
        reason = "internal exit state initializer grouping hold deadlines and exit animations"
    )]
    fn start_exit(
        &mut self,
        mut session: Session,
        held: Option<Instant>,
        min_hold: Option<Instant>,
        record_handoff: bool,
        leave_bar: bool,
        record_morph: Option<super::RecordMorphExit>,
        fade_marks: bool,
        restore_now: bool,
        click_through_now: bool,
    ) {
        session.pacing = Some(FadeFrames::default());
        // For cancels and recording handoffs (`restore_now`), make every overlay window
        // click-through and non-activating immediately at 0 ms and restore foreground to the
        // window underneath. Screenshot/colour/text copy fades (`!restore_now`) set only
        // `WS_EX_TRANSPARENT` (clicks pass straight through and activate the clicked app
        // natively): nothing more happens before the result is on the clipboard. Then Core
        // calls [`Overlay::hand_back_now`], which gives the foreground back from a helper
        // thread while the fade plays (handed back at confirm, the switch cost the clipboard
        // about 4 ms). A pin's fade (`!click_through_now`) sets nothing yet: click-through, the
        // windows hand the pointer to the program under them just as the pin's windows show
        // (see above); the hand-back, which follows the pin at once, sets both
        // styles.
        if restore_now {
            for w in &self.windows {
                super::set_ex_style(w.hwnd, true, true);
            }
            self.restore_foreground_if_ours(&mut session, false);
        } else {
            if click_through_now {
                for w in &self.windows {
                    super::set_ex_style(w.hwnd, false, true);
                }
            }
            // `shown_over` stays: the hide gives the foreground back if no hand-back did.
            self.hand_back_due = true;
        }
        let now = Instant::now();
        let from = super::session_dim_opacity(&session, now);
        let leaving = (held.is_some() && leave_bar && session.animations)
            .then(|| (std::sync::Arc::new(session.bar.clone()), now));
        let marks_exit = (held.is_some() && fade_marks && session.animations).then_some(now);
        let copy_pending = session.copy_exit_pending;
        self.exit = Some(Exit {
            session,
            from,
            held,
            min_hold,
            record_handoff,
            leaving,
            record_morph,
            marks_exit,
        });
        // A window that never gets its frame does not keep the overlay up.
        self.stop_fade_timer();
        if !self.extend_fade(held.unwrap_or(now + EXIT_TIME)) {
            return;
        }
        for w in &mut self.windows {
            w.stale = true;
            if held.is_none() {
                w.fade = None;
            }
        }
        // A ready small bitmap can go to the clipboard thread while we commit the fade.
        if !copy_pending && self.paint_exit().is_err() {
            self.end_exit(false);
        }
    }

    /// A confirm's [`State::restore_foreground_if_ours`]: when this session took the focus
    /// and the foreground is still on one of the overlay's windows, the helper thread gives
    /// it back to `session.shown_over` ([`super::hand_back`]), checking that again first.
    /// `shown_over` stays: if the helper skipped it (a topmost or minimised window, no
    /// foreground for a moment, no helper) or has not got to it yet, the foreground is
    /// still the overlay's when it hides, and the hide gives it back
    /// ([`State::restore_foreground_if_ours`]); once handed back, it is not ours and the
    /// hide leaves it.
    pub(super) fn hand_back_if_ours(&mut self) {
        let Some((over_game, activation, restore_allowed, target, had_focus)) =
            self.exit.as_ref().map(|e| {
                (
                    e.session.is_game_session(),
                    e.session.activation,
                    e.session.restore_allowed,
                    e.session.shown_over,
                    e.session.had_focus,
                )
            })
        else {
            return;
        };
        if !over_game {
            // Ordinary desktop (20f6f5e): direct ownership check with zero game guard lookups.
            if activation != super::Activation::Focused && !had_focus {
                return;
            }
            let ours: Vec<isize> = self.windows.iter().map(|w| w.hwnd.0 as isize).collect();
            if target == 0 || ours.contains(&target) {
                return;
            }
            if ours.contains(&(self.foreground)()) {
                (self.hand_back)(target, ours, self.session_restore_revoke.clone());
            }
            return;
        }
        if self.verify_game_worker_slots() != super::WorkerSlotsStatus::CleanAndReady {
            return;
        }
        if self.restore_revoked
            || self.session_restore_revoke.is_revoked()
            || !restore_allowed
            || !had_focus
        {
            return;
        }
        let ours: Vec<isize> = self.windows.iter().map(|w| w.hwnd.0 as isize).collect();
        if target == 0 || ours.contains(&target) {
            return;
        }
        let current = (self.foreground)();
        match self.bound_check_with(target, current) {
            super::BoundForeground::Facet { overlay: true, .. } => {
                (self.hand_back)(target, ours, self.session_restore_revoke.clone());
            }
            super::BoundForeground::Foreign(_) => {
                self.revoke_all_restore();
            }
            super::BoundForeground::Game(_)
            | super::BoundForeground::Facet { overlay: false, .. }
            | super::BoundForeground::Unknown => {}
        }
    }

    /// [`Overlay::hand_back_now`].
    fn hand_back_now(&mut self) {
        if !std::mem::take(&mut self.hand_back_due) {
            return;
        }
        if self.exit.is_none() {
            return;
        }
        // A window covering its monitor is a full-screen program to Windows, which holds the
        // notification back (`QUNS_BUSY`): in real use it stayed busy through the whole
        // fade with the foreground handed back (2026-12-11). A pixel shorter, the fading
        // window is not one. The row it uncovers, at the monitor's bottom edge, shows the
        // desktop undimmed for the rest of the fade.
        // The edge strip shows that row as before (the picture, and the dim on the same
        // curve from the same moment): shown first, over the window, the two show the same
        // pixels there, so the order of the two changes on screen does not matter.
        let place = self.place;
        let excluded = self.capture_excluded;
        for w in &mut self.windows {
            super::set_ex_style(w.hwnd, true, true);
            let Some(strip) = w.strip else {
                continue;
            };
            if !matches!(w.stack.mirror_strip(), Ok(true)) {
                continue;
            }
            if excluded {
                snip_win::leave_out_of_captures_unless(strip, false);
            }
            if !place(strip, strip_of(w.monitor.bounds), STRIP_SHOW_FLAGS) {
                continue;
            }
            w.strip_shown = true;
            let short = short_of(w.monitor.bounds);
            if w.placed != Some(short) && place(w.hwnd, short, RESIZE_FLAGS) {
                w.placed = Some(short);
            }
        }
        self.hand_back_if_ours();
    }

    /// Paints the exit's frame on each window whose display can take it now.
    fn paint_exit(&mut self) -> Result<(), WinError> {
        self.paint_windows(
            Taker::Exit,
            |_| true,
            |t, _, taken, _| {
                if taken {
                    Go::Taken
                } else if t.frame_ready() {
                    Go::Ready
                } else {
                    Go::Wait
                }
            },
        )
    }

    /// Ends the fade, if one runs, and hides the windows; `complete` when it ran to its
    /// end. True when there was one.
    pub(super) fn end_exit(&mut self, complete: bool) -> bool {
        if self.exit.is_none() {
            return false;
        }
        self.poll_worker_observations();
        let Some(mut exit) = self.exit.take() else {
            return false;
        };
        if exit.session.copy_exit_pending {
            self.stop_session_input();
        }
        if let Some(p) = exit.session.pacing.take() {
            log_fade("exit", EXIT_TIME, &p, complete);
        }
        if complete {
            self.clear_marks();
        }
        self.hide(exit.session);
        true
    }

    /// At the end of the exit's fade, the marks at 0 on the compositor: each shown window's
    /// marks layer presents a transparent frame, and the compositor takes it before the
    /// windows hide. A hidden window keeps the last frame it showed: without this, the next
    /// overlay's windows would appear with this one's selection and bars in that layer
    /// (which [`super::Window::veiled`] also holds back). Waits for at most one compositor
    /// frame, when nothing else is under way; not when a new capture ends the fade early.
    fn clear_marks(&mut self) {
        let shown_check = self.shown_check;
        let track_clean = (self.unveil_skip)();
        let mut cleared_any: Option<usize> = None;
        let mut cleared = Vec::new();
        for (index, w) in self.windows.iter_mut().enumerate() {
            if w.marks.presented.is_none() || !shown_check(w.hwnd) {
                continue;
            }
            let Ok(mut p) = w.marks.target.begin() else {
                w.marks_clean = false;
                continue;
            };
            p.clear([0, 0, 0, 0]);
            if p.finish().is_err() {
                w.marks_clean = false;
                continue;
            }
            #[cfg(test)]
            let present_result = if self.present_immediate {
                w.marks.target.present_immediate()
            } else {
                w.marks.target.present()
            };
            #[cfg(not(test))]
            let present_result = w.marks.target.present();
            if present_result.is_err() {
                w.marks_clean = false;
                continue;
            }
            w.marks.presented = None;
            w.marks.shown_key = None;
            cleared_any = Some(index);
            if track_clean {
                cleared.push(index);
            }
        }
        let Some(last) = cleared_any else {
            return;
        };
        // One device: the last window's wait covers them all. Only mark `marks_clean` when
        // the opt-in skip switch is enabled and both the GPU wait and DwmFlush succeed.
        let clear_wait = self.clear_wait;
        let gpu_done = clear_wait(&mut self.windows[last].marks.target);
        let flushed = (self.dwm_flush)();
        if track_clean && gpu_done && flushed {
            for index in cleared {
                self.windows[index].marks_clean = true;
            }
        }
    }

    /// Makes [`FADE_TIMER`] fire no earlier than [`FADE_MARGIN`] after `end`.
    /// False if the timer failed and the fade had to finish immediately.
    pub(super) fn extend_fade(&mut self, end: Instant) -> bool {
        let end = end + FADE_MARGIN;
        self.fade_end.is_some_and(|e| e >= end) || self.arm_fade_timer(end)
    }

    fn arm_fade_timer(&mut self, end: Instant) -> bool {
        self.fade_end = self.windows.first().and_then(|first| {
            fade_deadline(Instant::now(), end, |ms| {
                // SAFETY: our own window. No callback, so WM_TIMER is posted to it.
                // Setting it again replaces it.
                unsafe { SetTimer(Some(first.hwnd), FADE_TIMER, ms, None) }
            })
        });
        if self.fade_end.is_some() {
            return true;
        }
        // There may be no more frames or input. Never leave a window waiting
        // for a timer that failed, even when replacing an earlier one.
        self.stop_fade_timer();
        if !self.end_exit(false) {
            self.settle_entrance(false);
        }
        false
    }

    pub(super) fn stop_fade_timer(&mut self) {
        self.fade_end = None;
        if let Some(first) = self.windows.first() {
            // SAFETY: our own window. Killing a timer it does not have fails harmlessly.
            let _ = unsafe { KillTimer(Some(first.hwnd), FADE_TIMER) };
        }
    }

    /// [`FADE_TIMER`]: the compositor's fades are over (or it came early, and is set again).
    /// After the entrance's, the dim is held at full opacity, which costs the compositor
    /// nothing; after the exit's, the windows hide.
    pub(super) fn on_fade_timer(&mut self) {
        let Some(end) = self.fade_end else {
            self.stop_fade_timer();
            return;
        };
        if Instant::now() < end {
            self.arm_fade_timer(end);
            return;
        }
        self.stop_fade_timer();
        // The Text extractor's glow held after it closed: now the fade.
        if self.end_hold() || self.end_exit(true) {
            return;
        }
        self.settle_entrance(true);
    }

    pub(super) fn settle_entrance(&mut self, complete: bool) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if !matches!(s.stage, Stage::Entering { .. }) {
            return;
        }
        s.stage = Stage::Settled;
        let bar_window = s.bar_window;
        let pacing = s.pacing.take();
        crate::turn_watch::stop();
        let pressed = s.press.is_some();
        // A freeform shape's dim, painted as it rose, gets its last frame at full dim.
        let painted_dim = matches!(s.selection.region(), Some(Region::Path(_)));
        let mut failed = false;
        for w in &mut self.windows {
            w.fade = None;
            failed |= w
                .stack
                .set_dim(1.0)
                .and_then(|()| w.stack.commit())
                .is_err();
        }
        if failed {
            self.cancel_by(Cancel::Broken("the entrance's last dim failed"));
            return;
        }
        if painted_dim {
            self.redraw_timer();
        }
        if let Some(mut p) = pacing {
            if crate::frame_trace::on()
                && let Some(w) = self.windows.get(bar_window)
            {
                p.sample_first_sync(|| w.marks.target.swap_sample());
            }
            log_fade("entrance", DIM_TIME, &p, complete);
            // The bars message writes "shown" first; tests prepare the bars without one.
            self.log_shown_pointer();
            // Whether the pointer took our shape since "shown", also without moving. Not
            // during a press, whose shape stays the one from its start.
            if !pressed {
                self.log_pointer(self.shape_here(), "settled");
            }
        }
    }

    /// Whether an animation runs: some window still needs frames, while the overlay is open
    /// or fades out.
    pub(super) fn animating(&self) -> bool {
        (self.session.is_some() || self.exit.is_some())
            && self.windows.iter().any(|w| w.stale && w.image.is_some())
    }
}

/// A deadline is useful only if Windows will send a message for it.
pub(super) fn fade_deadline(
    now: Instant,
    end: Instant,
    set: impl FnOnce(u32) -> usize,
) -> Option<Instant> {
    let ms = end
        .saturating_duration_since(now)
        .as_millis()
        .clamp(1, 10_000) as u32;
    (set(ms) != 0).then_some(end)
}

/// The dim's opacity at `now` in `stage`: the share of the theme's dim the screen shows.
pub(super) fn over_opacity(stage: Stage, now: Instant) -> f32 {
    match stage {
        Stage::Before => 0.0,
        Stage::Entering { since } => snipping_dim(
            now.saturating_duration_since(since).as_secs_f32() / DIM_TIME.as_secs_f32(),
        ),
        Stage::Settled => 1.0,
    }
}

/// The entrance's fade of the dim, from 0 to 1 over [`DIM_TIME`] ([`snipping_dim`]).
pub(super) fn entrance_curve() -> CubicCurve {
    snipping_dim_curve(DIM_TIME.as_secs_f64())
}

/// The exit's fade of the dim from the opacity `from` it had when the overlay closed to 0,
/// over [`EXIT_TIME`], on the entrance's curve.
pub(super) fn exit_curve(from: f32) -> CubicCurve {
    snipping_dim_curve(EXIT_TIME.as_secs_f64())
        .complement()
        .scaled(from)
}

/// Whether the overlay fades out after closing `how` with `result`, as Snipping Tool's
/// does: the bars and marks go at once and the dim fades over [`EXIT_TIME`]. Only when the
/// user closed it with Windows' "Animation effects" on (`animations`). Not for Save as:
/// its dialog opens at once and would stall the fade under it. Not for Start on the Record
/// side unless the recording counts down (`record_fades`): the dim would be in its first
/// frames, and the windows are no longer left out of captures for it (see
/// [`State::start_recording`]). A forced or broken close hides the windows at once.
pub(super) fn fades_out(
    how: Closing,
    result: &OverlayResult,
    animations: bool,
    record_fades: bool,
) -> bool {
    animations
        && how == Closing::User
        && match result {
            OverlayResult::SaveAs(..) => false,
            OverlayResult::Record(..) => record_fades,
            _ => true,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_stops_the_pending_panel_poll_with_the_other_session_timers() {
        let timers: Vec<_> = session_input_timers(true, true).collect();
        for id in [
            PANEL_TIMER,
            WATCH_TIMER,
            TOOLTIP_TIMER,
            HINT_TIMER,
            EXTRACT_TIMER,
            LOUPE_TIMER,
            SHELL_TIMER,
        ] {
            assert!(timers.contains(&id), "missing timer {id:#x}");
        }
        assert!(!timers.contains(&FADE_TIMER));
        assert!(
            session_input_timers(true, false)
                .eq(timers.into_iter().filter(|&t| t != TOOLTIP_TIMER))
        );
    }

    #[test]
    fn only_shell_dismissal_can_arm_a_session_timer_on_another_window() {
        for tip_armed in [true, false] {
            assert!(session_input_timers(false, tip_armed).eq([SHELL_TIMER]));
        }
    }
}
