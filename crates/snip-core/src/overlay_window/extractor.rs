//! The Text extractor: Win+Shift+T's overlay, a rectangle whose text is
//! recognised when its drag ends. It reuses Scan text's words, selection and copies; the
//! picture itself is never copied or saved.
//!
//! It looks and moves as Snipping Tool's (measured on 2026-11-27): a thin dashed outline while
//! dragging, a turning glow round the rectangle once released, then the words' lines
//! undimmed in a dimmed rectangle, or a toast under its bar saying no text was found. snip reads the text
//! in about 50 ms where Snipping Tool takes 1.4 s, and nothing waits for the look: the text
//! goes to the clipboard as soon as it is read. Only what shows is held back, so the glow
//! shows for at least [`GLOW_HELD`].

use std::borrow::Cow;
use std::time::{Duration, Instant};

use snip_geometry::{Layout, Mode, Rect, Selection, dip_to_px};
use snip_render::{
    Bar, BarToast, ControlId, ControlState, ExtractorView, MarkupView, Motion, NO_WINDOWS_TEXT,
    OverlayView, ToastAnchor, ToastKind, ToastMessage, ToastText, bar_toast, dim_for_theme,
    extractor_bar, extractor_glow, lasting_toast_clock, measure_toast_text, prepare_toast,
    toast_gone, toast_leaves, toast_moving, toast_side,
};
use snip_text::without_line_breaks;

use tracing::{info, warn};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::access_keys::AccessKeys;
use super::{
    EXTRACT_TIMER, HANDLE_REACH_DIP, OverlayResult, Scan, Session, SessionMode, StartedOver, State,
    Tip, region_bounds, release_looks,
};
use crate::markup::{Markup, text_tools_for};
use crate::scan_state::AfterScan;
use crate::text_actions::{DRAG_TO_SELECT, TextActions, TextState, message_text, status_kind};

/// How long the glow shows at least after the release, however soon the text is read: what
/// the scan found shows then, or the overlay closes then with "Automatically copy text" on.
pub(super) const GLOW_HELD: Duration = Duration::from_millis(300);

/// The Text extractor's two switches on its capture bar, as settings.toml keeps them
/// (`[text] extractor_auto_copy`, `extractor_remove_line_breaks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractorOptions {
    /// "Automatically copy text": all the text goes to the clipboard as soon as it is read,
    /// and the overlay closes once the glow has shown for [`GLOW_HELD`].
    pub auto_copy: bool,
    /// "Remove line breaks": the text copied is one line, the lines joined by spaces.
    pub remove_line_breaks: bool,
}

impl ExtractorOptions {
    /// `text` as the extractor copies it: one line with "Remove line breaks" on.
    pub(crate) fn copied<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.remove_line_breaks {
            Cow::Owned(without_line_breaks(text))
        } else {
            Cow::Borrowed(text)
        }
    }
}

/// What the extractor's scan found, held back until the glow has shown long enough.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Found {
    /// Words.
    Text,
    /// None, or the recognition failed: its status ([`snip_text::NO_TEXT`] or why).
    Status(String),
}

/// What Snip mode held before entering Text extractor from the capture bar, kept for Back
/// and Esc ([`State::open_extractor`], [`State::close_extractor`]).
pub(super) struct ReturnToSnip {
    pub(super) capture_bar: Bar,
    pub(super) selection: Selection,
    pub(super) markup: Markup,
    pub(super) quick_markup: bool,
    pub(super) unified_overlay: bool,
    pub(super) words: Option<(TextState, Scan)>,
    pub(super) start_over: Option<StartedOver>,
}

/// The Text extractor's state after a drag.
#[derive(Debug, Default)]
pub(super) struct Extraction {
    /// When the drag ended, while its glow shows.
    pub(super) glow: Option<Instant>,
    /// When the glow began to fade out over the words shown.
    pub(super) fading: Option<Instant>,
    /// What the scan found, and when it shows ([`shows_at`]).
    pub(super) pending: Option<(Found, Instant)>,
    /// The words show: the inside dims but for their lines.
    pub(super) shown: bool,
    /// Scan text's scan on Quick markup's selection: when it started, and when its glow
    /// began to fade out ([`snip_render::scan_glow`]).
    pub(super) scan: Option<(Instant, Option<Instant>)>,
}

impl Extraction {
    /// A new drag's, or the selection changed: the glow, the words and what was found go
    /// (a toast stays its time: it is the session's).
    pub(super) fn cleared(&self) -> Extraction {
        Extraction::default()
    }

