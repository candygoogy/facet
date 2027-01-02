//! Scan text, its words and redactions, and the QR chips.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Instant;

use snip_capture::{CaptureError, Frozen, Picture, Readback, start_read_without_pointer};
use snip_draw::Document;
use snip_geometry::{Layout, Point, PointF, Rect, RectF, Region, dip_to_px};
use snip_render::{
    Chip, ChipsView, ControlId, ControlState, MarkupView, TOOLBAR_GAP_DIP, TextMenuItem,
    TextMenuKind, ToastKind, place_qr_row,
};

use tracing::{info, warn};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};

use super::extractor::ToastOn;
use super::{Cancel, PendingText, Scan, Session, State};
use crate::scan_state::{self, AfterScan, QuickRedact, remove_redactions_at};
use crate::text_actions::{
    DRAG_TO_SELECT, QrClick, ScanMask, TextActions, TextState, chip_of, qr_click, qr_hidden,
    redaction_kind, status_kind,
};

/// What acknowledges an in-place copy, as long as it still belongs to this view.
pub(super) enum Confirmation {
    Caption,
    Words { extractor: bool },
    Code(ControlId),
    Colour { button: ControlId, colour: [u8; 4] },
}

/// Waiting for the clean worker owns no staging copy. Clearing this scan cancels
/// the request, just as dropping an in-flight GPU read does.
pub(super) enum ScanRead {
    Pending(Option<snip_win::Wake>),
    Staged(Readback),
}

impl ScanRead {
    fn stage(
        frozen: &Frozen,
        region: &Region,
        wake: Option<snip_win::Wake>,
    ) -> Result<Self, CaptureError> {
        let mut read = start_read_without_pointer(frozen, region)?;
        if read.off_thread()
            && let Some(wake) = wake
        {
            read.wake_with(wake);
        }
        Ok(Self::Staged(read))
    }
}

impl Scan {
    pub(super) fn begin_read(
        &mut self,
        frozen: &Frozen,
        region: Region,
        wake: Option<snip_win::Wake>,
    ) -> Result<(), CaptureError> {
        let b = region.bounds();
        let reading = if frozen.clean_pending_in(b) {
            ScanRead::Pending(wake)
        } else {
            ScanRead::stage(frozen, &region, wake)?
        };
        self.shared.origin = Some(Point {
            x: b.left,
            y: b.top,
        });
        self.region = Some(region);
        self.reading = Some(reading);
        Ok(())
    }

    pub(super) fn poll_read(
        &mut self,
        frozen: Option<&Frozen>,
    ) -> Result<Option<Picture>, CaptureError> {
        if let Some(ScanRead::Pending(wake)) = &mut self.reading {
            let frozen = frozen.ok_or(CaptureError::Unsupported)?;
            let region = self.region.as_ref().ok_or(CaptureError::Unsupported)?;
            if frozen.clean_pending_in(region.bounds()) {
                return Ok(None);
            }
            self.reading = Some(ScanRead::stage(frozen, region, wake.take())?);
        }
        match &mut self.reading {
            Some(ScanRead::Staged(read)) => read.poll(),
            _ => Ok(None),
        }
    }
}

impl State {
    /// "Scan text" was clicked: Scan text mode starts, and unless this selection's words
    /// are found or being found, its pixels are read back for the recogniser. Nothing here
    /// waits: [`State::poll_scan`] takes the pixels once the graphics card has copied them.
    pub(super) fn start_scan(&mut self) {
        if !self.text.enabled() {
            return;
        }
        let wake = self.scan_wake();
        let Some(s) = &mut self.session else { return };
        s.markup.set_scan_text(true);
        if let Some(region) = s.selection.region().cloned() {
            let found = matches!(
                self.text.state(),
                TextState::Running { .. } | TextState::Ready { .. }
            );
            let kept =
                s.scan.region.as_ref() == Some(&region) && (found || s.scan.reading.is_some());
            if kept {
                // The words kept show again, none selected.
                s.scan.shared.deselect();
            } else {
                self.text.cancel();
                s.copying_text = None;
                s.scan = s.scan.cleared();
                match s
                    .frozen
                    .as_ref()
                    .map(|f| s.scan.begin_read(f, region, wake))
                {
                    Some(Ok(())) => {
                        s.markup.set_scanning(true);
                        s.extraction.scan_started(Instant::now());
                    }
                    Some(Err(e)) => warn!("text: cannot read the selection back: {e}"),
                    None => {}
                }
            }
        }
        self.redraw();
    }

