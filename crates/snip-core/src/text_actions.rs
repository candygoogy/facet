//! Text recognition of one window: the state of its scan, and how the
//! result comes back.
//!
//! Recognition runs on `snip-ocr`'s thread, started by the first [`TextActions::start`],
//! so nothing runs or loads while the text tools are unused, and never with `[text]
//! enabled = false`. Its result is handed to a [`TextSink`] there, which posts it on to the
//! thread of the window that asked: the overlay's through Core's mailbox
//! (`Event::TextDone` and `WM_SNIP_WAKE`), an editor's through its own list and
//! `WM_EDITOR_WAKE`. The window then calls [`TextActions::finish`], which keeps the result
//! only when it belongs to the scan still running: one cancelled, or replaced by a newer
//! one, is dropped quietly.

use std::borrow::Cow;
use std::fmt;
use std::sync::{Arc, Weak};

use snip_draw::{Document, Ink, Object, ObjectId, Redaction};
use snip_geometry::{Bitmap, ClosedPath, Point, PointF, Rect, RectF};
use snip_ocr::{Deliver, Done, Job, OcrError, QrHit};
use snip_render::{Chip, ControlId, ToastKind, WordLines, qr_chip};
use snip_text::{
    ALL_REDACTIONS_REMOVED, NO_TEXT, NO_TEXT_OR_QR, NOTHING_TO_REDACT, Recognised,
    SELECTION_REDACTED, SELECTION_UNREDACTED, Sensitive, WordIndex, find_sensitive, line_rects,
    qr_target, quick_redact_summary,
};
use snip_win::WinError;
use windows::Win32::Foundation::E_FAIL;

/// How far a redaction reaches past the words it covers, on every side, in picture pixels
/// (fallback; observe).
pub const REDACT_PADDING: f32 = 2.0;

/// The note once a scan has found words, a toast at the bar of
/// the text tools. snip's own (Snipping Tool shows none).
pub const DRAG_TO_SELECT: &str = "Drag over text to select it";

/// `message` as a toast says it: a single sentence without its full stop, as Snipping
/// Tool's "There was no text detected"; more than one sentence as it is.
pub fn message_text(message: Cow<'static, str>) -> Cow<'static, str> {
    match message.strip_suffix('.') {
        Some(cut) if !cut.contains('.') => Cow::Owned(cut.to_owned()),
        _ => message,
    }
}

/// The kind of toast a scan's `status` is ([`TextActions::status`]): no text found is a
/// note; why the text could not be read is a problem.
pub fn status_kind(status: &str) -> ToastKind {
    let said = |c: &str| status.trim_end_matches('.') == c.trim_end_matches('.');
    if said(NO_TEXT) || said(NO_TEXT_OR_QR) {
        ToastKind::Note
    } else {
        ToastKind::Problem
    }
}

/// The kind of toast a redaction's message is: nothing to redact is a note; what was
/// covered or uncovered is done.
pub fn redaction_kind(said: &str) -> ToastKind {
    if said.trim_end_matches('.') == NOTHING_TO_REDACT.trim_end_matches('.') {
        ToastKind::Note
    } else {
        ToastKind::Done
    }
}

/// What Quick redact covers: its options flyout's two switches. Both on by default
/// (fallback; observe); kept for the session in Core's [`crate::ToolMemory`], shared by
/// the overlay and every editor, never written to the settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedactOptions {
    /// Email addresses are covered.
    pub emails: bool,
    /// Phone numbers are covered.
    pub phones: bool,
}

impl Default for RedactOptions {
    fn default() -> RedactOptions {
        RedactOptions {
            emails: true,
            phones: true,
        }
    }
}

/// Where the state of a window's text recognition is.
#[derive(Debug, Clone, PartialEq)]
pub enum TextState {
    /// No scan: none was asked for, or it was cancelled.
    Off,
    /// A scan is running; its result carries `token`.
    Running {
        /// The scan's token ([`Job::token`]).
        token: u64,
    },
    /// The scan finished.
    Ready {
        /// The words found, maybe none; shared with the highlights that fade out
        /// ([`snip_render::Highlights`]).
        text: Arc<Recognised>,
        /// Their lines, for painting their highlights ([`WordLines::of`] them, once).
        lines: Arc<WordLines>,
        /// The QR codes found, maybe none.
        qr: Vec<QrHit>,
    },
    /// The words could not be read.
    Failed {
        /// The message to show ([`snip_ocr::error_message`]).
        message: String,
        /// The QR codes found all the same, maybe none.
        qr: Vec<QrHit>,
    },
}

/// Posts a recognition's result on to the thread of the window that asked for it.
///
/// It is called on the recognition thread, so it must not touch a window: it should queue
/// the result where the window's thread reads it, then wake that thread.
#[derive(Clone)]
pub struct TextSink(Arc<dyn Fn(Done) + Send + Sync>);

impl TextSink {
    /// A sink that hands each result to `deliver`, on the recognition thread.
    pub fn new(deliver: impl Fn(Done) + Send + Sync + 'static) -> TextSink {
        TextSink(Arc::new(deliver))
    }
}

impl fmt::Debug for TextSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TextSink")
    }
}

/// Queues a job on the recognition thread; `snip_ocr::submit`, which tests replace.
pub(crate) type Submit = fn(Job, Deliver) -> bool;

/// Queues a job with its opacity hint and per-scan lifetime.
type SubmitOpaque = fn(Job, bool, Weak<()>, Deliver) -> bool;

/// What the worker needs to do with pixels and words outside the selection.
pub(crate) enum ScanMask {
    Opaque,
    CheckAlpha,
    Freeform(ClosedPath),
}

/// One window's text recognition: starts scans, keeps the result of the one running, and
/// drops the others.
#[derive(Debug)]
pub struct TextActions {
    /// Only opened pictures use a contrasting background for recognition.
    pub(crate) opened_picture: bool,
    /// `[text] enabled`: scans may run.
    enabled: bool,
    /// `[text] pen_hides_words`: solid lines over a word or a code hide it.
    pen_hides: bool,
    state: TextState,
    /// The token of the last scan started: each scan takes the next one.
    last_token: u64,
    started: Option<std::time::Instant>,
    /// The last scan started read QR codes too ([`Job::qr`]); the Text extractor's do not.
    reads_qr: bool,
    /// Dropped on cancellation, replacement or window close. Temporarily taking
    /// the scan state leaves a queued recognition valid.
    interest: Option<Arc<()>>,
    submit: Submit,
    submit_opaque: Option<SubmitOpaque>,
}

impl Drop for TextActions {
    fn drop(&mut self) {
        self.end_attempt("cancelled");
    }
}

impl TextActions {
    /// No scan yet. With `enabled` false (`[text] enabled = false`), none ever starts.
    pub fn new(enabled: bool) -> TextActions {
        let mut actions = TextActions::with_submit(enabled, snip_ocr::submit);
        actions.submit_opaque = Some(Job::submit_while_wanted);
        actions
    }

    /// As [`TextActions::new`], queueing jobs with `submit`.
    pub(crate) fn with_submit(enabled: bool, submit: Submit) -> TextActions {
        TextActions {
            opened_picture: false,
            enabled,
            pen_hides: true,
            state: TextState::Off,
            last_token: 0,
            started: None,
            reads_qr: true,
            interest: None,
            submit,
            submit_opaque: None,
        }
    }