    /// Scan text's scan started at `now`: its glow shows if it still reads after
    /// [`snip_render::SCAN_GLOW_DELAY`].
    pub(super) fn scan_started(&mut self, now: Instant) {
        self.scan = Some((now, None));
    }

    /// Scan text's scan ended at `now` (its words came, or it was dropped): a glow showing
    /// fades out (goes at once without `animations`), one not shown yet never shows.
    pub(super) fn scan_ended(&mut self, now: Instant, animations: bool) {
        let Some((started, None)) = self.scan else {
            return;
        };
        let showing = snip_render::scan_glow(started, None, now, animations).is_some();
        self.scan = (showing && animations).then_some((started, Some(now)));
    }
}

/// Scan text's glow round session `s`'s selection at `now`, while a slow scan reads it and
/// as it fades out.
pub(super) fn scan_glow_view(s: &Session, now: Instant) -> Option<snip_render::ExtractorGlow> {
    let (started, fading) = s.extraction.scan?;
    snip_render::scan_glow(started, fading, now, s.animations)
}

/// Which bar a message's toast sits beside: the capture bar (the
/// Text extractor's or the colour picker's), or Quick markup's toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToastOn {
    Bar,
    Toolbar,
}

/// A message's toast while it shows: one at a time, a new one replacing it.
#[derive(Debug, Clone)]
pub(super) struct ShownToast {
    /// When it appeared.
    pub(super) since: Instant,
    pub(super) kind: ToastKind,
    /// What it says ([`message_text`]).
    pub(super) text: Cow<'static, str>,
    pub(super) on: ToastOn,
    /// Its text measured, and the scale it was measured at.
    pub(super) measured: (ToastText, u32),
    /// When a flyout, a menu or a drop-down opened and took its place: it fades out from
    /// then ([`State::messages_give_way`]).
    pub(super) dismissed: Option<Instant>,
}

impl ShownToast {
    /// How long it holds.
    pub(super) fn hold(&self) -> Duration {
        self.kind.hold()
    }

    /// How long after it appeared it was dismissed, if it was.
    pub(super) fn dismissed_after(&self) -> Option<Duration> {
        self.dismissed
            .map(|d| d.saturating_duration_since(self.since))
    }

    /// Its text measured at `scale` ([`ToastText::rescaled`]).
    fn text_at(&self, scale: u32) -> ToastText {
        let (t, at) = self.measured;
        t.rescaled(at, scale)
    }
}

/// The toast of session `s` at `now` ([`toast_view`]).
pub(super) fn session_toast<'a>(
    s: &'a Session,
    layout: &Layout,
    now: Instant,
) -> Option<BarToast<'a>> {
    toast_view(
        s.toast.as_ref(),
        s.bar.rect,
        s.markup
            .shown_toolbar()
            .filter(|_| !s.is_picker())
            .map(|t| t.rect),
        s.selection.region().map(region_bounds),
        s.animations,
        layout,
        now,
    )
}

/// The toast `toast` at `now` ([`bar_toast`]) beside its bar on the monitors of `layout`:
/// beyond Quick markup's `toolbar` away from the `selection` (or the other way without
/// room), under the capture `bar`. `None` once it has gone, or its toolbar has.
pub(super) fn toast_view<'a>(
    toast: Option<&'a ShownToast>,
    bar: Rect,
    toolbar: Option<Rect>,
    selection: Option<Rect>,
    animations: bool,
    layout: &Layout,
    now: Instant,
) -> Option<BarToast<'a>> {
    let t = toast?;
    let (bar, away) = match t.on {
        ToastOn::Bar => (bar, None),
        ToastOn::Toolbar => (toolbar?, selection),
    };
    let monitor = layout.nearest(centre_of(bar));
    let scale = monitor.scale_percent;
    let text = t.text_at(scale);
    let anchor = ToastAnchor {
        bar,
        side: toast_side(bar, away, monitor.bounds, scale, text),
    };
    let message = ToastMessage {
        kind: t.kind,
        text: &t.text,
    };
    let since = now.saturating_duration_since(t.since);
    bar_toast(
        anchor,
        message,
        text,
        monitor.bounds,
        scale,
        since,
        t.dismissed_after(),
        animations,
    )
}

