//! Scan text, its chips and its copies.

use super::*;

/// The number of the QR code chip `c` is for.
fn chip_index(c: &Chip) -> usize {
    match c.copy.id {
        ControlId::QrCopy(i) => usize::from(i),
        _ => usize::MAX,
    }
}

/// Scan text on the editor's picture. The words themselves are the
/// window's [`TextActions`]'.
#[derive(Default)]
pub(super) struct Scan {
    /// The part of the picture read (picture pixels): the crop then, or all of it.
    part: Option<Rect>,
    /// What the overlay's scan keeps too: the part's origin, the words selected, the chip
    /// hovered, a Quick redact waiting.
    pub(super) shared: ScanState,
    /// The chips of the QR codes found, in window pixels, placed for [`Scan::chips_for`].
    pub(super) chips: Vec<Chip>,
    /// Retry placement when a notice or zoom badge frees space for the stack.
    pub(super) chips_overflow: bool,
    /// Reused across pans and zoom steps. Codes first, then the words.
    obstacles: Vec<Rect>,
    /// The codes that have a chip (none under a hiding object), in window pixels, in the
    /// chips' order.
    shown_codes: Vec<Rect>,
    /// The view the chips were placed for ([`State::chips_key`]).
    pub(super) chips_for: Option<u64>,
    /// The chip button the main button went down on; it acts on release over it.
    pub(super) chip_press: Option<ControlId>,
}

impl State {
    /// "Scan text" was clicked: Scan text mode starts, and unless the picture's words (as
    /// cropped now) are found or being found, that part of the picture goes to the
    /// recogniser. It is in memory already: nothing is read back.
    pub(super) fn start_scan(&mut self) {
        if !self.text.enabled() {
            return;
        }
        self.markup.set_scan_text(true);
        let part = self.markup.doc.crop().unwrap_or_else(|| self.full());
        let found = matches!(
            self.text.state(),
            TextState::Running { .. } | TextState::Ready { .. }
        );
        if found && self.scan.part == Some(part) {
            // The words kept show again, none selected.
            self.scan.shared.deselect();
            return;
        }
        self.cancel_scan();
        let full = self.full();
        if part.is_empty() || part.intersect(&full) != Some(part) {
            warn!("text: the crop lies outside the picture");
            return;
        }
        self.scan.part = Some(part);
        self.scan.shared.origin = Some(Point {
            x: part.left,
            y: part.top,
        });
        let sink = self.text_sink();
        // The recognition thread crops and prepares transparent pixels ([`snip_ocr::Job::part`]).
        let crop = (part != full).then_some(part);
        if self
            .text
            .start_shared(Arc::clone(&self.picture), crop, &sink)
            .is_some()
        {
            self.markup.set_scanning(true);
            self.start_scan_glow();
        } else if let Some(status) = self.text.status() {
            // The recognition thread could not start.
            self.show_toast(status_kind(&status), status.into());
        }
    }

    /// "Scan text" clicked in Scan text mode: the mode ends, as when a drawing tool is
    /// picked. The words (or a scan under way) stay for this part, hidden and none
    /// selected, so Ctrl+C copies the picture again.
    pub(super) fn leave_scan_text(&mut self) {
        self.dismiss_scan_feedback();
        self.markup.set_scan_text(false);
        self.scan.shared.deselect();
    }

    /// A recognition's result: kept only when it belongs to the scan running.
    /// Words get a selection hint. A QR chip speaks for itself.
    pub(super) fn text_done(&mut self, mut done: Done) {
        let running =
            matches!(self.text.state(), TextState::Running { token } if *token == done.token);
        // Assign button IDs in reading order so grouped chips still act on their own code.
        done.qr
            .sort_unstable_by_key(|hit| (hit.rect.top, hit.rect.left));
        if !running {
            // Of an older or cancelled scan: dropped. The codes of the scan shown, read
            // after its words: their chips come now, with nothing said.
            if self.text.late_codes(done) {
                self.scan.chips_for = None;
                self.prepare_chips();
            }
            return;
        }
        self.text.finish(done);
        self.markup.set_scanning(false);
        self.end_scan_glow();
        self.scan.chips_for = None;
        let after = self
            .scan
            .shared
            .scan_done(&self.text, self.markup.scan_text_on());
        // Snipping Tool reference §7: QRCodeScanCompletedWithResults is for Narrator.
        // §5: keep TextActionsScansCompletedWithoutResults for an empty combined scan
        // and OcrScanNoTextDetected for text alone. Never suppress a recognition error.
        let qr_only = matches!(self.text.state(), TextState::Ready { text, qr, .. }
            if !qr.is_empty() && text.is_empty());
        let after = match after {
            AfterScan::Status(_) if qr_only => AfterScan::Quiet,
            other => other,
        };
        match after {
            AfterScan::Redact => self.apply_quick_redact(),
            AfterScan::Status(status) => {
                self.show_toast(status_kind(&status), status.into());
            }
            AfterScan::Hint => self.show_toast(ToastKind::Note, DRAG_TO_SELECT.into()),
            AfterScan::Quiet => {}
        }
        self.prepare_chips();
    }