    /// Turns scans on or off, from the settings as they are at a capture. Turning them
    /// off cancels a scan under way.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.cancel();
        }
    }

    /// Whether solid lines over a word or a code hide it, from the settings (`[text]
    /// pen_hides_words`). Black boxes, blur and filled shapes always do.
    pub fn set_pen_hides(&mut self, on: bool) {
        self.pen_hides = on;
    }

    #[cfg(test)]
    pub(crate) fn pen_hides(&self) -> bool {
        self.pen_hides
    }

    /// What can change which of the same scan's codes the drawing hides.
    /// Checking this never walks the pen strokes on a frame of a fade.
    pub(crate) fn codes_key(&self, doc: &Document) -> (u64, bool) {
        (doc.revision(), self.pen_hides)
    }

    /// Whether scans may run (`[text] enabled`).
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Starts reading `picture`'s words and QR codes, dropping any scan under way; the
    /// result goes to `sink`, for the window to pass to [`TextActions::finish`]. The
    /// scan's token, or `None` when scans are off or the recognition thread could not
    /// start (then the state says so).
    pub fn start(&mut self, picture: Bitmap, sink: &TextSink) -> Option<u64> {
        self.start_shared(Arc::new(picture), None, sink)
    }

    /// Like [`TextActions::start`], for a `picture` whose pixels are guaranteed opaque so
    /// the recognition thread skips its full-bitmap transparency scan.
    pub fn start_opaque(&mut self, picture: Bitmap, sink: &TextSink) -> Option<u64> {
        self.start_selection(picture, ScanMask::Opaque, true, sink)
    }

    /// Scan a readback and limit words to its immutable outline on delivery.
    pub(crate) fn start_selection(
        &mut self,
        picture: Bitmap,
        mask: ScanMask,
        qr: bool,
        sink: &TextSink,
    ) -> Option<u64> {
        self.submit_job(Arc::new(picture), None, qr, mask, sink)
    }

    /// [`TextActions::start`] on the part `crop` of a picture the window keeps (all of it
    /// with `None`), without copying it here: the recognition thread cuts it out and prepares
    /// its transparent pixels ([`Job::part`]). The words come back in the crop's
    /// pixels.
    pub fn start_shared(
        &mut self,
        picture: Arc<Bitmap>,
        crop: Option<Rect>,
        sink: &TextSink,
    ) -> Option<u64> {
        self.submit_job(picture, crop, true, ScanMask::CheckAlpha, sink)
    }

    /// [`TextActions::start`] for the words only, no QR codes: the Text extractor's. A result without words then says [`NO_TEXT`].
    pub fn start_text_only(&mut self, picture: Bitmap, sink: &TextSink) -> Option<u64> {
        self.start_selection(picture, ScanMask::CheckAlpha, false, sink)
    }

    /// Like [`TextActions::start_text_only`], for a `picture` whose pixels are guaranteed
    /// opaque so the recognition thread skips its full-bitmap transparency scan.
    pub fn start_text_only_opaque(&mut self, picture: Bitmap, sink: &TextSink) -> Option<u64> {
        self.start_selection(picture, ScanMask::Opaque, false, sink)
    }

    fn submit_job(
        &mut self,
        picture: Arc<Bitmap>,
        crop: Option<Rect>,
        qr: bool,
        mask: ScanMask,
        sink: &TextSink,
    ) -> Option<u64> {
        if !self.enabled {
            return None;
        }
        self.end_attempt("superseded");
        // Worker diagnostics and completions use the same content-free token
        // across every editor and the overlay. Interest remains per owner.
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.last_token = NEXT.fetch_add(1, Ordering::Relaxed);
        self.started = Some(std::time::Instant::now());
        self.reads_qr = qr;
        let token = self.last_token;
        let sink = sink.clone();
        let job = Job {
            token,
            picture,
            crop,
            opened_picture: self.opened_picture,
            qr,
        };
        let interest = Arc::new(());
        let opaque = matches!(mask, ScanMask::Opaque);
        let deliver: Deliver = if let ScanMask::Freeform(path) = mask {
            let owner = Arc::downgrade(&interest);
            Box::new(move |mut done: Done| {
                // Still on the OCR worker. A cancelled running job still returns its
                // token, but needn't walk the polygon for words that will be discarded.
                if owner.strong_count() != 0
                    && let Ok(words) = &mut done.text
                {
                    keep_inside(words, &path);
                }
                (sink.0)(done);
            })
        } else {
            Box::new(move |done| (sink.0)(done))
        };
        let sent = match self.submit_opaque {
            Some(submit) => submit(job, opaque, Arc::downgrade(&interest), deliver),
            None => (self.submit)(job, deliver),
        };
        if sent {
            self.interest = Some(interest);
            self.state = TextState::Running { token };
            Some(token)
        } else {
            let e = OcrError::Failed(WinError::new(
                "text: the recognition thread could not start",
                E_FAIL.0,
            ));
            self.end_attempt("submit_failed");
            self.state = TextState::Failed {
                message: snip_ocr::error_message(&e),
                qr: Vec::new(),
            };
            None
        }
    }

    /// Takes a scan's result, delivered by the window's [`TextSink`]. Ignored unless it is
    /// the result of the scan running: one cancelled or replaced since is dropped.
    pub fn finish(&mut self, done: Done) {
        if self.state != (TextState::Running { token: done.token }) {
            return;
        }
        let outcome = match &done.text {
            Ok(words) if !words.is_empty() => "words",
            Ok(_) if !done.qr.is_empty() => "qr_only",
            Ok(_) => "empty",
            Err(OcrError::NoLanguage) => "no_language",
            Err(_) => "failed",
        };
        self.end_attempt(outcome);
        self.state = match done.text {
            Ok(text) => TextState::Ready {
                lines: Arc::new(WordLines::of(&text)),
                text: Arc::new(text),
                qr: done.qr,
            },
            Err(e) => TextState::Failed {
                message: snip_ocr::error_message(&e),
                qr: done.qr,
            },
        };
    }

    /// Takes QR codes read later than the words they belong to ([`Done::qr`]): kept when the
    /// scan shown is still theirs and has none yet. Whether they were.
    pub(crate) fn late_codes(&mut self, done: Done) -> bool {
        if done.token != self.last_token || done.qr.is_empty() {
            return false;
        }
        match &mut self.state {
            TextState::Ready { qr, .. } | TextState::Failed { qr, .. } if qr.is_empty() => {
                tracing::info!(token = done.token, "scan: the QR codes came later");
                *qr = done.qr;
                true
            }
            _ => false,
        }
    }

    fn end_attempt(&mut self, result: &'static str) {
        self.interest = None;
        if let Some(start) = self.started.take() {
            let ms = start.elapsed().as_millis() as u64;
            let token = self.last_token;
            let qr = self.reads_qr;
            if matches!(result, "submit_failed" | "failed" | "no_language") {
                tracing::warn!(token, qr, result, ms, "scan attempt");
            } else {
                tracing::info!(token, qr, result, ms, "scan attempt");
            }
        }
    }

    /// Drops the scan under way, if any, and its result when it comes; back to
    /// [`TextState::Off`].
    pub fn cancel(&mut self) {
        self.end_attempt("cancelled");
        self.state = TextState::Off;
    }

    /// Takes the scan's state away, for [`TextActions::restore`]: back to
    /// [`TextState::Off`], as [`TextActions::cancel`] leaves it.
    pub(crate) fn take(&mut self) -> TextState {
        std::mem::replace(&mut self.state, TextState::Off)
    }

    /// Puts back a finished scan's state that [`TextActions::take`] took (Ctrl+Z after a
    /// start-over).
    pub(crate) fn restore(&mut self, state: TextState) {
        if let TextState::Running { token } = &state {
            // A cancelled or superseded job can no longer deliver a result.
            if *token != self.last_token || self.interest.is_none() {
                return;
            }
        } else {
            self.end_attempt("superseded");
        }
        self.state = state;
    }

    /// The QR codes the finished scan found, whether its words were read or not; none
    /// while no scan has finished.
    pub fn qr(&self) -> &[QrHit] {
        match &self.state {
            TextState::Ready { qr, .. } | TextState::Failed { qr, .. } => qr,
            TextState::Off | TextState::Running { .. } => &[],
        }
    }

    /// Where the recognition is.
    pub fn state(&self) -> &TextState {
        &self.state
    }

    /// What hides words of the scan in a copy: the rectangles of [`redacted_rects`], and one
    /// in each word that solid lines of `doc` cover ([`Ink::hides_word`]) while these hide words
    /// ([`TextActions::set_pen_hides`]).
    pub(crate) fn hidden_words(&self, doc: &Document, origin: Point) -> Vec<RectF> {
        let words = match &self.state {
            TextState::Ready { text, .. } => text.lines.as_slice(),
            _ => &[],
        };
        let words = words
            .iter()
            .flat_map(|l| &l.words)
            .map(|w| (w.rect, w.letter_height()));
        self.hidden_among(words, Ink::hides_word, doc, origin)
    }

    /// The same for the scan's QR codes ([`Ink::hides_code`]).
    pub(crate) fn hidden_codes(&self, doc: &Document, origin: Point) -> Vec<RectF> {
        let codes = self.qr().iter().map(|hit| RectF::from(hit.rect));
        let hides = |ink: &Ink, code, _| ink.hides_code(code);
        self.hidden_among(codes.map(|c| (c, 0.0)), hides, doc, origin)
    }

    /// [`redacted_rects`], and the middle of each of `read` (boxes in the read picture's
    /// pixels, with how tall their letters are) that the solid lines of `doc` hide as `hides` says: only the middle, so what is
    /// beside it stays.
    fn hidden_among(
        &self,
        read: impl Iterator<Item = (RectF, f32)> + Clone,
        hides: fn(&Ink, RectF, f32) -> bool,
        doc: &Document,
        origin: Point,
    ) -> Vec<RectF> {
        let mut hidden = redacted_rects(doc, origin);
        let Some(area) = read.clone().map(|(r, _)| r).reduce(|a, b| a.union(&b)) else {
            return hidden;
        };
        if !self.pen_hides {
            return hidden;
        }
        let there = |r: RectF| RectF {
            left: r.left + origin.x as f32,
            top: r.top + origin.y as f32,
            right: r.right + origin.x as f32,
            bottom: r.bottom + origin.y as f32,
        };
        let ink = Ink::over(doc, there(area));
        let read = read.filter(|&(r, h)| hides(&ink, there(r), h));
        hidden.extend(read.map(|(r, _)| {
            let (w, h) = ((r.right - r.left) / 4.0, (r.bottom - r.top) / 4.0);
            RectF {
                left: r.left + w,
                top: r.top + h,
                right: r.right - w,
                bottom: r.bottom - h,
            }
        }));
        hidden
    }

    /// What to tell the user about the finished scan: [`NO_TEXT_OR_QR`] when it found
    /// nothing, [`NO_TEXT`] when it found QR codes but no words or read no QR codes, the
    /// error's message when it failed; `None` otherwise.
    pub fn status(&self) -> Option<String> {
        match &self.state {
            TextState::Ready { text, qr, .. } if text.is_empty() => Some(
                if qr.is_empty() && self.reads_qr {
                    NO_TEXT_OR_QR
                } else {
                    NO_TEXT
                }
                .to_string(),
            ),
            TextState::Failed { message, .. } => Some(message.clone()),
            _ => None,
        }
    }

    /// Quick redact: a black box over each email address and phone number `opts` asks for,
    /// grown by [`REDACT_PADDING`] and moved by `origin` (where the read picture's top-left
    /// lies in `doc`), each its own undo step. A match a redaction already covers is
    /// skipped. What to tell the user: how many were covered, or [`NOTHING_TO_REDACT`]
    /// (also when no scan has found words).
    pub fn quick_redact(&self, doc: &mut Document, origin: PointF, opts: RedactOptions) -> String {
        let TextState::Ready { text, .. } = &self.state else {
            return NOTHING_TO_REDACT.to_string();
        };
        let kinds: Vec<Sensitive> = [
            (opts.emails, Sensitive::Email),
            (opts.phones, Sensitive::Phone),
        ]
        .into_iter()
        .filter_map(|(on, kind)| on.then_some(kind))
        .collect();
        let (mut emails, mut phones) = (0, 0);
        for found in find_sensitive(text, &kinds) {
            let rect = placed(found.rect, origin);
            if covered(doc, rect) {
                continue;
            }
            doc.add(Object::Redaction(Redaction { rect }));
            match found.kind {
                Sensitive::Email => emails += 1,
                Sensitive::Phone => phones += 1,
            }
        }
        quick_redact_summary(emails, phones)
    }

    /// Redact text: a black box over each line of the words in `range`, grown by
    /// [`REDACT_PADDING`] and moved by `origin`, all of them one undo step. Says
    /// [`SELECTION_REDACTED`].
    pub fn redact_selection(
        &self,
        doc: &mut Document,
        origin: PointF,
        range: (WordIndex, WordIndex),
    ) -> &'static str {
        if let TextState::Ready { text, .. } = &self.state {
            let boxes = line_rects(text, range).into_iter().map(|r| {
                Object::Redaction(Redaction {
                    rect: placed(r, origin),
                })
            });
            doc.add_many(boxes);
        }
        SELECTION_REDACTED
    }

    /// "Copy all text": every word, those under a `redacted` rectangle (picture pixels)
    /// as `[REDACTED]`. `None` when no scan has found words.
    pub fn copy_all(&self, redacted: &[RectF]) -> Option<String> {
        match &self.state {
            TextState::Ready { text, .. } if !text.is_empty() => {
                Some(snip_text::all_text(text, redacted))
            }
            _ => None,
        }
    }
}