/// A lasting message under the capture bar, in the toast's look and place, as every
/// message of the bar: "There are no windows to select" ([`NO_WINDOWS_TEXT`]) in Window
/// mode while there is no window to pick, or that another program's window hides itself
/// from screenshots ([`snip_render::hides_itself_line`]), which comes first. It stays while
/// what it says holds and no menu or flyout is open ([`State::messages_give_way`]).
#[derive(Debug, Clone)]
pub(super) struct Notice {
    /// What it says.
    pub(super) says: NoticeSays,
    /// When it appeared.
    pub(super) since: Instant,
    /// When it was taken away, while it fades out.
    pub(super) left: Option<Instant>,
    /// Its text measured, and the scale it was measured at.
    pub(super) measured: (ToastText, u32),
}

/// A [`Notice`]'s kind and line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NoticeSays {
    /// Its icon.
    pub(super) kind: ToastKind,
    /// Its line.
    pub(super) text: Cow<'static, str>,
}

/// "There are no windows to select": a note.
static NO_WINDOWS: NoticeSays = NoticeSays {
    kind: ToastKind::Note,
    text: Cow::Borrowed(NO_WINDOWS_TEXT),
};

impl NoticeSays {
    /// A window that hides itself from screenshots, said in `line`: a problem (the amber
    /// "!"), as the corner card's caution.
    pub(super) fn hidden(line: String) -> NoticeSays {
        NoticeSays {
            kind: ToastKind::Problem,
            text: Cow::Owned(line),
        }
    }
}

/// The notice `notice` at `now` under the capture `bar` on the monitors of `layout`, as a
/// toast ([`lasting_toast_clock`]); `None` once it has gone.
pub(super) fn notice_view<'a>(
    notice: Option<&'a Notice>,
    bar: Rect,
    animations: bool,
    layout: &Layout,
    now: Instant,
) -> Option<BarToast<'a>> {
    let n = notice?;
    let monitor = layout.nearest(centre_of(bar));
    let scale = monitor.scale_percent;
    let (text, at) = n.measured;
    let text = text.rescaled(at, scale);
    let anchor = ToastAnchor {
        bar,
        side: toast_side(bar, None, monitor.bounds, scale, text),
    };
    let message = ToastMessage {
        kind: n.says.kind,
        text: &n.says.text,
    };
    let (since, dismissed) = notice_clock(n, now);
    bar_toast(
        anchor,
        message,
        text,
        monitor.bounds,
        scale,
        since,
        dismissed,
        animations,
    )
}

/// The notice's clock at `now`, as a toast's ([`lasting_toast_clock`]).
fn notice_clock(n: &Notice, now: Instant) -> (Duration, Option<Duration>) {
    lasting_toast_clock(
        now.saturating_duration_since(n.since),
        n.left.map(|l| now.saturating_duration_since(l)),
    )
}

/// Whether the notice `n` comes in or fades out at `now`: it needs a frame at every
/// refresh, and one more once it has faded out, which forgets it
/// ([`State::messages_give_way`]).
fn notice_moving(n: &Notice, now: Instant) -> bool {
    let (since, dismissed) = notice_clock(n, now);
    n.left.is_some() || toast_moving(since, n.says.kind.hold(), dismissed, true)
}

fn centre_of(r: Rect) -> snip_geometry::Point {
    snip_geometry::Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

/// When what a scan found shows: once it is `done`, and no sooner than [`GLOW_HELD`] after
/// the drag was `released`.
pub(super) fn shows_at(released: Instant, done: Instant) -> Instant {
    done.max(released + GLOW_HELD)
}

/// The extractor's part of a frame of session `s` at `now` ([`ExtractorView`]), its words
/// in `text`; `None` for other sessions. At the exit (`exiting`), only what the marks layer
/// keeps as it fades out: the glow and the lines.
pub(super) fn extractor_view<'a>(
    s: &Session,
    text: &'a TextActions,
    now: Instant,
    exiting: bool,
) -> Option<ExtractorView<'a>> {
    if !s.is_extractor() {
        return None;
    }
    let e = &s.extraction;
    let since = |t: Instant| now.saturating_duration_since(t);
    let glow = e
        .glow
        .and_then(|released| extractor_glow(since(released), e.fading.map(since), s.animations));
    let lines = match (text.state(), s.scan.shared.origin) {
        (TextState::Ready { lines, .. }, Some(origin)) if e.shown => Some((&**lines, origin)),
        _ => None,
    };
    Some(ExtractorView {
        glow,
        marks: !exiting && (e.glow.is_none() || e.shown),
        lines,
    })
}