    /// What the copy thread calls once it has copied a scan's pixels out: an empty message
    /// posted to this thread, which does nothing but end the loop's wait (for the next
    /// frame, while the scan's glow animates), so that [`State::poll_scan`] takes the
    /// pixels at once. It goes to no window, so it changes nothing of theirs. None in
    /// tests, which turn the loop themselves, unless they set one.
    fn scan_wake(&self) -> Option<snip_win::Wake> {
        if let Some(wake) = &self.scan_wake {
            return Some(Arc::clone(wake));
        }
        if self.test_mode {
            return None;
        }
        // SAFETY: plain call; this is the thread whose loop polls the scan.
        let thread = unsafe { GetCurrentThreadId() };
        Some(Arc::new(move || {
            // SAFETY: plain call, allowed from any thread; to a thread gone since (or one
            // whose queue is full) it fails harmlessly, and the loop looks again anyway.
            let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
        }))
    }

    /// "Scan text" clicked in Scan text mode: the mode ends, as when a drawing tool is
    /// picked. The words (or a scan under way) stay for this selection, hidden and none
    /// selected, so Ctrl+C copies the capture again.
    pub(super) fn leave_scan_text(&mut self) {
        let Some(s) = &mut self.session else { return };
        s.copying_text = None;
        s.markup.set_scan_text(false);
        s.scan.shared.deselect();
        self.redraw();
    }

