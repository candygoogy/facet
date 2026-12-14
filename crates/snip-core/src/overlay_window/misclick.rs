//! Presses held back over a selection with work on it, and the hint that says so.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use snip_geometry::{Mode, Point, Rect};
use snip_render::{
    Crumb, START_OVER_HINT, hint_at_zone, hint_beside, hint_runs_width, hint_text_width,
};

use tracing::info;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::{HINT_SHOWS, HINT_TIMER, Press, Session, State, over_controls};

/// Where a hint is anchored: beside the pointer, or pinned to the lit zone's top-left corner.
#[derive(Clone, Copy)]
enum HintAnchor {
    Pointer(Point),
    Zone(Rect),
}

impl State {
    /// A press at `p` that would have started a new selection or moved this one was held
    /// back because something is drawn on it: the selection's outline glows once (a neutral
    /// pulse) and "Right-click to start over" shows beside the pointer for
    /// [`HINT_SHOWS`].
    pub(super) fn held_back(&mut self, p: Point, what: &'static str) {
        self.feedback(p, START_OVER_HINT, what);
    }

    /// `hint`, which asks for a right-click to start over, shows beside the pointer at `p`,
    /// with the selection's outline pulse (for the first right-click too): the next right-click while it shows starts over. Logged (`what` was held back, and when a
    /// frame first shows the hint), so an on-screen test can tell where the feedback went
    pub(super) fn feedback(&mut self, p: Point, hint: &'static str, what: &'static str) {
        let Some(s) = &mut self.session else { return };
        info!(what, "overlay: press held back");
        let now = Instant::now();
        s.motion.flash(now);
        s.feedback_at = Some(now);
        self.show_hint(hint.into(), p, HINT_SHOWS);
        if let Some(s) = &mut self.session {
            s.armed = true;
        }
    }

    /// Shows `text` beside the pointer at `p` in WinUI's ToolTip look for `shows`, or until
    /// any key or press. It fades in, unless it replaces a hint still shown.
    pub(super) fn show_hint(&mut self, text: Cow<'static, str>, p: Point, shows: Duration) -> bool {
        self.show_hint_from(text, p, shows, super::Taker::Input)
    }

    pub(super) fn show_hint_from(
        &mut self,
        text: Cow<'static, str>,
        p: Point,
        shows: Duration,
        taker: super::Taker,
    ) -> bool {
        self.show_hint_anchored(text, None, HintAnchor::Pointer(p), shows, taker)
    }

    /// Shows the zones breadcrumb `text` (with runs `crumb`) pinned to `zone`'s top-left
    /// corner (the size label's rule) for `shows`, gliding with the zone line's spring on
    /// every frame. Returns true when it called [`State::redraw`]; false when the exact same
    /// breadcrumb is already shown and only its timer was extended.
    pub(super) fn show_crumb(
        &mut self,
        text: String,
        crumb: Crumb,
        zone: Rect,
        shows: Duration,
    ) -> bool {
        self.show_hint_anchored(
            Cow::Owned(text),
            Some(crumb),
            HintAnchor::Zone(zone),
            shows,
            super::Taker::Input,
        )
    }