/// `r` (a read picture's pixels) moved by `origin` and grown by [`REDACT_PADDING`].
fn placed(r: RectF, origin: PointF) -> RectF {
    RectF {
        left: r.left + origin.x - REDACT_PADDING,
        top: r.top + origin.y - REDACT_PADDING,
        right: r.right + origin.x + REDACT_PADDING,
        bottom: r.bottom + origin.y + REDACT_PADDING,
    }
}

/// Whether a black box, Blur, Pixelate or filled rectangle of `doc` covers all of `r`.
fn covered(doc: &Document, r: RectF) -> bool {
    doc.objects().any(|(_, o)| {
        o.hidden_under().into_iter().map(RectF::from).any(|x| {
            x.left <= r.left && x.top <= r.top && x.right >= r.right && x.bottom >= r.bottom
        })
    })
}

/// Remove from the end of the drawing first, so boxes in the same batch
/// never shift each other during removal, undo or redo.
fn redactions_where(doc: &Document, keep: impl Fn(&RectF) -> bool) -> Vec<ObjectId> {
    doc.objects()
        .rev()
        .filter_map(|(id, o)| match o {
            Object::Redaction(r) if keep(&r.rect) => Some(id),
            _ => None,
        })
        .collect()
}

/// Remove redaction: takes away every redaction of `doc` that touches `rect` (a point is
/// a rectangle of no size; edges count), as one undo step. Says [`SELECTION_UNREDACTED`].
pub fn remove_redactions_under(doc: &mut Document, rect: RectF) -> &'static str {
    let ids = redactions_where(doc, |r| {
        r.left <= rect.right && rect.left <= r.right && r.top <= rect.bottom && rect.top <= r.bottom
    });
    doc.remove_many(&ids);
    SELECTION_UNREDACTED
}

/// Remove all redactions: takes away every redaction of `doc`, the rest of the drawing
/// staying, as one undo step. Says [`ALL_REDACTIONS_REMOVED`], or [`NOTHING_TO_REDACT`]
/// when there was none (then no step is added).
pub fn remove_all_redactions(doc: &mut Document) -> &'static str {
    let ids = redactions_where(doc, |_| true);
    if doc.remove_many(&ids) == 0 {
        NOTHING_TO_REDACT
    } else {
        ALL_REDACTIONS_REMOVED
    }
}