    /// The scan's pixels, once the graphics card has copied them (never waiting): what lies
    /// outside a freeform shape or between monitors turns white on the recognition worker.
    /// Its result comes back through [`State::text_done`].
    pub(super) fn poll_scan(&mut self) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| matches!(s.scan.reading, Some(ScanRead::Pending(_))))
        {
            self.take_clean();
        }
        let Some(s) = &mut self.session else { return };
        let picture = match s.scan.poll_read(s.frozen.as_ref()) {
            Ok(None) => return,
            Ok(Some(picture)) => Some(picture.bitmap),
            Err(e) => {
                warn!("text: cannot read the selection back: {e}");
                None
            }
        };
        s.scan.reading = None;
        let started = match (picture, &self.text_sink) {
            (Some(picture), Some(sink)) => {
                let mask = match s.scan.region.as_ref() {
                    Some(Region::Path(path)) => ScanMask::Freeform(path.clone()),
                    // A rectangle wholly on one monitor is already opaque from readback.
                    Some(Region::Rect(r))
                        if self
                            .layout
                            .monitors()
                            .iter()
                            .any(|m| m.bounds.intersect(r) == Some(*r)) =>
                    {
                        ScanMask::Opaque
                    }
                    _ => ScanMask::CheckAlpha,
                };
                // The Text extractor reads no QR codes.
                self.text
                    .start_selection(picture, mask, !s.is_extractor(), sink)
                    .is_some()
            }
            _ => false,
        };
        if started {
            return;
        }
        s.markup.set_scanning(false);
        s.extraction.scan_ended(Instant::now(), s.animations);
        // Nothing comes for the Text extractor's glow to wait for.
        s.extraction.glow = None;
        // A recognition thread that could not start says so, out of the bar it was asked
        // from.
        let on = scan_toast_on(s.is_extractor());
        match self.text.status() {
            Some(status) => self.show_toast(status_kind(&status), status.into(), on),
            None => self.redraw(),
        }
    }

    /// Keep the worker's filtered result only when it belongs to the running scan.
    pub(super) fn text_done(&mut self, done: snip_ocr::Done) {
        let running =
            matches!(self.text.state(), TextState::Running { token } if *token == done.token);
        if !running {
            // Of an older or cancelled scan: dropped. The codes of the scan shown, read
            // after its words: their chips come now, with nothing said.
            if self.session.is_some() && self.text.late_codes(done) {
                self.make_chips();
                self.redraw();
            }
            return;
        }
        let Some(s) = &mut self.session else {
            self.text.cancel();
            return;
        };
        self.text.finish(done);
        s.scan.words =
            matches!(self.text.state(), TextState::Ready { text, .. } if !text.is_empty());
        s.markup.set_scanning(false);
        s.extraction.scan_ended(Instant::now(), s.animations);
        if s.is_extractor() {
            self.extracted();
            return;
        }
        self.make_chips();
        let Some(s) = &mut self.session else { return };
        // The e2e harness waits for this line; a count only, no text.
        info!(qr_chips = s.scan.chips.len(), "overlay: scan done");
        match s.scan.shared.scan_done(&self.text, s.markup.scan_text_on()) {
            AfterScan::Redact => self.apply_quick_redact(),
            AfterScan::Status(status) => {
                self.show_toast(status_kind(&status), status.into(), ToastOn::Toolbar);
            }
            AfterScan::Hint => self.show_note(ToastKind::Note, DRAG_TO_SELECT.into()),
            AfterScan::Quiet => self.redraw(),
        }
    }

    /// A scan survives drawing, undo and redo. Refresh before hit testing and
    /// painting, only when its visible chips could have changed.
    pub(super) fn refresh_chips(&mut self) {
        if let Some(s) = &self.session
            && s.markup.scan_text_on()
            && !self.text.qr().is_empty()
            && s.scan.chips_for != Some(self.text.codes_key(&s.markup.doc))
        {
            self.make_chips();
        }
    }

    /// Gives each QR code found its chip, words or not, in a row by the toolbar.
    fn make_chips(&mut self) {
        let Some(s) = &mut self.session else { return };
        s.scan.chips_for = Some(self.text.codes_key(&s.markup.doc));
        (s.scan.chips, s.scan.codes) = s
            .scan
            .shared
            .origin
            .map(|origin| {
                let hidden = self.text.hidden_codes(&s.markup.doc, origin);
                qr_chips(self.text.qr(), origin, &self.layout, &hidden)
            })
            .unwrap_or_default();
        place_chips(s, &self.layout);
        s.scan.chip_over = None;
        s.scan.shared.chip_hover = None;
        prepare_chips(s, &mut self.windows);
        if matches!(s.tip.over, Some(super::TipTarget::Chip(_))) {
            self.track_tip(None);
        }
    }

    /// Drops the selection's words and a scan under way, its pixels still coming or its
    /// result still to come.
    pub(super) fn cancel_scan(&mut self) {
        self.text.cancel();
        let Some(s) = &mut self.session else { return };
        s.copying_text = None;
        s.scan = s.scan.cleared();
        s.markup.set_scanning(false);
        s.extraction.scan_ended(Instant::now(), s.animations);
    }

    /// A press (`start`) or a drag to `p` in Scan text mode: the press selects the word
    /// under it (none off the words); the drag selects the words from the press's to the
    /// pointer's, in reading order.
    pub(super) fn select_words(&mut self, p: Point, start: bool) {
        let Some(s) = &mut self.session else { return };
        if s.scan
            .shared
            .select_words(&self.text, crate::markup::centre(p), start)
        {
            self.redraw();
        }
    }

    /// Ctrl+A in Scan text mode: every word is selected.
    pub(super) fn select_all_words(&mut self) {
        let Some(s) = &mut self.session else { return };
        if s.scan.shared.select_all_words(&self.text) {
            self.redraw();
        }
    }

    /// Ctrl+C or "Copy selected text": the selected words go to the clipboard as text,
    /// those under a redaction as `[REDACTED]`; the overlay stays.
    pub(super) fn copy_selected_text(&mut self) {
        let Some(s) = &self.session else { return };
        if let Some(copied) = s.scan.shared.selected_text(&self.text, &s.markup.doc) {
            self.copy_words(&copied);
        }
    }

    /// "Copy all text": every word goes to the clipboard as text; the overlay stays. With
    /// none, the scan's status shows instead.
    pub(super) fn copy_all_text(&mut self) {
        let Some(s) = &self.session else { return };
        match s.scan.shared.all_text(&self.text, &s.markup.doc) {
            Some(Ok(all)) => self.copy_words(&all),
            Some(Err(status)) => {
                let on = scan_toast_on(s.is_extractor());
                self.show_toast(status_kind(&status), status.into(), on);
            }
            None => {}
        }
    }

    /// A right-click at `p` in Scan text mode, inside the selection: on a redaction it opens
    /// the text menu with Remove redaction; on a recognised word, with Copy text, Select all
    /// and Redact text, that word selected first unless it already is. In the Text extractor,
    /// once its words show, it only copies. False elsewhere: the right-click starts over as
    /// usual.
    pub(super) fn open_text_menu(&mut self, p: Point) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        let inside = s
            .scan
            .region
            .as_ref()
            .is_some_and(|r| s.selection.region() == Some(r) && region_contains(r, p));
        let extractor = s.is_extractor();
        if !s.markup.scan_text_on() || !inside || (extractor && !s.extraction.shown) {
            return false;
        }
        let Some(kind) =
            s.scan
                .shared
                .open_menu(&self.text, &s.markup.doc, crate::markup::centre(p))
        else {
            return false;
        };
        // The picture never leaves the Text extractor: nothing in it to redact.
        let kind = if extractor {
            TextMenuKind::CopyOnly
        } else {
            kind
        };
        s.start_over = None;
        s.markup.open_text_menu(kind, p, &self.layout);
        self.hide_hint();
        self.redraw();
        true
    }

    /// A click on the text menu's `item`, the menu already closed.
    pub(super) fn text_menu_item(&mut self, item: TextMenuItem) {
        match item {
            TextMenuItem::CopyText => self.copy_selected_text(),
            TextMenuItem::SelectAll => self.select_all_words(),
            TextMenuItem::RedactText => self.redact_selected_text(),
            TextMenuItem::RemoveRedaction => {
                let at = self
                    .session
                    .as_mut()
                    .and_then(|s| s.scan.shared.menu_at.take());
                if let Some(at) = at {
                    self.edit_redactions(|_, doc, _| remove_redactions_at(doc, at).into());
                }
            }
        }
        self.redraw();
    }

    /// "Quick redact": with the selection's words in, their email addresses and phone
    /// numbers are covered at once (as the session's options say). A scan under way covers
    /// them when its result comes; with none, one starts first. A failed scan says why.
    pub(super) fn quick_redact(&mut self) {
        let Some(s) = &mut self.session else { return };
        let reading = s.scan.reading.is_some();
        match s.scan.shared.quick_redact(&self.text, reading) {
            QuickRedact::Now => self.apply_quick_redact(),
            QuickRedact::Waits => {}
            QuickRedact::Fails(message) => self.show_note(status_kind(&message), message.into()),
            QuickRedact::Scan => {
                self.start_scan();
                let Some(s) = &mut self.session else { return };
                let started = s.scan.reading.is_some()
                    || matches!(self.text.state(), TextState::Running { .. });
                s.scan.shared.redact_when_ready = started;
            }
        }
    }

    /// Quick redact on the words found, its message in a toast. No word stays
    /// selected, so Ctrl+C copies the redacted capture.
    fn apply_quick_redact(&mut self) {
        let Some(s) = &mut self.session else { return };
        s.scan.shared.deselect();
        let opts = s.markup.redact_options();
        self.edit_redactions(|text, doc, origin| text.quick_redact(doc, origin, opts).into());
    }

    /// Runs `edit` on the drawing with the scan's words and where their picture's top-left
    /// lies on the desktop (0, 0 with no scan: then there are no words either); what it
    /// changed repaints and its message shows in a toast.
    pub(super) fn edit_redactions(
        &mut self,
        edit: impl FnOnce(&TextActions, &mut Document, PointF) -> Cow<'static, str>,
    ) {
        let Some(s) = &mut self.session else { return };
        let at = s.scan.shared.drawing_origin();
        let text = &self.text;
        let (said, effect) = s.markup.edit_drawing(|doc| edit(text, doc, at));
        self.drawn(effect, true);
        self.show_note(redaction_kind(&said, Some(&self.uia)), said);
    }

    /// The text menu's "Redact text": a box over each line of the selected words, one undo
    /// step. The words are then no longer selected, so Ctrl+C copies the redacted capture.
    fn redact_selected_text(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some(range) = s.scan.shared.deselect() else {
            return;
        };
        self.edit_redactions(|text, doc, origin| text.redact_selection(doc, origin, range).into());
    }

    /// A click on QR chip button `id`. Copy puts what the code says on the clipboard (an
    /// email's or a phone number's without its scheme) and says so in a toast. The
    /// primary button (Open link, Send email, Call phone number) hands the code's text to
    /// Windows, then the overlay closes as with Esc: a topmost full-screen overlay would
    /// hide the program that opens.
    pub(super) fn click_chip(&mut self, id: ControlId) {
        let hidden = self
            .session
            .as_ref()
            .and_then(|s| Some(self.text.hidden_codes(&s.markup.doc, s.scan.shared.origin?)))
            .unwrap_or_default();
        match qr_click(self.text.qr(), id, &hidden) {
            // The chip shows what it copies: its copy button confirms it with the check.
            Some(QrClick::Copy(text)) => {
                self.copy_in_place(&text, Confirmation::Code(id));
                self.redraw();
            }
            Some(QrClick::Open(address)) => {
                if (self.open_address)(&address) {
                    self.cancel_by(Cancel::LinkOpened);
                } else {
                    self.redraw();
                }
            }
            None => self.redraw(),
        }
    }

    /// Puts `text` on the clipboard and says so in a toast; as one line in the Text
    /// extractor with "Remove line breaks" on.
    fn copy_words(&mut self, text: &str) {
        let options = self.session.as_ref().and_then(Session::extractor_options);
        let text = match options {
            Some(o) => o.copied(text),
            None => Cow::Borrowed(text),
        };
        self.copy_in_place(
            &text,
            Confirmation::Words {
                extractor: options.is_some(),
            },
        );
    }

    pub(super) fn copy_in_place(&mut self, text: &str, feedback: Confirmation) {
        let wake = self.scan_wake();
        let Some(s) = &mut self.session else { return };
        s.copying_text = Some(PendingText::ask(self.copy_text, text, feedback, wake));
        // A stand-in or an immediate failure can already have answered.
        self.poll_text_copy();
    }

    pub(super) fn poll_text_copy(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some((ended, feedback)) = PendingText::take(&mut s.copying_text) else {
            return;
        };
        if ended == crate::app::CopyEnd::Newer {
            return;
        }
        let ok = ended == crate::app::CopyEnd::Copied;
        // This copy takes the message away that an earlier one failed.
        if ok
            && let Some(t) = &mut s.toast
            && t.text == crate::record_flow::COPY_FAILED_TITLE
            && t.dismissed.is_none()
        {
            let now = Instant::now();
            t.dismissed = Some(now);
            self.arm_extract_timer(now);
            self.redraw();
        }
        let Some(s) = &mut self.session else { return };
        let failed = |this: &mut Self, on| {
            this.show_toast(
                ToastKind::Problem,
                crate::record_flow::COPY_FAILED_TITLE.into(),
                on,
            );
        };
        let button = match feedback {
            Confirmation::Caption => {
                if ok {
                    let effect = s.markup.caption_copied();
                    self.drawn(effect, false);
                } else if s.markup.editing_label() {
                    failed(self, ToastOn::Toolbar);
                }
                return;
            }
            Confirmation::Words { extractor } => {
                if extractor == s.is_extractor()
                    && !s.is_picker()
                    && (extractor || s.markup.scan_text_on())
                {
                    if ok {
                        self.show_note(ToastKind::Done, snip_text::QR_TEXT_COPIED.into());
                    } else {
                        failed(self, scan_toast_on(extractor));
                    }
                }
                return;
            }
            Confirmation::Code(id) if shown_chips(s).iter().any(|c| c.copy.id == id) => {
                if !ok {
                    s.copied.clear();
                    let on = scan_toast_on(s.is_extractor());
                    failed(self, on);
                    return;
                }
                id
            }
            Confirmation::Colour { button, colour }
                if s.picker()
                    .is_some_and(|p| p.color == colour && p.format.value_id() == button) =>
            {
                if !ok {
                    s.copied.clear();
                    failed(self, ToastOn::Bar);
                    return;
                }
                button
            }
            _ => return,
        };
        let now = Instant::now();
        s.copied.copied(button, now);
        self.arm_extract_timer(now);
        self.redraw();
    }

    /// Shows `text`, a text feature's message of `kind`, as the toast beside the bar the
    /// text tools belong to ([`State::show_toast`]): the Text extractor's capture bar, or
    /// Quick markup's toolbar. Every message of the text features shows this one way.
    pub(super) fn show_note(&mut self, kind: ToastKind, text: Cow<'static, str>) {
        let on = scan_toast_on(self.session.as_ref().is_some_and(Session::is_extractor));
        self.show_toast(kind, text, on);
    }
}