/// Whether the extractor's part of session `s`, its toast or its notice moves at `now`, so
/// it needs a frame at every refresh: the glow turning or fading, a toast coming in or
/// fading out.
pub(super) fn extraction_moving(s: &Session, now: Instant) -> bool {
    // Scan text's glow: waiting to show (the frames find nothing to paint until it does),
    // turning, or fading out.
    if let Some((started, fading)) = s.extraction.scan
        && (now < started + snip_render::SCAN_GLOW_DELAY
            || (s.animations && snip_render::scan_glow(started, fading, now, true).is_some()))
    {
        return true;
    }
    if !s.animations {
        return false;
    }
    let since = |t: Instant| now.saturating_duration_since(t);
    let toast = s
        .toast
        .as_ref()
        .is_some_and(|t| toast_moving(since(t.since), t.hold(), t.dismissed_after(), true))
        || s.notice.as_ref().is_some_and(|n| notice_moving(n, now));
    if !s.is_extractor() {
        return toast;
    }
    let e = &s.extraction;
    let glowing = e.glow.is_some_and(|released| {
        extractor_glow(since(released), e.fading.map(since), true).is_some()
    });
    glowing || toast
}

impl State {
    /// Opens Text extractor mode from the Snip capture bar: saves the current capture bar,
    /// selection and markup state for Back/Esc, switches to a fresh Rectangle drag with
    /// `extractor_bar(..., can_return = true)` using the remembered `[text]` extractor
    /// switches.
    pub(super) fn open_extractor(&mut self) {
        if !self.text.enabled() {
            return;
        }
        let Some(s) = &mut self.session else { return };
        let &SessionMode::Snip {
            quick_markup: saved_quick_markup,
            unified_overlay: saved_unified_overlay,
        } = &s.mode
        else {
            return;
        };
        if s.press.is_some() {
            return;
        }
        s.markup.close_flyout();
        let mut capture_bar = s.bar.clone();
        release_looks(&mut capture_bar);
        capture_bar.hover(None);
        capture_bar.close_menu();
        let monitor = self.layout.nearest(centre_of(capture_bar.rect)).clone();
        let reach = dip_to_px(HANDLE_REACH_DIP, monitor.scale_percent);
        let words = if s.scan.words {
            Some((self.text.take(), std::mem::take(&mut s.scan)))
        } else {
            self.text.cancel();
            s.scan = Scan::default();
            None
        };
        let fresh_selection =
            Selection::new(Mode::Rectangle, self.layout.clone(), Vec::new(), reach);
        let mut fresh_markup = Markup::new(self.layout.virtual_bounds(), self.markup_style);
        fresh_markup.set_text_tools(text_tools_for(self.text.enabled()));
        fresh_markup.set_pins(self.pins);
        let saved_selection = std::mem::replace(&mut s.selection, fresh_selection);
        let saved_markup = std::mem::replace(&mut s.markup, fresh_markup);
        let saved_start_over = s.start_over.take();
        let options = self.extractor_options;
        s.mode = SessionMode::Extractor {
            options,
            return_to_snip: Some(Box::new(ReturnToSnip {
                capture_bar,
                selection: saved_selection,
                markup: saved_markup,
                quick_markup: saved_quick_markup,
                unified_overlay: saved_unified_overlay,
                words,
                start_over: saved_start_over,
            })),
        };
        s.extraction = Extraction::default();
        s.magnetic.end_drag();
        s.nudged_until = None;
        s.bar = extractor_bar(
            &monitor,
            options.auto_copy,
            options.remove_line_breaks,
            false,
            true,
        );
        s.toast = None;
        s.copied.clear();
        s.focus = None;
        s.flyout_focus = None;
        s.tip = Tip::default();
        s.access = AccessKeys::default();
        s.ink = None;
        s.markup_at = None;
        s.highlight_shown = None;
        #[cfg(feature = "scrolling")]
        self.sync_scrolling(false);
        self.hide_hint();
        self.arm_tip(None);
        self.arm_extract_timer(Instant::now());
        for w in &mut self.windows {
            w.forget_marks();
        }
        let pointer = (self.pointer_now)();
        let warm_look = self.session.as_mut().map(|s| {
            s.bar.hover(pointer);
            super::line::LineLook {
                scale: s.bar.scale_percent,
                dim: snip_render::dim_for_theme(s.dark),
                dark: s.dark,
            }
        });
        self.redraw();
        if let Some(look) = warm_look {
            for w in &mut self.windows {
                if w.image.is_some() {
                    let _ = w.prepare_selection_line(&self.renderer, look, true);
                }
            }
        }
    }