    /// Places the QR chips just found and makes what their fade in needs (their shadows
    /// and the layer they fade in) before their first frame, painting nothing: their frames
    /// then only paint.
    fn prepare_chips(&mut self) {
        self.place_chips();
        if !self.chips_shown() || self.scan.chips.is_empty() {
            return;
        }
        let Some(target) = self.target.as_mut() else {
            return;
        };
        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale);
        let (dark, accent, backdrop) = (self.dark, self.accent, &self.backdrop);
        let chips = &self.scan.chips;
        let prepared = target.begin().and_then(|mut p| {
            // Each once at its place, fully transparent: nothing shows.
            for c in chips {
                p.clip(RectF::from(c.rect.grow(reach)), |p| {
                    p.opacity_within(chip_layer(c, reach), 0.0, |p| {
                        paint_chip_with(p, c, None, dark, accent, backdrop, &[]);
                    });
                });
            }
            p.finish()
        });
        if let Err(e) = prepared {
            warn!("editor: cannot prepare the QR chips: {e}");
        }
    }

    /// Drops the picture's words, its chips and a scan under way, whose result is then
    /// dropped when it comes.
    pub(super) fn cancel_scan(&mut self) {
        self.dismiss_scan_feedback();
        self.text.cancel();
        self.scan = Scan {
            shared: self.scan.shared.cleared(),
            ..Scan::default()
        };
        self.markup.set_scanning(false);
        self.end_scan_glow();
    }

    /// [`State::cancel_scan`], and Scan text mode ends.
    pub(super) fn drop_scan(&mut self) {
        self.cancel_scan();
        self.markup.set_scan_text(false);
    }

    /// The words that show, and where their part's top-left lies (picture pixels): in
    /// Scan text mode only, outside the crop tool.
    pub(super) fn shown_words(&self) -> Option<(&Arc<Recognised>, &Arc<WordLines>, Point)> {
        if !self.markup.scan_text_on() || self.crop.is_some() {
            return None;
        }
        match (self.text.state(), self.scan.shared.origin) {
            (TextState::Ready { text, lines, .. }, Some(origin)) if !text.is_empty() => {
                Some((text, lines, origin))
            }
            _ => None,
        }
    }

    /// The highlights that show ([`State::shown_words`]), shared, for their fades.
    pub(super) fn shown_highlights(&self) -> Option<Highlights> {
        let (text, lines, origin) = self.shown_words()?;
        Some(Highlights {
            words: Arc::clone(text),
            lines: Arc::clone(lines),
            selected: self.scan.shared.selected,
            hovered: self.scan.shared.hovered,
            origin,
        })
    }

    /// Where highlights `h` paint, in window pixels: round all their words, in the canvas.
    pub(super) fn highlights_area(&self, h: &Highlights) -> Option<Rect> {
        let r = self.words_view(h.origin).to_target(h.lines.area()?);
        r.grow(TEXT_LAYER_REACH_PX + 1).intersect(&self.canvas())
    }

    /// A press (`start`) or a drag to `p` in Scan text mode: the press selects the word
    /// under it (none off the words); the drag selects the words from the press's to the
    /// pointer's, in reading order.
    pub(super) fn select_words(&mut self, p: Point, start: bool) {
        let at = self.picture_at(p);
        self.scan.shared.select_words(&self.text, at, start);
    }

    /// Ctrl+A in Scan text mode: every word is selected.
    pub(super) fn select_all_words(&mut self) {
        self.scan.shared.select_all_words(&self.text);
    }

    /// Ctrl+C or "Copy selected text": the selected words go to the clipboard as text,
    /// those under a redaction as `[REDACTED]`.
    pub(super) fn copy_selected_text(&mut self) {
        if let Some(copied) = self.scan.shared.selected_text(&self.text, &self.markup.doc) {
            self.copy_words(&copied);
        }
    }

    /// "Copy all text": every word goes to the clipboard as text. With none, the scan's
    /// status shows instead.
    pub(super) fn copy_all_text(&mut self) {
        match self.scan.shared.all_text(&self.text, &self.markup.doc) {
            Some(Ok(all)) => self.copy_words(&all),
            Some(Err(status)) => self.show_toast(status_kind(&status), status.into()),
            None => {}
        }
    }

    /// Puts `text` on the clipboard, and the notice says so: "Text copied", as for a QR
    /// code's, so it tells from a copy of the picture.
    pub(super) fn copy_words(&mut self, text: &str) {
        self.ask_text_copy(text, CopyConfirmation::Words);
    }

    /// The clipboard owner may have to retry. Keep the ticket of the edit
    /// waiting at the click so a later success cannot cancel a newer edit.
    pub(super) fn ask_text_copy(&mut self, text: &str, feedback: CopyConfirmation) {
        let answers = Arc::clone(&self.answers);
        let hwnd = self.hwnd.0 as isize;
        // A newer copy supersedes any earlier manual picture copy's notice.
        self.picture_notice = None;
        self.text_feedback = Some(feedback);
        self.copying_text = Some(PendingText::ask(
            self.copy_text,
            text,
            self.auto_ticket,
            Some(Arc::new(move || answers.wake(hwnd))),
        ));
        // The queue may already have refused it, or a test answered inline.
        self.poll_text_copy();
    }

    pub(super) fn poll_text_copy(&mut self) {
        let Some((ended, ticket)) = PendingText::take(&mut self.copying_text) else {
            return;
        };
        let feedback = self.text_feedback.take();
        if ended == CopyEnd::Newer {
            return;
        }
        if ended == CopyEnd::Failed {
            let live = match feedback {
                Some(CopyConfirmation::Caption) => self.markup.editing_label(),
                Some(CopyConfirmation::Words) => self.markup.scan_text_on(),
                Some(CopyConfirmation::Code(id)) => {
                    self.shown_chips().iter().any(|c| c.copy.id == id)
                }
                Some(CopyConfirmation::Colour { button, colour }) => {
                    self.picker.is_some()
                        && self.picked == colour
                        && self.picker_format.value_id() == button
                }
                None => false,
            };
            if live {
                self.copied.clear();
                self.show_toast(
                    ToastKind::Problem,
                    crate::record_flow::COPY_FAILED_TITLE.into(),
                );
            }
            return;
        }
        self.text_copied();
        if ticket == self.auto_ticket {
            self.cancel_pending_picture();
            if matches!(feedback, Some(CopyConfirmation::Caption)) {
                self.auto.copied_by_hand();
            }
        }
        match feedback {
            Some(CopyConfirmation::Caption) => {
                self.markup.caption_copied();
            }
            Some(CopyConfirmation::Words) if self.markup.scan_text_on() => {
                self.show_toast(ToastKind::Done, QR_TEXT_COPIED.into());
            }
            Some(CopyConfirmation::Code(id))
                if self.shown_chips().iter().any(|c| c.copy.id == id) =>
            {
                self.confirm_copy(id);
            }
            Some(CopyConfirmation::Colour { button, colour })
                if self.picker.is_some()
                    && self.picked == colour
                    && self.picker_format.value_id() == button =>
            {
                info!("editor: colour value copied");
                self.confirm_copy(button);
            }
            _ => {}
        }
    }

    /// The requested copy still goes ahead. Drop its reply when this
    /// window closes or a manual picture takes its place.
    pub(super) fn forget_text_reply(&mut self) {
        self.copying_text = None;
        self.text_feedback = None;
    }

    pub(super) fn dismiss_scan_feedback(&mut self) {
        if matches!(
            self.text_feedback,
            Some(CopyConfirmation::Words | CopyConfirmation::Code(_))
        ) {
            self.text_feedback = None;
        }
    }

    /// A right-click at `p` on the picture in Scan text mode: on a redaction it opens the
    /// text menu with Remove redaction; on a recognised word, with Copy text, Select all
    /// and Redact text, that word selected first unless it already is. False elsewhere:
    /// the editor's own menu opens.
    pub(super) fn open_text_menu(&mut self, p: Point) -> bool {
        if !self.markup.scan_text_on() {
            return false;
        }
        let at = self.picture_at(p);
        let Some(kind) = self.scan.shared.open_menu(&self.text, &self.markup.doc, at) else {
            return false;
        };
        self.markup.open_text_menu(kind, p, &self.layout);
        true
    }

    /// A click on the text menu's `item`, the menu already closed.
    pub(super) fn text_menu_item(&mut self, item: TextMenuItem) {
        match item {
            TextMenuItem::CopyText => self.copy_selected_text(),
            TextMenuItem::SelectAll => self.select_all_words(),
            TextMenuItem::RedactText => self.redact_selected_text(),
            TextMenuItem::RemoveRedaction => {
                if let Some(at) = self.scan.shared.menu_at.take() {
                    self.edit_redactions(|_, doc, _| remove_redactions_at(doc, at).into());
                }
            }
        }
    }

    /// "Quick redact": with the picture's words in, their email addresses and phone numbers
    /// are covered at once (as the session's options say). A scan under way covers them
    /// when its result comes; with none, one starts first. A failed scan says why.
    pub(super) fn quick_redact(&mut self) {
        // The picture is in memory: nothing is ever on its way to the recogniser.
        match self.scan.shared.quick_redact(&self.text, false) {
            QuickRedact::Now => self.apply_quick_redact(),
            QuickRedact::Waits => {}
            QuickRedact::Fails(message) => {
                self.show_toast(status_kind(&message), message.into());
            }
            QuickRedact::Scan => {
                self.start_scan();
                self.scan.shared.redact_when_ready =
                    matches!(self.text.state(), TextState::Running { .. });
            }
        }
    }

    /// Quick redact on the words found, its message in the notice. No word stays selected,
    /// so Ctrl+C copies the redacted picture.
    fn apply_quick_redact(&mut self) {
        self.scan.shared.deselect();
        let opts = self.markup.redact_options();
        self.edit_redactions(|text, doc, origin| text.quick_redact(doc, origin, opts).into());
    }

    /// Runs `edit` on the drawing with the scan's words and where their part's top-left lies
    /// in the picture (0, 0 with no scan: then there are no words either); what it changed
    /// repaints and its message shows in the notice.
    pub(super) fn edit_redactions(
        &mut self,
        edit: impl FnOnce(&TextActions, &mut snip_draw::Document, PointF) -> Cow<'static, str>,
    ) {
        let at = self.scan.shared.drawing_origin();
        let text = &self.text;
        let (said, effect) = self.markup.edit_drawing(|doc| edit(text, doc, at));
        self.auto.note(effect);
        self.show_toast(redaction_kind(&said, self.automation.as_deref()), said);
    }

    /// The text menu's "Redact text": a box over each line of the selected words, one undo
    /// step. The words are then no longer selected, so Ctrl+C copies the redacted picture.
    fn redact_selected_text(&mut self) {
        let Some(range) = self.scan.shared.deselect() else {
            return;
        };
        self.edit_redactions(|text, doc, origin| text.redact_selection(doc, origin, range).into());
    }

    /// A click on QR chip button `id`. Copy puts what the code says on the clipboard and
    /// the notice says so; the primary button (Open link, Send email, Call phone number)
    /// hands the code's text to Windows. The editor stays open: it is a normal window, and
    /// the program that opens comes in front of it.
    pub(super) fn click_chip(&mut self, id: ControlId) {
        let hidden = self.hidden_rects();
        match qr_click(self.text.qr(), id, &hidden) {
            Some(QrClick::Copy(text)) => self.ask_text_copy(&text, CopyConfirmation::Code(id)),
            Some(QrClick::Open(address)) => {
                (self.open_address)(&address);
            }
            None => {}
        }
    }

    /// What hides the read picture's codes, in its pixels ([`TextActions::hidden_codes`]);
    /// none before a scan.
    fn hidden_rects(&self) -> Vec<RectF> {
        self.scan
            .shared
            .origin
            .map(|origin| self.text.hidden_codes(&self.markup.doc, origin))
            .unwrap_or_default()
    }

    /// What the chips' places depend on: the view, the canvas, the scale and which codes
    /// the drawing hides.
    fn chips_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let v = self.view();
        (
            v.scale.to_bits(),
            v.offset.x.to_bits(),
            v.offset.y.to_bits(),
        )
            .hash(&mut h);
        // Hover and selection change the highlights, never the positions of words.
        (self.canvas(), self.scale).hash(&mut h);
        self.text.codes_key(&self.markup.doc).hash(&mut h);
        h.finish()
    }

    /// The editor can use the canvas around the picture. Only rebuild labels and
    /// buttons on a new result or DPI change, and reuse the buffers while panning.
    pub(super) fn place_chips(&mut self) {
        let Some(origin) = self
            .scan
            .shared
            .origin
            .filter(|_| !self.text.qr().is_empty())
        else {
            self.scan.chips.clear();
            return;
        };
        let key = self.chips_key();
        if self.scan.chips_for == Some(key) {
            return;
        }
        self.scan.chips_for = Some(key);
        let view = self.words_view(origin);
        let picture = self.on_screen(self.visible()).whole_pixels();
        let canvas = self.canvas();
        let notice = self.toast_shown().map(|t| t.rest);
        let zoom = self.zoom_chip.as_ref().map(|t| t.rect);
        let hits = self.text.qr();
        let mut obstacles = std::mem::take(&mut self.scan.obstacles);
        obstacles.clear();
        obstacles.extend(hits.iter().map(|hit| {
            self.on_screen(hit.rect.translate(origin.x, origin.y))
                .whole_pixels()
        }));
        if let TextState::Ready { text, .. } = self.text.state() {
            obstacles.extend(
                text.lines
                    .iter()
                    .flat_map(|line| line.words.iter().map(|word| view.to_target(word.rect))),
            );
        }
        let hidden = self.hidden_rects();
        let scan = &mut self.scan;
        scan.obstacles = obstacles;
        let (codes, words) = scan.obstacles.split_at(hits.len());
        // The codes under a hiding object of the drawing get no chip: what the user hid
        // shows in none. Rebuilt when that changes ([`State::chips_key`]).
        let shown: Vec<bool> = hits.iter().map(|hit| !qr_hidden(hit, &hidden)).collect();
        let kept = |i: usize| shown.get(i).copied().unwrap_or(false);
        let changed = scan.chips.len() != shown.iter().filter(|s| **s).count()
            || scan
                .chips
                .first()
                .is_some_and(|chip| chip.scale_percent != self.scale)
            || scan.chips.iter().any(|c| !kept(chip_index(c)));
        if changed {
            scan.chips = (0..u8::MAX)
                .zip(hits)
                .filter(|(index, _)| kept(usize::from(*index)))
                .map(|(index, hit)| {
                    chip_of(hit, codes[usize::from(index)], canvas, self.scale, index)
                })
                .collect();
        }
        scan.shown_codes.clear();
        scan.shown_codes.extend(
            codes
                .iter()
                .enumerate()
                .filter(|(i, _)| kept(*i))
                .map(|(_, c)| *c),
        );
        let clear = Chip::place_in_editor(
            &mut scan.chips,
            &scan.shown_codes,
            picture,
            canvas,
            notice,
            zoom,
            words,
        );
        scan.chips_overflow = clear < scan.chips.len();
        if changed {
            scan.shared.chip_hover = None;
            if matches!(self.resting, Some(TipTarget::Chip(_))) {
                self.hide_tooltip();
            }
        }
        if let Some(id) = self.scan.chip_press {
            self.chip_look(id, ControlState::Pressed);
        }
    }

    /// The QR chips that show: in Scan text mode only, outside the crop tool.
    pub(super) fn shown_chips(&self) -> &[Chip] {
        if self.chips_shown() {
            &self.scan.chips
        } else {
            &[]
        }
    }

    /// Whether the QR chips show ([`State::shown_chips`]).
    pub(super) fn chips_shown(&self) -> bool {
        self.markup.scan_text_on() && self.crop.is_none()
    }

    /// Marks the copy buttons shown (the picker's value, the chips' Copy) with the check
    /// showing, if any; it ends once its time is over or its button has gone
    /// ([`CopiedCheck::mark`]).
    pub(super) fn mark_copied(&mut self) {
        let now = Instant::now();
        let chips: &mut [Chip] = if self.chips_shown() {
            &mut self.scan.chips
        } else {
            &mut []
        };
        let bar = self
            .picker
            .iter_mut()
            .flat_map(|k| k.bar.controls.iter_mut());
        let copies = chips.iter_mut().map(|c| &mut c.copy);
        self.copied.mark(bar.chain(copies), now);
    }

    /// The QR chip under `p` (the last painted, on top, first), and its button there if
    /// any.
    pub(super) fn chip_at(&self, p: Point) -> Option<(&Chip, Option<ControlId>)> {
        scan_state::chip_at(self.shown_chips(), p)
    }

    /// Shows QR chip button `id` in `state` (pressed, or at rest).
    pub(super) fn chip_look(&mut self, id: ControlId, state: ControlState) {
        scan_state::chip_look(&mut self.scan.chips, id, state);
    }
}
