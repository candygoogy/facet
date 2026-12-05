//! Closing the overlay: the end of a session, the windows hidden or faded out, and the
//! fade's timer.

use std::time::{Duration, Instant};

use snip_geometry::Region;
use snip_render::{CubicCurve, snipping_dim, snipping_dim_curve};
use snip_win::WinError;

use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SW_HIDE, SetTimer, ShowWindow};

use super::logging::{log_fade, log_highlight};
use super::{
    Cancel, Closing, DIM_TIME, EXIT_TIME, Exit, FADE_TIMER, Go, OverlayResult, Session, Stage,
    State, TOOLTIP_TIMER, Taker, WATCH_TIMER,
};
use crate::frame_pacing::FramePacing;

/// How long after a fade's curve ends its layers change or the windows hide: the
/// compositor's frame at the end, with room.
const FADE_MARGIN: Duration = Duration::from_millis(20);

/// The longest the clearing of the marks at the exit's end waits for the graphics card
/// ([`State::clear_marks`]).
const CLEAR_WAIT: Duration = Duration::from_millis(4);

impl State {
    /// The user closed the overlay with `result`: see [`State::close_as`].
    pub(super) fn finish(&mut self, result: OverlayResult) {
        self.close_as(result, Closing::User);
    }

    /// Closes the overlay, if open, with `result`, which goes to the caller at once with the
    /// frozen screen. Then the windows fade out or hide at once, as [`fades_out`] decides.
    pub(super) fn close_as(&mut self, result: OverlayResult, how: Closing) {
        let Some(mut session) = self.end_session() else {
            return;
        };
        let fade = fades_out(how, &result, session.animations, self.record_fades);
        if let Some(frozen) = session.frozen.take() {
            self.result = Some((result, frozen));
        }
        if fade {
            self.start_exit(session, None);
        } else {
            self.hide(session);
        }
    }

    /// The Text extractor closed with `result` before its glow had shown long enough: the
    /// result goes to the caller at once (the text to the clipboard), the bars go, and the
    /// glow keeps turning until `until`; then the windows fade out (or hide, without
    /// Windows' "Animation effects") as [`State::close_as`] has them ([`State::end_hold`]).
    pub(super) fn finish_held(&mut self, result: OverlayResult, until: Instant) {
        if until <= Instant::now() {
            self.finish(result);
            return;
        }
        let Some(mut session) = self.end_session() else {
            return;
        };
        if let Some(frozen) = session.frozen.take() {
            self.result = Some((result, frozen));
        }
        self.start_exit(session, Some(until));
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
        exit.from = over_opacity(exit.session.stage, now);
        self.stop_fade_timer();
        self.extend_fade(now + EXIT_TIME);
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
        if let Some(session) = self.end_session() {
            self.hide(session);
        }
        self.end_exit(false);
    }

    /// Ends the session, if any: its choices are remembered, the watch stops, input is no
    /// longer handled. The windows still show it.
    fn end_session(&mut self) -> Option<Session> {
        let mut session = self.session.take()?;
        self.end_slow_pointer();
        self.hover_watch = None;
        // Its words go with it; a result still to come is dropped.
        self.text.cancel();
        let capture_bar = session
            .picker
            .as_ref()
            .map_or(&session.bar, |p| &p.capture_bar);
        // The Text extractor's rectangle is not a choice the next capture starts with, nor
        // the Record side's mode (Freeform there becomes Rectangle): the Snip side keeps its
        // own.
        if session.extractor.is_none() && !session.video {
            self.last_choices = Some((capture_bar.mode, session.quick_markup));
        }
        if let Some(p) = &session.picker {
            self.picker_format = p.format;
        }
        self.markup_style = *session.markup.tools.style();
        log_highlight(
            &session.highlight,
            session.highlight_whole,
            &session.highlight_timing,
        );
        // Closed before the entrance's fade ended: log what there was.
        if let Some(p) = session.pacing.take()
            && matches!(session.stage, Stage::Entering { .. })
        {
            log_fade("entrance", DIM_TIME, &p, false);
        }
        self.stop_fade_timer();
        for w in &self.windows {
            // SAFETY: our own window. Killing a timer it does not have fails harmlessly.
            unsafe {
                let _ = KillTimer(Some(w.hwnd), WATCH_TIMER);
                let _ = KillTimer(Some(w.hwnd), TOOLTIP_TIMER);
            }
        }
        // SAFETY: plain call; releasing a capture we do not hold does nothing.
        unsafe {
            let _ = ReleaseCapture();
        }
        Some(session)
    }