    /// Back, or Esc when idle in sub-mode Text extractor: clears any extractor scan, words,
    /// glow and toast, and restores the saved Snip capture bar, selection and markup state.
    pub(super) fn close_extractor(&mut self) {
        if self
            .session
            .as_ref()
            .is_none_or(|s| !s.can_return_to_snip())
        {
            return;
        }
        self.cancel_scan();
        let Some(s) = &mut self.session else { return };
        let ret = match &mut s.mode {
            SessionMode::Extractor { return_to_snip, .. } => return_to_snip.take(),
            _ => None,
        };
        let Some(ret) = ret else {
            return;
        };
        s.mode = SessionMode::Snip {
            quick_markup: ret.quick_markup,
            unified_overlay: ret.unified_overlay,
        };
        s.extraction = Extraction::default();
        s.magnetic.end_drag();
        s.nudged_until = None;
        s.bar = ret.capture_bar;
        s.selection = ret.selection;
        s.markup = ret.markup;
        s.start_over = ret.start_over;
        match ret.words {
            Some((state, mut scan)) => {
                scan.shared.revision = scan.shared.revision.max(s.scan.shared.revision) + 1;
                s.scan = scan;
                self.text.restore(state);
            }
            None => {
                s.scan = Scan::default();
                s.markup.set_scanning(false);
                s.markup.set_scan_text(false);
            }
        }
        s.toast = None;
        s.copied.clear();
        s.focus = None;
        s.flyout_focus = None;
        s.tip = Tip::default();
        s.access = AccessKeys::default();
        if s.press.take().is_some() {
            // SAFETY: plain call; releasing a capture we do not hold does nothing.
            let _ = unsafe { ReleaseCapture() };
        }
        s.drag = None;
        s.ink = None;
        s.markup_at = None;
        s.highlight_shown = None;
        self.hide_hint();
        #[cfg(feature = "scrolling")]
        self.sync_scrolling(false);
        self.arm_tip(None);
        self.reset_latches();
        self.arm_extract_timer(Instant::now());
        for w in &mut self.windows {
            w.forget_marks();
        }
        let pointer = (self.pointer_now)();
        let warm_look = self.session.as_mut().and_then(|s| {
            s.bar.hover(pointer);
            s.markup.hover(pointer);
            (s.selection.mode() == Mode::Rectangle && s.selection.region().is_none()).then(|| {
                super::line::LineLook {
                    scale: s.bar.scale_percent,
                    dim: snip_render::dim_for_theme(s.dark),
                    dark: s.dark,
                }
            })
        });
        self.redraw();
        if let Some(look) = warm_look {
            for w in &mut self.windows {
                if w.image.is_some() {
                    let _ = w.prepare_selection_line(&self.renderer, look, false);
                }
            }
        }
    }

    /// Esc in sub-mode Text extractor while an extraction, glow or words are active: clears
    /// them and returns `true` so the next Esc returns to Snip mode. Returns `false` when
    /// already idle.
    pub(super) fn clear_active_extraction(&mut self) -> bool {
        let active = self.session.as_ref().is_some_and(|s| {
            s.selection.region().is_some()
                || s.selection.dragging_rect().is_some()
                || s.extraction.shown
                || s.extraction.glow.is_some()
                || s.extraction.pending.is_some()
                || s.scan.reading.is_some()
                || matches!(
                    self.text.state(),
                    TextState::Running { .. } | TextState::Ready { .. }
                )
        });
        if !active {
            return false;
        }
        self.cancel_scan();
        let Some(s) = &mut self.session else {
            return true;
        };
        s.markup.set_scanning(false);
        s.markup.set_scan_text(false);
        let _ = s.selection.clear();
        s.extraction = Extraction::default();
        s.magnetic.end_drag();
        set_state(&mut s.bar, ControlId::CopyAllText, ControlState::Disabled);
        s.toast = None;
        if s.press.take().is_some() {
            // SAFETY: plain call; releasing a capture we do not hold does nothing.
            let _ = unsafe { ReleaseCapture() };
        }
        s.drag = None;
        self.reset_latches();
        self.arm_extract_timer(Instant::now());
        self.redraw();
        true
    }

    /// The extractor's rectangle was dragged: it glows while its text is recognised,
    /// without QR codes, as Scan text reads a selection. "Copy all text" waits for the words.
    pub(super) fn extract(&mut self) {
        if let Some(s) = &mut self.session {
            set_state(&mut s.bar, ControlId::CopyAllText, ControlState::Disabled);
            s.extraction = s.extraction.cleared();
            s.extraction.glow = Some(Instant::now());
        }
        self.start_scan();
        // No scan started (text recognition off, the pixels not readable): nothing to wait for.
        if let Some(s) = &mut self.session
            && s.scan.region.is_none()
        {
            s.extraction.glow = None;
            self.redraw();
        }
    }