/// The bar a text feature's toast sits beside: the Text extractor's capture bar, or Quick
/// markup's toolbar that holds Scan text.
fn scan_toast_on(extractor: bool) -> ToastOn {
    if extractor {
        ToastOn::Bar
    } else {
        ToastOn::Toolbar
    }
}

/// The chips of the QR codes `hits` (in the pixels of a picture whose top-left is at
/// `origin`), at most 255, laid out at the scale of each code's monitor ([`place_chips`]
/// places them), and their codes on the screen. An email's or a phone number's label
/// leaves out its scheme. None for the codes under a hiding object of the drawing
/// (`hidden`, [`TextActions::hidden_codes`]): what the user hid shows in no chip.
fn qr_chips(
    hits: &[snip_ocr::QrHit],
    origin: Point,
    layout: &Layout,
    hidden: &[RectF],
) -> (Vec<Chip>, Vec<Rect>) {
    (0..u8::MAX)
        .zip(hits)
        .filter(|(_, hit)| !qr_hidden(hit, hidden))
        .map(|(index, hit)| {
            let code = hit.rect.translate(origin.x, origin.y);
            let monitor = layout.nearest(code.centre());
            let chip = chip_of(hit, code, monitor.bounds, monitor.scale_percent, index);
            (chip, code)
        })
        .unzip()
}