    /// Hides the windows and lets their pictures go; the device's GPU priority and, with
    /// `session` dropped, the process's priorities go back.
    fn hide(&mut self, session: Session) {
        if let Some(before) = session.gpu_priority_before {
            self.renderer.set_gpu_priority(before);
        }
        self.stop_fade_timer();
        for w in &mut self.windows {
            w.image = None;
            w.backdrop.clear();
            w.stale = false;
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
    fn start_exit(&mut self, mut session: Session, held: Option<Instant>) {
        session.pacing = Some(FramePacing::default());
        let now = Instant::now();
        let from = over_opacity(session.stage, now);
        let leaving = (held.is_some() && session.animations)
            .then(|| (std::sync::Arc::new(session.bar.clone()), now));
        self.exit = Some(Exit {
            session,
            from,
            held,
            leaving,
        });
        // A window that never gets its frame does not keep the overlay up.
        self.stop_fade_timer();
        self.extend_fade(held.unwrap_or(now + EXIT_TIME));
        for w in &mut self.windows {
            w.stale = true;
            if held.is_none() {
                w.fade = None;
            }
        }
        if self.paint_exit().is_err() {
            self.end_exit(false);
        }
    }

    /// Paints the exit's frame on each window whose display can take it now.
    fn paint_exit(&mut self) -> Result<(), WinError> {
        self.paint_windows(
            Taker::Exit,
            |_| true,
            |t, _, taken| {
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
        let Some(mut exit) = self.exit.take() else {
            return false;
        };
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
        let mut cleared: Option<usize> = None;
        for (index, w) in self.windows.iter_mut().enumerate() {
            if w.marks.presented.is_none() || !shown_check(w.hwnd) {
                continue;
            }
            let Ok(mut p) = w.marks.target.begin() else {
                continue;
            };
            p.clear([0, 0, 0, 0]);
            if p.finish().is_err() || w.marks.target.present().is_err() {
                continue;
            }
            w.marks.presented = None;
            w.marks.shown_key = None;
            cleared = Some(index);
        }
        let Some(index) = cleared else {
            return;
        };
        // One device: the last window's wait covers them all.
        self.windows[index].marks.target.wait_for_gpu(CLEAR_WAIT);
        // SAFETY: plain call. On failure a window may only keep its last frame, which the
        // next show holds back anyway.
        let _ = unsafe { DwmFlush() };
    }

    /// Makes [`FADE_TIMER`] fire no earlier than [`FADE_MARGIN`] after `end`.
    pub(super) fn extend_fade(&mut self, end: Instant) {
        let end = end + FADE_MARGIN;
        if self.fade_end.is_some_and(|e| e >= end) {
            return;
        }
        self.fade_end = Some(end);
        self.arm_fade_timer(end);
    }

    fn arm_fade_timer(&self, end: Instant) {
        let Some(first) = self.windows.first() else {
            return;
        };
        let ms = end
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, 10_000) as u32;
        // SAFETY: our own window; no callback, so WM_TIMER is posted to it. Setting it again
        // replaces it.
        unsafe { SetTimer(Some(first.hwnd), FADE_TIMER, ms, None) };
    }

    fn stop_fade_timer(&mut self) {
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
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if !matches!(s.stage, Stage::Entering { .. }) {
            return;
        }
        s.stage = Stage::Settled;
        let pacing = s.pacing.take();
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
            self.redraw();
        }
        if let Some(p) = pacing {
            log_fade("entrance", DIM_TIME, &p, true);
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

/// The dim's opacity at `now` in `stage`: the share of [`DIM`] the screen shows.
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