    /// The extractor's scan is done ([`State::text_done`] took its result), now.
    ///
    /// Words with "Automatically copy text" on: all of them go to Core for the clipboard at
    /// once, and the overlay closes; its windows hold the glow, without the bars, until it
    /// has shown for [`GLOW_HELD`], then fade out. Otherwise what was found shows then
    /// ([`State::extractor_due`]): the words, or the "no text" toast.
    pub(super) fn extracted(&mut self) {
        let now = Instant::now();
        let Some(s) = &mut self.session else { return };
        let Some(options) = s.extractor_options() else {
            return;
        };
        let after = s.scan.shared.scan_done(&self.text, true);
        // A count and the switch only: never the text.
        info!(
            words = s.scan.words,
            auto_copy = options.auto_copy,
            "overlay: text extractor's scan done"
        );
        let released = s.extraction.glow.unwrap_or(now);
        let found = match after {
            AfterScan::Status(status) => Found::Status(status),
            _ => Found::Text,
        };
        if found == Found::Text
            && options.auto_copy
            && let Some(Ok(all)) = s.scan.shared.all_text(&self.text, &s.markup.doc)
        {
            let text = options.copied(&all).into_owned();
            let at = s.bar.rect;
            if let Some(token) = self.guard_commit_result() {
                self.finish_held(
                    OverlayResult::TextCopied { text, at },
                    released + GLOW_HELD,
                    token,
                );
            }
            return;
        }
        if found == Found::Text {
            set_state(&mut s.bar, ControlId::CopyAllText, ControlState::Normal);
        }
        s.extraction.pending = Some((found, shows_at(released, now)));
        self.extractor_due(now);
        self.arm_extract_timer(now);
    }

    /// What is due at `now` of the extractor's: the end of the glow's hold after the overlay
    /// closed ([`State::end_hold`]), and what its scan found, once the glow has shown long
    /// enough. Called at each frame, and by [`EXTRACT_TIMER`].
    pub(super) fn extractor_due(&mut self, now: Instant) {
        if self
            .exit
            .as_ref()
            .and_then(|e| e.held)
            .is_some_and(|until| now >= until)
        {
            self.end_hold();
        }
        let Some(s) = &mut self.session else { return };
        let due = matches!(&s.extraction.pending, Some((_, at)) if now >= *at);
        if !due {
            return;
        }
        let Some((found, _)) = s.extraction.pending.take() else {
            return;
        };
        match found {
            // The words show in one frame; the glow fades out over them.
            Found::Text => {
                s.extraction.shown = true;
                s.extraction.fading = s.extraction.glow.map(|_| now);
                self.show_note(ToastKind::Note, DRAG_TO_SELECT.into());
            }
            // The area goes with its glow; the next drag reads another one.
            Found::Status(status) => {
                self.cancel_scan();
                let Some(s) = &mut self.session else { return };
                s.markup.set_scan_text(false);
                let _ = s.selection.clear();
                s.extraction = Extraction::default();
                self.show_toast(status_kind(&status), status.into(), ToastOn::Bar);
            }
        }
    }

    /// Shows `text`, a message of `kind`, as the toast beside the bar `on`, replacing one
    /// showing (no second entrance is stacked: the new one comes in where the old one was);
    /// a hint beside the pointer goes. This is the overlay's one way of saying something
    /// while it stays open ([`bar_toast`]). Its steps ride the frame signal.
    pub(super) fn show_toast(&mut self, kind: ToastKind, text: Cow<'static, str>, on: ToastOn) {
        let now = Instant::now();
        let Some(s) = &mut self.session else { return };
        let text = message_text(text);
        let bar = match on {
            ToastOn::Toolbar => s.markup.shown_toolbar().map_or(s.bar.rect, |t| t.rect),
            ToastOn::Bar => s.bar.rect,
        };
        let scale = self.layout.nearest(centre_of(bar)).scale_percent;
        let measured = measure_toast_text(&self.renderer, &text, scale).unwrap_or_else(|e| {
            warn!("overlay: cannot measure the toast's text: {e}");
            ToastText::line(text.chars().count() as f32 * dip_to_px(7.5, scale) as f32)
        });
        s.toast = Some(ShownToast {
            since: now,
            kind,
            text,
            on,
            measured: (measured, scale),
            dismissed: None,
        });
        self.hide_hint();
        self.prepare_toast(now);
        self.arm_extract_timer(now);
        self.redraw();
    }