    fn show_hint_anchored(
        &mut self,
        text: Cow<'static, str>,
        crumb: Option<Crumb>,
        anchor: HintAnchor,
        shows: Duration,
        taker: super::Taker,
    ) -> bool {
        if self.session.is_none() {
            return false;
        }
        let now = Instant::now();
        let (bounds, scale, zone_rect) = match anchor {
            HintAnchor::Pointer(p) => {
                let monitor = self.layout.nearest(p);
                (monitor.bounds, monitor.scale_percent, None)
            }
            HintAnchor::Zone(zone) => {
                let current = self
                    .session
                    .as_ref()
                    .and_then(|s| s.marks_motion.zone_line(now))
                    .map_or(zone, |z| z.rect);
                let monitor = self.layout.nearest(Point {
                    x: current.left,
                    y: current.top,
                });
                let scale = self
                    .session
                    .as_ref()
                    .map_or(monitor.scale_percent, |s| s.bar.scale_percent);
                (monitor.bounds, scale, Some(current))
            }
        };
        let text_px = self.hint_width(&text, crumb, scale);
        let Some(s) = &mut self.session else {
            return false;
        };
        let mut hint = match (anchor, zone_rect) {
            (HintAnchor::Pointer(p), _) => {
                let mut h = hint_beside(text, text_px, p, bounds, scale);
                h.crumb = crumb;
                h
            }
            (HintAnchor::Zone(r), current) => {
                hint_at_zone(text, text_px, crumb, current.unwrap_or(r), bounds, scale)
            }
        };
        let same_shown = s.hint.as_ref().is_some_and(|(cur, _)| match anchor {
            HintAnchor::Pointer(_) => *cur == hint,
            HintAnchor::Zone(_) => {
                cur.text == hint.text
                    && cur.crumb == hint.crumb
                    && cur.rect.width() == hint.rect.width()
                    && cur.rect.height() == hint.rect.height()
            }
        }) && s.hint_leaving.is_none()
            && s.tip.shown.is_none()
            && !s.armed
            && s.feedback_at.is_none();
        if same_shown && let Some((cur, _)) = &s.hint {
            hint.rect = cur.rect;
        }
        // One tooltip at a time: the bar's goes, and its control's comes back only once the
        // pointer has moved to another.
        s.tip.shown = None;
        s.tip.warm = None;
        s.tip.blocked = true;
        s.hint = Some((hint, now + shows));
        s.hint_leaving = None;
        s.motion.show_hint(now);
        s.armed = false;
        self.arm_tip(None);
        if let Some(first) = self.windows.first() {
            let ms = u32::try_from(shows.as_millis()).unwrap_or(u32::MAX);
            // SAFETY: our own window; no callback, so WM_TIMER is posted to it. Setting it
            // again replaces it.
            unsafe { SetTimer(Some(first.hwnd), HINT_TIMER, ms, None) };
        }
        if same_shown {
            return false;
        }
        self.redraw_from(taker);
        true
    }

    /// The width of a hint's `text` at `scale` in pixels, measured once and kept; 0 when it
    /// cannot be measured ([`hint_beside`] then estimates it).
    pub(super) fn hint_width(&mut self, text: &str, crumb: Option<Crumb>, scale: u32) -> f32 {
        /// Enough for the start-over hints at each scale, a few "Copied" notes and the
        /// zones' breadcrumbs of a wheel's steps.
        const KEEP: usize = 16;
        if let Some(&(_, _, _, w)) = self
            .hint_widths
            .iter()
            .find(|(t, c, s, _)| t == text && *c == crumb && *s == scale)
        {
            return w;
        }
        let measured = match crumb {
            None => hint_text_width(&self.renderer, text, scale),
            Some(crumb) => hint_runs_width(&self.renderer, text, crumb, scale),
        };
        match measured {
            Ok(w) => {
                if self.hint_widths.len() >= KEEP {
                    self.hint_widths.remove(0);
                }
                self.hint_widths.push((text.to_owned(), crumb, scale, w));
                w
            }
            Err(e) => {
                info!("overlay: a hint's text could not be measured: {e}");
                0.0
            }
        }
    }

    /// The hint goes once its time is up at `now`, fading out.
    pub(super) fn expire_hint(&mut self, now: Instant) {
        let Some(s) = &mut self.session else {
            self.kill_hint_timer();
            return;
        };
        match s.hint.as_ref() {
            Some((_, until)) if now >= *until => self.end_hint_from(true, super::Taker::Timer),
            Some(_) => {}
            None => self.kill_hint_timer(),
        }
    }

    fn kill_hint_timer(&self) {
        if let Some(first) = self.windows.first() {
            // SAFETY: our own window; killing a timer it does not have fails harmlessly.
            let _ = unsafe { KillTimer(Some(first.hwnd), HINT_TIMER) };
        }
    }