/// Drops the words whose centre in screen pixels lies outside the scan's outline.
fn keep_inside(words: &mut Recognised, path: &ClosedPath) {
    let b = path.bounds();
    words.retain_words(|w| {
        let centre = Point {
            x: ((w.rect.left + w.rect.right) / 2.0).floor() as i32 + b.left,
            y: ((w.rect.top + w.rect.bottom) / 2.0).floor() as i32 + b.top,
        };
        path.contains(centre)
    });
}

/// The rectangles of `doc`'s hiding objects (black boxes, Blur, Pixelate and filled shapes, in
/// the drawing's coordinates, [`Object::hidden_under`]) in the pixels of a picture whose
/// top-left is at `origin` there:
/// the words under them, wholly or partly, copy as `[REDACTED]`, and the QR codes under
/// them neither open nor copy ([`qr_hidden`]). An undone or moved one gives them back.
pub(crate) fn redacted_rects(doc: &Document, origin: Point) -> Vec<RectF> {
    doc.objects()
        .flat_map(|(_, o)| o.hidden_under())
        .map(|r| r.translate(-origin.x, -origin.y).into())
        .collect()
}

/// Whether QR code `hit` lies wholly or partly under one of the `hidden` rectangles
/// ([`TextActions::hidden_codes`], the read picture's pixels): its chip does not show, and its
/// buttons do nothing.
pub(crate) fn qr_hidden(hit: &QrHit, hidden: &[RectF]) -> bool {
    let c = RectF::from(hit.rect);
    hidden
        .iter()
        .any(|r| r.left < c.right && c.left < r.right && r.top < c.bottom && c.top < r.bottom)
}

/// The chip of QR code `hit`, number `index`, shown at `code` (a window's pixels) and kept
/// inside `bounds` at `scale_percent`. Its label comes from the parsed address
/// ([`snip_text::qr_target`]): a link's whole host, an email's address, a phone's number.
pub(crate) fn chip_of(
    hit: &QrHit,
    code: Rect,
    bounds: Rect,
    scale_percent: u32,
    index: u8,
) -> Chip {
    let t = qr_target(&hit.text);
    qr_chip(code, bounds, scale_percent, t.label, t.kind, index)
}

/// What a click on a QR chip's button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QrClick {
    /// Copy: this text to the clipboard (an email's or a phone number's without its
    /// scheme).
    Copy(String),
    /// Open link, Send email, Call phone number: this address to Windows.
    Open(String),
}