    /// Makes, before the toast's first frame, its shadow and blurred backdrop where it rests,
    /// on each window it shows on ([`prepare_toast`]): its entrance then only moves and fades
    /// pictures already made.
    fn prepare_toast(&mut self, now: Instant) {
        let Some(s) = &self.session else { return };
        let toast = session_toast(s, &self.layout, now);
        prepare_toasts(s, &mut self.windows, toast);
    }

    /// Before each frame of the overlay, at `now`: the one rule of its messages, the
    /// Windows way. A flyout, a menu or a drop-down that opens (the mode menu, More tools,
    /// a tool's or a colour's flyout, the text menu, the picker's format drop-down: the
    /// capture bar's menu or Quick markup's flyout) takes the toast's place: it fades out
    /// at once ([`snip_render::toast_motion`]). The notice (a window that hides itself
    /// from screenshots, or Window mode with no window to pick) shows while that holds and
    /// no such menu is open, and fades out while one is; another message fades it out
    /// before it comes in.
    pub(super) fn messages_give_way(&mut self, now: Instant) {
        let Some(s) = &mut self.session else { return };
        let popup = s.bar.menu_open() || (s.markup.flyout.is_some() && !s.is_picker());
        let opened = popup && !s.popup_open;
        s.popup_open = popup;
        let mut timer = false;
        if opened
            && let Some(t) = &mut s.toast
            && t.dismissed.is_none()
        {
            t.dismissed = Some(now);
            timer = true;
        }
        // What the notice says now, if anything: a window hiding itself from screenshots
        // first, for as long as the overlay shows; then Window mode with none to pick.
        let wanted = if s.is_picker() || s.is_extractor() || popup {
            None
        } else if let Some(hidden) = &s.hidden {
            Some(hidden)
        } else if s.selection.mode() == Mode::Window && !s.selection.has_windows() {
            Some(&NO_WINDOWS)
        } else {
            None
        };
        let mut prepare = false;
        match (&mut s.notice, wanted) {
            (Some(n), Some(w)) if n.says == *w && n.left.is_some() => {
                n.since = now;
                n.left = None;
                prepare = true;
            }
            // Another message (or none) is wanted: this one fades out first.
            (Some(n), _) if n.left.is_none() && wanted != Some(&n.says) => {
                n.left = Some(now);
            }
            _ => {}
        }
        // Once faded out, it is forgotten.
        if s.notice.as_ref().is_some_and(|n| {
            n.left.is_some()
                && notice_view(Some(n), s.bar.rect, s.animations, &self.layout, now).is_none()
        }) {
            s.notice = None;
        }
        if s.notice.is_none()
            && let Some(says) = wanted
        {
            let scale = self.layout.nearest(centre_of(s.bar.rect)).scale_percent;
            let says = says.clone();
            let measured =
                measure_toast_text(&self.renderer, &says.text, scale).unwrap_or_else(|e| {
                    warn!("overlay: cannot measure the notice's text: {e}");
                    ToastText::line(dip_to_px(210.0, scale) as f32)
                });
            s.notice = Some(Notice {
                says,
                since: now,
                left: None,
                measured: (measured, scale),
            });
            prepare = true;
        }
        if prepare {
            let notice = notice_view(
                s.notice.as_ref(),
                s.bar.rect,
                s.animations,
                &self.layout,
                now,
            );
            prepare_toasts(s, &mut self.windows, notice);
        }
        if timer {
            self.arm_extract_timer(now);
        }
    }

    /// [`EXTRACT_TIMER`]: what the scan found is due, the toast starts to leave, or a copy
    /// button's check goes back to Copy's glyph.
    ///
    /// The toast's step presents nothing here: the windows only go stale, and the frame
    /// loop paints it at their next frame signal, so during a drag it rides the drag's
    /// frames instead of taking one of its own (with the pointer where it was at the timer).
    pub(super) fn on_extract_timer(&mut self) {
        let now = Instant::now();
        self.extractor_due(now);
        let Some(s) = &mut self.session else {
            self.arm_extract_timer(now);
            return;
        };
        // The check's end, painted (and cross-faded) at the next frames.
        if s.copied.expire(now) {
            for w in &mut self.windows {
                w.stale = true;
            }
        }
        if let Some(t) = &s.toast
            && now.saturating_duration_since(t.since)
                >= toast_leaves(t.hold(), t.dismissed_after(), s.animations)
        {
            // It fades out over the next frames; once gone it is forgotten.
            if session_toast(s, &self.layout, now).is_none() {
                s.toast = None;
            }
            for w in &mut self.windows {
                w.stale = true;
            }
        }
        self.arm_extract_timer(now);
    }