    /// The hint goes at once (a key, a press).
    pub(super) fn hide_hint(&mut self) {
        self.end_hint(false);
    }

    /// The hint goes: fading out (`fade`, its time up) or at once.
    pub(super) fn end_hint(&mut self, fade: bool) {
        self.end_hint_from(fade, super::Taker::Input);
    }

    pub(super) fn end_hint_from(&mut self, fade: bool, taker: super::Taker) {
        let Some(s) = &mut self.session else { return };
        s.armed = false;
        if let Some(since) = s.feedback_at.take() {
            info!(
                ms = since.elapsed().as_secs_f64() * 1000.0,
                "overlay: a held-back press's hint went before any frame showed it"
            );
        }
        let Some((hint, _)) = s.hint.take() else {
            return;
        };
        s.motion.hide_hint(Instant::now(), fade);
        s.hint_leaving = fade.then_some(hint);
        self.kill_hint_timer();
        self.redraw_from(taker);
    }
}

/// Whether `p` is on the capture bar or its open menu (never while the bar is away).
pub(super) fn over_capture_bar(s: &Session, p: Point) -> bool {
    !bar_away(s) && (s.bar.rect.contains(p) || (s.bar.menu_open() && s.bar.menu.rect.contains(p)))
}

/// Whether the capture bar is away: in Rectangle and Freeform modes, while a drag of the selection counts
/// ([`Selection::drag_counts`]: past the minimum size, so a click never makes it flicker),
/// whether it draws a new selection or resizes or moves the one shown. It is gone for input
/// at once; the release brings it back with the bars' entrance, with Quick markup on as off
/// (then together with Quick markup's toolbar).
pub(super) fn bar_away(s: &Session) -> bool {
    // The Text extractor's own bar stays: its toast and its leaving belong to it.
    if s.is_picker()
        || s.is_extractor()
        || !matches!(s.selection.mode(), Mode::Rectangle | Mode::Freeform)
    {
        return false;
    }
    s.press == Some(Press::Selection) && s.selection.drag_counts()
}

/// Whether the selection holds work a misclick must not lose: something drawn on it, or the
/// words its scan found.
pub(super) fn has_work(s: &Session) -> bool {
    !s.is_recording() && (s.markup.has_drawing() || s.scan.words)
}

/// Whether a press at `p` is held back: the selection holds work ([`has_work`]) and the
/// press would start a new one (outside the selection, its handles, the bars, the toolbar,
/// its flyout and the selected shape's handles).
pub(super) fn holds_back(s: &Session, p: Point) -> bool {
    s.keeps_selection()
        && !s.is_picker()
        && has_work(s)
        && !over_controls(s, p)
        && !s.markup.on_shape_handle(p)
        && s.selection.press_restarts(p)
}

/// Whether a press at `p` inside the selection is held back: something is drawn on it and
/// the press would move it (the drawing would leave the frame). Its edges and corners still resize it.
pub(super) fn locks_move(s: &Session, p: Point) -> bool {
    !s.is_recording()
        && s.keeps_selection()
        && !s.is_picker()
        && s.markup.has_drawing()
        && !over_controls(s, p)
        && s.markup.press_moves(&s.selection, p)
}

/// Whether a press of the main button at `p` would start a selection: anywhere in Rectangle
/// and Freeform modes while nothing is selected, outside the selection (and its handles)
/// once something is, unless a drawing holds the press back ([`holds_back`]); anywhere in
/// Window mode, where a press picks a window (TODO: observe Snipping Tool's pointer
/// there). Never in Full screen mode or while the colour picker is open. The caller leaves
/// out the bars.
pub(super) fn press_starts_selection(s: &Session, p: Point) -> bool {
    if s.is_picker() {
        return false;
    }
    match s.selection.mode() {
        Mode::FullScreen => false,
        Mode::Window => true,
        Mode::Rectangle | Mode::Freeform => {
            if s.selection.region().is_none() {
                return true;
            }
            s.selection.press_restarts(p) && !holds_back(s, p) && !s.markup.on_shape_handle(p)
        }
    }
}