/// What a click on chip button `id` of the codes `qr` does; `None` for no such code, or a
/// primary button on a code that is no address. Only the address [`snip_text::qr_target`]
/// rebuilt from an `http(s)` link, a `mailto:` or a `tel:` code is ever handed to Windows
/// (Global Constraints), never the code's own text: the chip has no such button for
/// anything else, and this checks again right before the call.
/// A code the drawing hides (`hidden`, [`TextActions::hidden_codes`]) does
/// neither.
pub(crate) fn qr_click(qr: &[QrHit], id: ControlId, hidden: &[RectF]) -> Option<QrClick> {
    let (ControlId::QrCopy(index) | ControlId::QrPrimary(index)) = id else {
        return None;
    };
    let hit = qr.get(usize::from(index))?;
    if qr_hidden(hit, hidden) {
        tracing::info!("text: a QR code under a hiding object was not opened or copied");
        return None;
    }
    let t = qr_target(&hit.text);
    if let ControlId::QrCopy(_) = id {
        return Some(QrClick::Copy(t.copy));
    }
    let Some(address) = t.open else {
        tracing::warn!("text: a QR code that is no address was not opened");
        return None;
    };
    Some(QrClick::Open(address))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    use snip_draw::Redaction;
    use snip_geometry::{Rect, Size};
    use snip_text::{
        ALL_REDACTIONS_REMOVED, Line, NOTHING_TO_REDACT, SELECTION_REDACTED, SELECTION_UNREDACTED,
        Word, WordIndex,
    };

    thread_local! {
        /// The jobs the fake recognition thread was given, on this test's thread.
        static JOBS: RefCell<Vec<Job>> = const { RefCell::new(Vec::new()) };
    }

    /// Takes the job and never answers: each test hands `finish` the result it wants.
    fn fake_submit(job: Job, _done: Deliver) -> bool {
        JOBS.with(|j| j.borrow_mut().push(job));
        true
    }

    fn jobs() -> Vec<Job> {
        JOBS.with(|j| j.borrow().clone())
    }

    fn actions() -> TextActions {
        TextActions::with_submit(true, fake_submit)
    }

    fn picture() -> Bitmap {
        Bitmap::new(Size { w: 40, h: 20 })
    }

    fn sink() -> TextSink {
        TextSink::new(|_| {})
    }

    fn words(texts: &[&str]) -> Recognised {
        Recognised {
            lines: vec![Line {
                words: texts
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let left = i as f32 * 12.0;
                        Word {
                            text: (*t).to_string(),
                            height: None,
                            rect: RectF {
                                left,
                                top: 0.0,
                                right: left + 10.0,
                                bottom: 10.0,
                            },
                        }
                    })
                    .collect(),
            }],
        }
    }

    fn done(token: u64, text: Result<Recognised, OcrError>, qr: Vec<QrHit>) -> Done {
        Done { token, text, qr }
    }

    #[test]
    fn dropping_the_scan_owner_ends_only_pending_work() {
        let lines = crate::logging::events(|| {
            let mut t = actions();
            let first = t.start(picture(), &sink()).unwrap();
            t.finish(done(first, Ok(Recognised::default()), vec![]));
            drop(t);
            let mut t = actions();
            t.start(picture(), &sink()).unwrap();
        });
        assert_eq!(lines.matches("scan attempt").count(), 2);
        assert_eq!(lines.matches("cancelled").count(), 1);
    }

    #[test]
    fn scan_events_have_one_terminal_outcome_per_token_and_no_content() {
        let lines = crate::logging::events(|| {
            let mut t = actions();
            let first = t.start(picture(), &sink()).unwrap();
            let second = t.start(picture(), &sink()).unwrap();
            t.finish(done(first, Ok(words(&["private-sentinel"])), Vec::new()));
            t.finish(done(second, Ok(Recognised::default()), Vec::new()));
            let third = t.start(picture(), &sink()).unwrap();
            t.cancel();
            t.finish(done(third, Ok(words(&["private-sentinel"])), Vec::new()));
            let fourth = t.start(picture(), &sink()).unwrap();
            t.finish(done(fourth, Ok(words(&["private-sentinel"])), Vec::new()));
        });
        assert_eq!(lines.matches("scan attempt").count(), 4, "{lines}");
        for outcome in ["superseded", "empty", "cancelled", "words"] {
            assert_eq!(lines.matches(outcome).count(), 1, "{lines}");
        }
        assert!(!lines.contains("private-sentinel"));
    }

    #[test]
    fn late_result_after_cancel_is_dropped() {
        let mut t = actions();
        let token = t.start(picture(), &sink()).unwrap();
        let job = jobs().pop().unwrap();
        assert_eq!(job.token, token);
        assert!(job.qr, "a scan reads QR codes too");
        t.cancel();
        assert_eq!(t.state(), &TextState::Off);
        t.finish(done(token, Ok(words(&["late"])), Vec::new()));
        assert_eq!(t.state(), &TextState::Off);
        assert_eq!(t.copy_all(&[]), None);
    }

    #[test]
    fn result_of_an_older_run_is_dropped() {
        let mut t = actions();
        let first = t.start(picture(), &sink()).unwrap();
        let second = t.start(picture(), &sink()).unwrap();
        assert_ne!(first, second);
        t.finish(done(first, Ok(words(&["old"])), Vec::new()));
        assert_eq!(t.state(), &TextState::Running { token: second });
        t.finish(done(second, Ok(words(&["new", "text"])), Vec::new()));
        assert_eq!(t.copy_all(&[]).as_deref(), Some("new text"));
        assert_eq!(t.status(), None);
    }

    #[test]
    fn empty_result_reports_no_text() {
        let mut t = actions();
        let token = t.start(picture(), &sink()).unwrap();
        t.finish(done(token, Ok(Recognised::default()), Vec::new()));
        assert_eq!(t.status().as_deref(), Some(NO_TEXT_OR_QR));
        assert_eq!(t.copy_all(&[]), None);
        // With a QR code but no words, only the words are missing.
        let token = t.start(picture(), &sink()).unwrap();
        let hit = QrHit {
            text: "https://example.com/".to_string(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 10,
                bottom: 10,
            },
        };
        t.finish(done(token, Ok(Recognised::default()), vec![hit]));
        assert_eq!(t.status().as_deref(), Some(NO_TEXT));
        assert_eq!(t.copy_all(&[]), None);
    }

    #[test]
    fn a_text_only_scan_reads_no_qr_codes_and_says_no_text() {
        // The Text extractor: "There was no text detected."
        let mut t = actions();
        let token = t.start_text_only(picture(), &sink()).unwrap();
        assert!(!jobs().pop().unwrap().qr);
        t.finish(done(token, Ok(Recognised::default()), Vec::new()));
        assert_eq!(t.status().as_deref(), Some(NO_TEXT));
        // A Scan text scan after it reads QR codes again.
        let token = t.start(picture(), &sink()).unwrap();
        assert!(jobs().pop().unwrap().qr);
        t.finish(done(token, Ok(Recognised::default()), Vec::new()));
        assert_eq!(t.status().as_deref(), Some(NO_TEXT_OR_QR));
    }

    #[test]
    fn no_language_fails_with_the_message_and_keeps_the_qr_codes() {
        // The QR chips still show without a recognition language.
        let mut t = actions();
        let token = t.start(picture(), &sink()).unwrap();
        let hit = QrHit {
            text: "https://example.com/".to_string(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 10,
                bottom: 10,
            },
        };
        t.finish(done(token, Err(OcrError::NoLanguage), vec![hit.clone()]));
        let message = snip_ocr::error_message(&OcrError::NoLanguage);
        assert_eq!(
            t.state(),
            &TextState::Failed {
                message: message.clone(),
                qr: vec![hit.clone()],
            }
        );
        assert_eq!(t.status(), Some(message));
        assert_eq!(t.qr(), &[hit]);
        assert_eq!(t.copy_all(&[]), None);
    }

    // Quick redact, Redact text and removing redactions.

    fn r(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
        RectF {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Lines of words, each word with its rectangle.
    fn lines(lines: &[&[(&str, RectF)]]) -> Recognised {
        Recognised {
            lines: lines
                .iter()
                .map(|words| Line {
                    words: words
                        .iter()
                        .map(|&(text, rect)| Word {
                            text: text.to_string(),
                            height: None,
                            rect,
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    /// A finished scan that found `text`.
    fn ready(text: Recognised) -> TextActions {
        let mut t = actions();
        let token = t.start(picture(), &sink()).unwrap();
        t.finish(done(token, Ok(text), Vec::new()));
        t
    }

    /// Two emails and a phone number, one per line, each word 50 by 10.
    fn contacts() -> Recognised {
        lines(&[
            &[
                ("Mail", r(0.0, 0.0, 50.0, 10.0)),
                ("anna@example.com", r(60.0, 0.0, 110.0, 10.0)),
            ],
            &[("bo@example.org", r(0.0, 20.0, 50.0, 30.0))],
            &[("3475550142", r(0.0, 40.0, 50.0, 50.0))],
        ])
    }

    fn doc() -> Document {
        Document::new(Size { w: 400, h: 400 })
    }

    fn redactions(d: &Document) -> Vec<RectF> {
        redacted_rects(d, Point { x: 0, y: 0 })
    }

    const AT_ZERO: PointF = PointF { x: 0.0, y: 0.0 };

    #[test]
    fn redacts_each_match_as_its_own_undo_step() {
        let t = ready(contacts());
        let mut d = doc();
        let said = t.quick_redact(&mut d, AT_ZERO, RedactOptions::default());
        assert_eq!(said, "1 phone number and 2 emails redacted.");
        assert_eq!(redactions(&d).len(), 3);
        for left in [2, 1, 0] {
            assert!(d.undo());
            assert_eq!(redactions(&d).len(), left);
        }
        assert!(!d.undo());
    }

    #[test]
    fn padding_and_origin_are_applied() {
        let t = ready(lines(&[&[("anna@example.com", r(10.0, 10.0, 60.0, 20.0))]]));
        let mut d = doc();
        let origin = PointF { x: 100.0, y: 200.0 };
        t.quick_redact(&mut d, origin, RedactOptions::default());
        assert_eq!(redactions(&d), vec![r(108.0, 208.0, 162.0, 222.0)]);
    }

    #[test]
    fn options_filter() {
        let t = ready(contacts());
        let mut d = doc();
        let opts = RedactOptions {
            emails: true,
            phones: false,
        };
        assert_eq!(t.quick_redact(&mut d, AT_ZERO, opts), "2 emails redacted.");
        assert_eq!(redactions(&d).len(), 2);
        let opts = RedactOptions {
            emails: false,
            phones: true,
        };
        assert_eq!(
            t.quick_redact(&mut d, AT_ZERO, opts),
            "1 phone number redacted."
        );
        assert_eq!(redactions(&d).len(), 3);
    }

    #[test]
    fn running_twice_adds_nothing_new() {
        let t = ready(contacts());
        let mut d = doc();
        t.quick_redact(&mut d, AT_ZERO, RedactOptions::default());
        let again = t.quick_redact(&mut d, AT_ZERO, RedactOptions::default());
        assert_eq!(again, NOTHING_TO_REDACT);
        assert_eq!(redactions(&d).len(), 3);
        // A bigger box drawn by Redact text covers a match too.
        let mut d = doc();
        let all = snip_text::select_all(&contacts()).unwrap();
        t.redact_selection(&mut d, AT_ZERO, all);
        assert_eq!(
            t.quick_redact(&mut d, AT_ZERO, RedactOptions::default()),
            NOTHING_TO_REDACT
        );
    }

    #[test]
    fn nothing_found_says_so() {
        // No text at all, text with nothing sensitive, no scan finished.
        let mut d = doc();
        for t in [
            ready(Recognised::default()),
            ready(words(&["Nothing", "here"])),
            actions(),
        ] {
            let said = t.quick_redact(&mut d, AT_ZERO, RedactOptions::default());
            assert_eq!(said, NOTHING_TO_REDACT);
        }
        assert_eq!(d.objects().count(), 0);
        assert!(!d.can_undo());
    }

    #[test]
    fn redact_selection_one_box_per_line_one_undo() {
        let t = ready(contacts());
        let mut d = doc();
        let from = WordIndex { line: 0, word: 1 };
        let to = WordIndex { line: 1, word: 0 };
        let origin = PointF { x: 5.0, y: 7.0 };
        assert_eq!(
            t.redact_selection(&mut d, origin, (from, to)),
            SELECTION_REDACTED
        );
        assert_eq!(
            redactions(&d),
            vec![r(63.0, 5.0, 117.0, 19.0), r(3.0, 25.0, 57.0, 39.0)]
        );
        assert!(d.undo());
        assert_eq!(redactions(&d), vec![]);
        assert!(!d.undo());
    }

    #[test]
    fn remove_redactions_under_a_point_or_a_rect_is_one_undo_step() {
        let mut d = doc();
        for top in [0.0, 20.0, 40.0] {
            d.add(Object::Redaction(Redaction {
                rect: r(0.0, top, 50.0, top + 10.0),
            }));
        }
        // A point on the middle one.
        assert_eq!(
            remove_redactions_under(&mut d, r(25.0, 25.0, 25.0, 25.0)),
            SELECTION_UNREDACTED
        );
        assert_eq!(redactions(&d).len(), 2);
        // A rectangle over the other two.
        remove_redactions_under(&mut d, r(10.0, 5.0, 20.0, 45.0));
        assert_eq!(redactions(&d), vec![]);
        assert!(d.undo());
        assert_eq!(redactions(&d).len(), 2);
    }

    #[test]
    fn remove_all_is_one_undo_step() {
        let t = ready(contacts());
        let mut d = doc();
        let line = d.add(Object::Shape(snip_draw::Shape::default()));
        t.quick_redact(&mut d, AT_ZERO, RedactOptions::default());
        let before: Vec<_> = d.objects().map(|(id, _)| id).collect();
        // A run at the front of the drawing should pop off without shifting any objects.
        let removal = redactions_where(&d, |_| true);
        assert!(removal.iter().eq(before[1..].iter().rev()));
        assert_eq!(remove_all_redactions(&mut d), ALL_REDACTIONS_REMOVED);
        assert_eq!(redactions(&d), vec![]);
        // Other drawing stays.
        assert!(d.get(line).is_some());
        assert_eq!(d.objects().count(), 1);
        assert!(d.undo());
        assert!(d.objects().map(|(id, _)| id).eq(before));
        assert_eq!(redactions(&d).len(), 3);
        // With none, it says there is nothing, and adds no step.
        assert!(d.redo());
        assert_eq!(remove_all_redactions(&mut d), NOTHING_TO_REDACT);
        assert!(d.undo());
        assert_eq!(redactions(&d).len(), 3);
    }

    #[test]
    fn spotlight_keeps_dimmed_words_readable_but_covering_them_still_works() {
        use snip_draw::spotlight::{Light, Spotlight};
        let t = ready(contacts());
        let mut d = doc();
        let all = |d: &Document| t.copy_all(&redacted_rects(d, Point::default())).unwrap();
        let before = all(&d);
        let light = Light {
            rect: snip_geometry::Rect {
                left: 1,
                top: 1,
                right: 8,
                bottom: 9,
            },
            part: None,
        };
        assert!(d.set_spotlight(
            Spotlight {
                dim: 90,
                blur: 100,
                lights: vec![light]
            },
            false
        ));
        assert_eq!(all(&d), before);
        t.quick_redact(&mut d, AT_ZERO, RedactOptions::default());
        assert_eq!(all(&d), "Mail [REDACTED]\r\n[REDACTED]\r\n[REDACTED]");
        assert_eq!(remove_all_redactions(&mut d), ALL_REDACTIONS_REMOVED);
        assert_eq!(all(&d), before);
        d.add(Object::Blur(snip_draw::Blur {
            rect: r(-20., -20., 420., 420.),
            look: snip_draw::BlurLook::Blur,
            strength: 10,
        }));
        assert!(!all(&d).contains("Mail"));
    }

    #[test]
    fn copied_text_says_redacted() {
        let t = ready(contacts());
        let mut d = doc();
        // The picture lies at 100, 200 of the drawing.
        let origin = Point { x: 100, y: 200 };
        let at = PointF { x: 100.0, y: 200.0 };
        t.quick_redact(&mut d, at, RedactOptions::default());
        assert_eq!(
            t.copy_all(&redacted_rects(&d, origin)).as_deref(),
            Some("Mail [REDACTED]\r\n[REDACTED]\r\n[REDACTED]")
        );
    }

    /// What the user hid with Blur or Pixelate is hidden in every text that leaves, as
    /// under a black box: Copy all text, a copied selection and Quick redact. A word
    /// partly covered counts as hidden; an undone blur gives the words back.
    #[test]
    fn words_under_a_blur_or_pixelate_are_hidden() {
        let t = ready(contacts());
        for look in [snip_draw::BlurLook::Blur, snip_draw::BlurLook::Pixelate] {
            let mut d = doc();
            d.add(Object::Blur(snip_draw::Blur {
                rect: r(-20.0, -20.0, 420.0, 420.0),
                look,
                strength: 10,
            }));
            let copied = t
                .copy_all(&redacted_rects(&d, Point { x: 0, y: 0 }))
                .unwrap_or_default();
            assert!(
                !copied.contains("anna@example.com") && !copied.contains("3475550142"),
                "{look:?}: {copied:?}"
            );
            assert!(copied.contains("[REDACTED]"), "{copied:?}");
            // Already hidden: Quick redact adds no black box over it.
            let before = d.objects().count();
            assert_eq!(
                t.quick_redact(&mut d, PointF { x: 0.0, y: 0.0 }, RedactOptions::default()),
                NOTHING_TO_REDACT
            );
            assert_eq!(d.objects().count(), before);
            d.undo();
            let back = t
                .copy_all(&redacted_rects(&d, Point { x: 0, y: 0 }))
                .unwrap_or_default();
            assert!(back.contains("anna@example.com"), "{back:?}");
        }
    }

    /// A filled rectangle or oval hides the words and codes it covers any part of, wherever it
    /// is turned; its outline alone, or a fill that can be seen through, hides nothing, nor
    /// does an oval the words beside it in its box's corners.
    #[test]
    fn a_filled_shape_hides_what_it_covers() {
        use snip_draw::{Color, Shape, ShapeKind};
        let word = |text: &str, left: f32, top: f32| Word {
            text: text.into(),
            height: None,
            rect: r(left, top, left + 40.0, top + 10.0),
        };
        let mut text = words(&[]);
        text.lines = vec![Line {
            words: vec![word("corner", 0.0, 0.0), word("middle", 180.0, 95.0)],
        }];
        let t = ready(text);
        let black = Color {
            a: 255,
            ..Color::default()
        };
        let clear = Color { a: 128, ..black };
        let shape = |kind, fill, angle| {
            Object::Shape(Shape {
                kind,
                a: PointF { x: -4.0, y: -4.0 },
                b: PointF { x: 404.0, y: 204.0 },
                outline: black,
                width: 2.0,
                fill,
                angle,
            })
        };
        let copied = |o: Object| {
            let mut d = doc();
            d.add(o);
            t.copy_all(&redacted_rects(&d, Point { x: 0, y: 0 }))
                .unwrap()
        };
        use ShapeKind::{Line as Straight, Oval, Rectangle};
        for (kind, fill, angle, want) in [
            (Rectangle, Some(black), 0.0, "[REDACTED]"),
            (Oval, Some(black), 0.0, "corner [REDACTED]"),
            (Oval, Some(black), -0.7, "corner [REDACTED]"),
            (Rectangle, Some(black), -0.7, "corner [REDACTED]"),
            (Rectangle, None, 0.0, "corner middle"),
            (Rectangle, Some(clear), 0.0, "corner middle"),
            (Straight, Some(black), 0.0, "corner middle"),
        ] {
            assert_eq!(
                copied(shape(kind, fill, angle)),
                want,
                "{kind:?} {fill:?} {angle}"
            );
        }
    }

    /// The words and codes under what a hiding object paints are hidden, though its own edges
    /// end within a pixel before they begin: a painted pixel is a whole one. And those under a
    /// wide outline round a flat oval, where the oval alone does not reach.
    #[test]
    fn what_is_hidden_is_every_painted_pixel() {
        use snip_draw::{Blur, BlurLook, Color, Redaction, Shape, ShapeKind};
        let black = Color {
            a: 255,
            ..Color::default()
        };
        let rect = r(20.0, 50.0, 100.25, 70.25);
        let shape = |kind, a, b, width| {
            Object::Shape(Shape {
                kind,
                a,
                b,
                outline: black,
                width,
                fill: Some(black),
                angle: 0.0,
            })
        };
        let at = |x, y| PointF { x, y };
        let blur = |look| {
            Object::Blur(Blur {
                rect,
                look,
                strength: 5,
            })
        };
        let beside = r(100.5, 55.0, 140.0, 65.0);
        for (o, word) in [
            (blur(BlurLook::Pixelate), beside),
            (blur(BlurLook::Blur), beside),
            (Object::Redaction(Redaction { rect }), beside),
            (
                Object::Redaction(Redaction { rect }),
                r(30.0, 70.5, 60.0, 80.0),
            ),
            (
                shape(ShapeKind::Rectangle, at(21.0, 51.0), at(99.25, 69.25), 2.0),
                beside,
            ),
            (
                shape(ShapeKind::Oval, at(20.0, 26.0), at(220.0, 34.0), 12.0),
                r(211.0, 10.0, 261.0, 24.0),
            ),
        ] {
            let t = ready(lines(&[&[("word", word)]]));
            let mut d = doc();
            d.add(o.clone());
            let hidden = redactions(&d);
            assert_eq!(t.copy_all(&hidden).as_deref(), Some("[REDACTED]"), "{o:?}");
            let code = QrHit {
                text: "https://example.com/".into(),
                rect: word.whole_pixels(),
            };
            assert!(qr_hidden(&code, &hidden), "{o:?}");
        }
    }

    /// A solid line that covers a word, or a letter of it, hides the word, however it
    /// was drawn; one that leaves it readable does not.
    #[test]
    fn a_solid_line_over_a_word_hides_it() {
        use snip_draw::{Color, Shape, ShapeKind, Stroke};
        // The picture lies at 100, 200 of the drawing; the words are 20 high.
        let word = r(50.0, 40.0, 130.0, 60.0);
        let origin = Point { x: 100, y: 200 };
        let black = Color {
            a: 255,
            ..Color::default()
        };
        let p = |x: f32, y: f32| PointF {
            x: x + 100.0,
            y: y + 200.0,
        };
        let pen = |points: Vec<PointF>, width| Stroke {
            points: points.into(),
            color: black,
            width,
            highlighter: false,
        };
        let across = |y: f32, width| pen(vec![p(45.0, y), p(135.0, y)], width);
        let scribble = (0..16).map(|i| {
            let y = if i % 2 == 0 { 38.0 } else { 62.0 };
            p(45.0 + 6.0 * i as f32, y)
        });
        let line = |kind, outline| {
            Object::Shape(Shape {
                kind,
                a: p(45.0, 50.0),
                b: p(180.0, 50.0),
                outline,
                width: 16.0,
                ..Shape::default()
            })
        };
        let faint = Color { a: 254, ..black };
        for (o, hides) in [
            (Object::Stroke(across(50.0, 16.0)), true),
            (Object::Stroke(across(52.0, 12.0)), true),
            (Object::Stroke(pen(scribble.collect(), 5.0)), true),
            // One letter, dotted out.
            (Object::Stroke(pen(vec![p(90.0, 50.0); 2], 24.0)), true),
            (line(ShapeKind::Line, black), true),
            (line(ShapeKind::Arrow, black), true),
            // Through it but thin, under it, beside it, or see-through.
            (Object::Stroke(across(50.0, 5.0)), false),
            (Object::Stroke(across(63.0, 14.0)), false),
            (Object::Stroke(across(80.0, 20.0)), false),
            (
                Object::Stroke(Stroke {
                    color: faint,
                    ..across(50.0, 16.0)
                }),
                false,
            ),
            (
                Object::Stroke(Stroke {
                    highlighter: true,
                    ..across(50.0, 16.0)
                }),
                false,
            ),
            (line(ShapeKind::Line, faint), false),
        ] {
            let text = lines(&[
                &[("secret", word), ("next", r(140.0, 40.0, 180.0, 60.0))],
                &[("below", r(50.0, 92.0, 110.0, 112.0))],
            ]);
            let mut t = actions();
            let token = t.start(picture(), &sink()).unwrap();
            t.finish(done(token, Ok(text), Vec::new()));
            let mut d = doc();
            d.add(o.clone());
            let copied = t.copy_all(&t.hidden_words(&d, origin)).unwrap();
            assert_eq!(copied.contains("[REDACTED]"), hides, "{o:?}: {copied:?}");
            assert_eq!(!copied.contains("secret"), hides, "{o:?}: {copied:?}");
            assert!(copied.contains("below"), "{o:?}: {copied:?}");
            // The straight lines run on over the next word.
            let longer = hides && matches!(o, Object::Shape(_));
            assert_eq!(!copied.contains("next"), longer, "{o:?}: {copied:?}");
            // Switched off, no line hides anything.
            t.set_pen_hides(false);
            let copied = t.copy_all(&t.hidden_words(&d, origin)).unwrap();
            assert_eq!(copied, "secret next\r\nbelow", "{o:?}");
            t.set_pen_hides(true);
            assert!(d.undo());
            let back = t.copy_all(&t.hidden_words(&d, origin)).unwrap();
            assert_eq!(back, "secret next\r\nbelow");
        }
    }

    /// A line on a code hides it, however thin, unless the setting is off.
    #[test]
    fn a_solid_line_across_a_code_hides_it() {
        let code = QrHit {
            text: "https://example.com/".into(),
            rect: r(40.0, 40.0, 144.0, 144.0).whole_pixels(),
        };
        let origin = Point { x: 100, y: 200 };
        for width in [12.0, 1.0] {
            let mut t = actions();
            let token = t.start(picture(), &sink()).unwrap();
            t.finish(done(token, Ok(lines(&[])), vec![code.clone()]));
            let mut d = doc();
            d.add(Object::Stroke(snip_draw::Stroke {
                points: vec![PointF { x: 130.0, y: 290.0 }, PointF { x: 250.0, y: 290.0 }].into(),
                color: snip_draw::Color {
                    a: 255,
                    ..snip_draw::Color::default()
                },
                width,
                highlighter: false,
            }));
            let hidden = |t: &TextActions| qr_hidden(&code, &t.hidden_codes(&d, origin));
            assert!(hidden(&t), "{width}");
            t.set_pen_hides(false);
            assert!(!hidden(&t));
        }
    }

    /// Codes that come after their words are kept while that scan is the one shown, and
    /// dropped once it was cancelled or another one started.
    #[test]
    fn late_codes_are_kept_only_by_the_scan_shown() {
        let hit = || QrHit {
            text: "https://example.com/late".into(),
            rect: Rect::default(),
        };
        let late = |token| done(token, Ok(Recognised::default()), vec![hit()]);
        let mut t = actions();
        let first = t.start(picture(), &sink()).unwrap();
        assert!(!t.late_codes(late(first)), "still running");
        t.finish(done(first, Ok(words(&["word"])), vec![]));
        assert!(t.late_codes(late(first)));
        assert_eq!(t.qr(), [hit()]);
        assert_eq!(t.copy_all(&[]).as_deref(), Some("word"));
        assert!(!t.late_codes(late(first)), "once only");
        let second = t.start(picture(), &sink()).unwrap();
        t.finish(done(second, Err(OcrError::NoLanguage), vec![]));
        assert!(!t.late_codes(late(first)), "of the scan before");
        assert!(t.late_codes(late(second)), "words not read");
        let third = t.start(picture(), &sink()).unwrap();
        t.finish(done(third, Ok(words(&["word"])), vec![]));
        t.cancel();
        assert!(!t.late_codes(late(third)), "cancelled");
        assert!(t.qr().is_empty());
    }

    /// A QR code under a Blur, a Pixelate or a black box, even partly, neither opens nor
    /// copies; moved off it, it does both again.
    #[test]
    fn a_qr_code_under_a_hiding_object_does_nothing() {
        let qr = [QrHit {
            text: "https://example.com/menu".into(),
            rect: Rect {
                left: 100,
                top: 100,
                right: 200,
                bottom: 200,
            },
        }];
        let partly = [r(180.0, 0.0, 400.0, 400.0)];
        assert_eq!(qr_click(&qr, ControlId::QrPrimary(0), &partly), None);
        assert_eq!(qr_click(&qr, ControlId::QrCopy(0), &partly), None);
        let beside = [r(201.0, 0.0, 400.0, 400.0)];
        assert_eq!(
            qr_click(&qr, ControlId::QrPrimary(0), &beside),
            Some(QrClick::Open("https://example.com/menu".into()))
        );
    }

    /// A chip's primary button hands Windows the address rebuilt from the parsed code,
    /// never the code's own text, and nothing for a code that is no clean address.
    #[test]
    fn a_click_opens_the_rebuilt_address_only() {
        let hit = |text: &str| QrHit {
            text: text.into(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 10,
                bottom: 10,
            },
        };
        let qr = [
            hit("tel:+39 090 555-0142"),
            hit("mailto:anna@example.com?bcc=x@evil.example"),
            hit("tel:555\" --a=1 --b=\"x"),
            hit("https://good.example@evil.example/"),
        ];
        let open = |i: u8| qr_click(&qr, ControlId::QrPrimary(i), &[]);
        assert_eq!(open(0), Some(QrClick::Open("tel:+390905550142".into())));
        assert_eq!(
            open(1),
            Some(QrClick::Open("mailto:anna@example.com".into()))
        );
        assert_eq!(open(2), None);
        assert_eq!(open(3), None);
        assert_eq!(
            qr_click(&qr, ControlId::QrCopy(2), &[]),
            Some(QrClick::Copy(qr[2].text.clone()))
        );
    }

    #[test]
    fn disabled_never_starts() {
        let calls = snip_ocr::calls();
        // The real recognition thread: nothing may reach it.
        let mut t = TextActions::new(false);
        assert_eq!(t.start(picture(), &sink()), None);
        assert_eq!(t.state(), &TextState::Off);
        assert_eq!(snip_ocr::calls(), calls);
        // Turned off at a capture: the same.
        let mut t = actions();
        t.set_enabled(false);
        assert_eq!(t.start(picture(), &sink()), None);
        assert!(jobs().is_empty());
    }

    #[test]
    fn queued_scans_belong_to_one_window_and_survive_take_and_restore() {
        let (mut a, mut b) = (actions(), actions());
        let first = a.start(picture(), &sink()).unwrap();
        let second = b.start(picture(), &sink()).unwrap();
        assert_ne!(first, second);
        let pending = |t: &TextActions| Arc::downgrade(t.interest.as_ref().unwrap());
        let (old, other) = (pending(&a), pending(&b));
        let events = crate::logging::events(|| {
            let hidden = b.take();
            a.start_opaque(picture(), &sink()).unwrap();
            assert!(old.upgrade().is_none());
            let next = pending(&a);
            a.cancel();
            assert!(next.upgrade().is_none());
            b.restore(hidden);
            assert!(other.upgrade().is_some());
            b.finish(done(second, Ok(words(&["restored"])), vec![]));
        });
        let owner = format!("token={second} ");
        let mut lines = events.lines().filter(|line| line.contains(&owner));
        assert!(
            lines.next().is_some_and(|line| line.contains("words")),
            "{events}"
        );
        assert!(lines.next().is_none(), "{events}");
        assert_eq!(b.copy_all(&[]).as_deref(), Some("restored"));
        assert!(other.upgrade().is_none());
    }

    #[test]
    fn only_opened_artwork_chooses_contrast_from_the_crop() {
        let picture = Arc::new(Bitmap {
            size: Size { w: 3, h: 1 },
            bgra: [[0, 0, 0, 255], [80; 4], [0; 4]].concat(),
        });
        let crop = Rect {
            left: 1,
            top: 0,
            right: 3,
            bottom: 1,
        };
        for opened_picture in [false, true] {
            let mut t = actions();
            t.opened_picture = opened_picture;
            t.start_shared(Arc::clone(&picture), Some(crop), &sink())
                .unwrap();
            let job = jobs().pop().unwrap();
            let scan = job.part().unwrap();
            if opened_picture {
                assert_eq!(scan.bgra, [80, 80, 80, 255, 0, 0, 0, 255]);
            } else {
                assert_eq!(scan.bgra, [80, 80, 80, 80, 255, 255, 255, 255]);
            }
        }
    }

    #[test]
    fn freeform_worker_receives_the_mask_and_returns_only_inside_words_with_qr() {
        fn recognise(job: Job, opaque: bool, owner: Weak<()>, deliver: Deliver) -> bool {
            assert!(owner.upgrade().is_some() && job.qr);
            let transparent = job
                .picture
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] == 0)
                .count();
            assert_eq!(transparent, if opaque { 0 } else { 430 });
            assert!(
                job.part_assuming_opaque(opaque)
                    .unwrap()
                    .bgra
                    .iter()
                    .all(|byte| *byte == 255)
            );
            let token = job.token;
            let hit = QrHit {
                text: "code".into(),
                rect: Rect {
                    left: 30,
                    top: 10,
                    right: 39,
                    bottom: 19,
                },
            };
            deliver(done(token, Ok(words(&["a", "b", "c"])), vec![hit]));
            true
        }

        // Negative desktop origin. At y=5 the triangle contains centres x=5 and 17 only.
        let mut shape = snip_geometry::FreeformPath::new();
        for (x, y) in [(-40, -20), (-1, -20), (-40, -1)] {
            shape.push(Point { x, y });
        }
        let path = shape.close().unwrap();
        let (send, received) = std::sync::mpsc::channel();
        let sink = TextSink::new(move |done| send.send(done).unwrap());
        let mut t = actions();
        t.submit_opaque = Some(recognise);
        for _ in 0..3 {
            // Same picture and answer, with the old overlay passes and with worker filtering.
            for old in [true, false] {
                let mut picture = path.mask();
                if old {
                    for pixel in picture.bgra.as_chunks_mut::<4>().0 {
                        if pixel[3] == 0 {
                            *pixel = [255; 4];
                        }
                    }
                    t.start_opaque(picture, &sink).unwrap();
                } else {
                    t.start_selection(picture, ScanMask::Freeform(path.clone()), true, &sink)
                        .unwrap();
                }
                let mut result = received.try_recv().unwrap();
                let text = result.text.as_mut().unwrap();
                assert_eq!(text.word_count(), if old { 3 } else { 2 });
                if old {
                    keep_inside(text, &path);
                }
                t.finish(result);
                assert_eq!(t.copy_all(&[]).as_deref(), Some("a b"));
                assert_eq!(t.qr()[0].text, "code");
            }
        }
    }

    #[test]
    fn opaque_submit_forwards_opacity_hint_only_on_opaque_paths() {
        use std::cell::RefCell;

        thread_local! {
            static FLAGS: RefCell<Vec<(bool, bool)>> = const { RefCell::new(Vec::new()) };
        }
        fn record(job: Job, opaque: bool, interest: Weak<()>, _done: Deliver) -> bool {
            assert!(interest.upgrade().is_some());
            FLAGS.with(|f| f.borrow_mut().push((job.qr, opaque)));
            true
        }

        let mut t = TextActions::with_submit(true, fake_submit);
        t.submit_opaque = Some(record);
        assert!(t.start(picture(), &sink()).is_some());
        assert!(t.start_text_only(picture(), &sink()).is_some());
        assert!(t.start_opaque(picture(), &sink()).is_some());
        assert!(t.start_text_only_opaque(picture(), &sink()).is_some());

        let got = FLAGS.with(|f| std::mem::take(&mut *f.borrow_mut()));
        assert_eq!(
            got,
            vec![(true, false), (false, false), (true, true), (false, true)]
        );
    }
}