    /// Sets [`EXTRACT_TIMER`] for the next step after `now`: what the extractor's scan found,
    /// or the toast leaving (or gone, without animations); stops it with none.
    pub(super) fn arm_extract_timer(&self, now: Instant) {
        let Some(first) = self.windows.first() else {
            return;
        };
        let next = self.session.as_ref().and_then(|s| {
            let e = &s.extraction;
            let toast = s.toast.as_ref().map(|t| {
                let (hold, dismissed) = (t.hold(), t.dismissed_after());
                (
                    t.since + toast_leaves(hold, dismissed, s.animations),
                    // While it fades out, once more when it is gone.
                    t.since + toast_gone(hold, dismissed, s.animations) + Duration::from_millis(6),
                )
            });
            let leaves = toast.map(|(l, _)| l).filter(|t| *t > now);
            let gone = toast.map(|(_, g)| g).filter(|t| *t > now);
            let check = s.copied.ends().filter(|t| *t > now);
            [
                e.pending.as_ref().map(|(_, at)| *at),
                leaves.or(gone),
                check,
            ]
            .into_iter()
            .flatten()
            .min()
        });
        match next {
            Some(at) => {
                let ms = at
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, 10_000) as u32;
                // SAFETY: our own window; no callback, so WM_TIMER is posted to it. Setting
                // it again replaces it.
                unsafe { SetTimer(Some(first.hwnd), EXTRACT_TIMER, ms, None) };
            }
            None => {
                // SAFETY: our own window; killing a timer it does not have fails harmlessly.
                let _ = unsafe { KillTimer(Some(first.hwnd), EXTRACT_TIMER) };
            }
        }
    }

    /// A click on one of the extractor's switches (`id`): it turns over for this session,
    /// and Core writes it to the settings ([`super::Overlay::take_extractor_change`]).
    pub(super) fn toggle_extractor(&mut self, id: ControlId) {
        let Some(s) = &mut self.session else { return };
        let Some(o) = s.extractor_options_mut() else {
            return;
        };
        let on = match id {
            ControlId::ExtractorAutoCopy => {
                o.auto_copy = !o.auto_copy;
                o.auto_copy
            }
            ControlId::ExtractorRemoveLineBreaks => {
                o.remove_line_breaks = !o.remove_line_breaks;
                o.remove_line_breaks
            }
            _ => return,
        };
        let updated = *o;
        self.extractor_options = updated;
        self.extractor_changed = Some(updated);
        let state = if on {
            ControlState::Checked
        } else {
            ControlState::Normal
        };
        set_state(&mut s.bar, id, state);
        self.redraw();
    }
}

/// Puts control `id` of `bar` in `state`, if the bar has it.
fn set_state(bar: &mut Bar, id: ControlId, state: ControlState) {
    if let Some(c) = bar.controls.iter_mut().find(|c| c.id == id) {
        c.state = state;
    }
}

/// Makes, before the first frame of `toast` (the toast, or the notice) of session `s`, its
/// shadow and blurred backdrop where it rests, on each of `windows` it shows on
/// ([`prepare_toast`]): its entrance then only moves and fades pictures already made.
fn prepare_toasts(s: &Session, windows: &mut [super::Window], toast: Option<BarToast<'_>>) {
    let Some(toast) = toast else {
        return;
    };
    let strip = s.markup.shown_toolbar();
    for w in windows {
        if w.monitor.bounds.intersect(&toast.area()).is_none() {
            continue;
        }
        let Some(image) = &w.image else { continue };
        let view = OverlayView {
            selection: &s.selection,
            bar: &s.bar,
            strip,
            focus: None,
            monitor: w.monitor.bounds,
            dim: dim_for_theme(s.dark),
            size_label: None,
            dark: s.dark,
            accent: s.accent,
            motion: &Motion::SETTLED,
            backdrop: &w.backdrop,
            transparency: s.transparency,
            exiting: false,
            markup: MarkupView {
                toast: Some(toast),
                ..MarkupView::default()
            },
        };
        let origin = w.monitor.bounds;
        let prepared = w.marks.target.begin().and_then(|mut p| {
            p.translate(-origin.left as f32, -origin.top as f32, |p| {
                prepare_toast(p, image, &view);
            });
            p.finish()
        });
        if let Err(e) = prepared {
            warn!("overlay: cannot prepare the toast: {e}");
        }
    }
}