/// Lines session `s`'s QR chips up by its toolbar ([`place_qr_row`]), on the toolbar's
/// monitor, outside the selection: a chip under its code was cut off when the selection
/// held only the code. Nothing to do without a toolbar shown.
pub(super) fn place_chips(s: &mut Session, layout: &Layout) {
    let (Some(bar), Some(region)) = (s.markup.shown_toolbar(), &s.scan.region) else {
        return;
    };
    if s.scan.chips.is_empty() {
        return;
    }
    let selection = region.bounds();
    let monitor = layout.nearest(bar.rect.centre());
    let gap = dip_to_px(TOOLBAR_GAP_DIP, monitor.scale_percent);
    place_qr_row(&mut s.scan.chips, bar.rect, selection, monitor.bounds, gap);
}

/// Makes, before the first frame of session `s`'s QR chips, what their fade in needs on
/// each of `windows` they show on ([`snip_render::prepare_chips`]): their frames then only
/// paint pictures already made.
fn prepare_chips(s: &Session, windows: &mut [super::Window]) {
    let chips = shown_chips(s);
    let Some(area) = chips.iter().map(|c| c.rect).reduce(|a, b| a.union(&b)) else {
        return;
    };
    super::prepare_on(
        s,
        windows,
        area,
        s.markup.shown_toolbar(),
        MarkupView {
            chips: Some(ChipsView {
                chips,
                hovered: None,
                outline: None,
            }),
            ..MarkupView::default()
        },
        "QR chips",
        snip_render::prepare_chips,
    );
}

/// The code of the QR chip under the pointer, while the chips show: it is outlined.
pub(super) fn qr_outline(s: &Session) -> Option<Rect> {
    s.scan
        .chip_over
        .filter(|_| !shown_chips(s).is_empty())
        .and_then(|i| s.scan.codes.get(i).copied())
}

/// The QR chips session `s` shows: in Scan text mode only, never over the colour picker.
pub(super) fn shown_chips(s: &Session) -> &[Chip] {
    if s.markup.scan_text_on() && !s.is_picker() {
        &s.scan.chips
    } else {
        &[]
    }
}

/// The QR chip under `p` (the last painted, on top, first), and its button there if any.
pub(super) fn chip_at(s: &Session, p: Point) -> Option<(&Chip, Option<ControlId>)> {
    scan_state::chip_at(shown_chips(s), p)
}

/// Shows QR chip button `id` in `state` (pressed, or at rest).
pub(super) fn chip_look(s: &mut Session, id: ControlId, state: ControlState) {
    scan_state::chip_look(&mut s.scan.chips, id, state);
}

/// Whether `p` lies inside `region`.
fn region_contains(region: &Region, p: Point) -> bool {
    match region {
        Region::Rect(r) => r.contains(p),
        Region::Path(path) => path.contains(p),
    }
}
