//! What the overlay and the editor keep the same of a Scan text scan: where its
//! picture lies, the words selected, and what a click on them does.
//!
//! Points are in the drawing's coordinates (the overlay's: virtual-desktop pixels; the
//! editor's: picture pixels), each window turning the pointer's into them its own way.
//! How the picture is read, how the window repaints and how it tells the user stay the
//! window's own.

use snip_draw::{Document, Object};
use snip_geometry::{Point, PointF, RectF};
use snip_render::{Chip, ControlId, ControlState, TextMenuKind};
use snip_text::{WordIndex, in_range, select_all, select_range, text_of, word_at};

use crate::text_actions::{TextActions, TextState, remove_redactions_under};

/// A window's scan of its picture; the words themselves are its [`TextActions`]'.
#[derive(Debug, Default)]
pub(crate) struct ScanState {
    /// Where the read picture's top-left lies in the drawing, once one is read.
    pub(crate) origin: Option<Point>,
    /// The words selected, first and last in reading order.
    pub(crate) selected: Option<(WordIndex, WordIndex)>,
    /// The word under the pointer, if any.
    pub(crate) hovered: Option<WordIndex>,
    /// Where the press that selects words went down, in the read picture's pixels.
    pub(crate) from: Option<PointF>,
    /// Changes whenever the words or their selection may have: the highlights repaint.
    pub(crate) revision: u64,
    /// The QR chip button under the pointer.
    pub(crate) chip_hover: Option<ControlId>,
    /// Where the text menu was opened (the drawing's coordinates): the redaction "Remove
    /// redaction" is for.
    pub(crate) menu_at: Option<PointF>,
    /// Quick redact was clicked before the words were in: it runs when they come.
    pub(crate) redact_when_ready: bool,
}

/// What a window does once a scan's result is in ([`ScanState::scan_done`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AfterScan {
    /// Quick redact was waiting for the words: it runs, its message in place of the
    /// scan's status.
    Redact,
    /// The scan's status: nothing found, or why it failed.
    Status(String),
    /// Words were found in Scan text mode: once, how to select them.
    Hint,
    /// Nothing to say.
    Quiet,
}

/// What "Quick redact" does now ([`ScanState::quick_redact`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QuickRedact {
    /// The words are in: it covers them at once.
    Now,
    /// A scan is under way: it covers them when its result comes.
    Waits,
    /// The scan failed: its message shows.
    Fails(String),
    /// No scan: one starts first.
    Scan,
}

impl ScanState {
    /// The state of a new scan: nothing read or selected; the revision moves on, so the
    /// highlights repaint.
    pub(crate) fn cleared(&self) -> ScanState {
        ScanState {
            revision: self.revision + 1,
            ..ScanState::default()
        }
    }

    /// No word is selected any more; the highlights repaint when one was. The words that
    /// were.
    pub(crate) fn deselect(&mut self) -> Option<(WordIndex, WordIndex)> {
        let was = self.selected.take();
        if was.is_some() {
            self.revision += 1;
        }
        was
    }

    /// [`ScanState::origin`] for placing redactions: 0, 0 with no scan (then there are no
    /// words either).
    pub(crate) fn drawing_origin(&self) -> PointF {
        self.origin.map_or(PointF { x: 0.0, y: 0.0 }, |o| PointF {
            x: o.x as f32,
            y: o.y as f32,
        })
    }

    /// Selects `selected`; whether that changed anything (the highlights repaint).
    fn select(&mut self, selected: Option<(WordIndex, WordIndex)>) -> bool {
        if selected == self.selected {
            return false;
        }
        self.selected = selected;
        self.revision += 1;
        true
    }

    /// The recognised word under `at` (the drawing's coordinates), or `None` without a ready
    /// scan or outside every word.
    pub(crate) fn word_under(&self, text: &TextActions, at: PointF) -> Option<WordIndex> {
        let (TextState::Ready { text, .. }, Some(origin)) = (text.state(), self.origin) else {
            return None;
        };
        word_at(text, part_point(at, origin))
    }

    /// Updates which recognised word lies under the pointer (`at`, in the drawing's
    /// coordinates; `None` when not hovering text). Whether the hovered word changed.
    pub(crate) fn hover(&mut self, text: &TextActions, at: Option<PointF>) -> bool {
        let next = at.and_then(|p| self.word_under(text, p));
        if next == self.hovered {
            return false;
        }
        self.hovered = next;
        self.revision += 1;
        true
    }

    /// A press (`start`) or a drag to `at` in Scan text mode: the press selects the word
    /// under it (none off the words); the drag selects the words from the press's to
    /// `at`'s, in reading order. Whether the selection changed.
    pub(crate) fn select_words(&mut self, text: &TextActions, at: PointF, start: bool) -> bool {
        let (TextState::Ready { text, .. }, Some(origin)) = (text.state(), self.origin) else {
            return false;
        };
        let at = part_point(at, origin);
        let selected = if start {
            self.from = Some(at);
            word_at(text, at).map(|w| (w, w))
        } else {
            let Some(from) = self.from else { return false };
            select_range(text, from, at)
        };
        let hover_cleared = self.hovered.take().is_some();
        let changed = self.select(selected);
        if hover_cleared && !changed {
            self.revision += 1;
        }
        changed || hover_cleared
    }

    /// Ctrl+A in Scan text mode: every word is selected. Whether the selection changed.
    pub(crate) fn select_all_words(&mut self, text: &TextActions) -> bool {
        let TextState::Ready { text, .. } = text.state() else {
            return false;
        };
        self.select(select_all(text))
    }

    /// The selected words as text, those `doc` hides as `[REDACTED]`; `None`
    /// with none selected.
    pub(crate) fn selected_text(&self, scan: &TextActions, doc: &Document) -> Option<String> {
        let (TextState::Ready { text, .. }, Some(range), Some(origin)) =
            (scan.state(), self.selected, self.origin)
        else {
            return None;
        };
        Some(text_of(text, range, &scan.hidden_words(doc, origin)))
    }

    /// "Copy all text": every word, those `doc` hides as `[REDACTED]`; with
    /// none, the scan's status instead; `None` with no scan or nothing to say.
    pub(crate) fn all_text(
        &self,
        text: &TextActions,
        doc: &Document,
    ) -> Option<Result<String, String>> {
        let origin = self.origin?;
        match text.copy_all(&text.hidden_words(doc, origin)) {
            Some(all) => Some(Ok(all)),
            None => text.status().map(Err),
        }
    }

    /// A right-click at `at` in Scan text mode, where the window lets the text menu open:
    /// on a redaction of `doc` the menu's kind is [`TextMenuKind::Redaction`]; on a
    /// recognised word or between two selected ones [`TextMenuKind::Word`], the word selected
    /// first unless it already is. `None` elsewhere: no text menu. Where it opens
    /// is kept for Remove redaction.
    pub(crate) fn open_menu(
        &mut self,
        text: &TextActions,
        doc: &Document,
        at: PointF,
    ) -> Option<TextMenuKind> {
        let on_redaction = redaction_under(doc, at);
        if !on_redaction {
            let (TextState::Ready { text, .. }, Some(origin)) = (text.state(), self.origin) else {
                return None;
            };
            let at = part_point(at, origin);
            let selected = match (word_at(text, at), self.selected) {
                (Some(w), Some((first, last))) if first <= w && w <= last => self.selected,
                (Some(w), _) => Some((w, w)),
                (None, Some(range)) if in_range(text, range, at) => self.selected,
                (None, _) => return None,
            };
            let hover_cleared = self.hovered.take().is_some();
            if selected != self.selected || hover_cleared {
                self.selected = selected;
                self.revision += 1;
            }
        } else if self.hovered.take().is_some() {
            self.revision += 1;
        }
        self.menu_at = Some(at);
        Some(if on_redaction {
            TextMenuKind::Redaction
        } else {
            TextMenuKind::Word
        })
    }

    /// A scan's result was taken ([`TextActions::finish`]): no word is selected, no chip
    /// hovered, and the highlights repaint. Then what the window does, in Scan text mode
    /// or not (`scan_text_on`).
    pub(crate) fn scan_done(&mut self, text: &TextActions, scan_text_on: bool) -> AfterScan {
        self.selected = None;
        self.hovered = None;
        self.revision += 1;
        self.chip_hover = None;
        if std::mem::take(&mut self.redact_when_ready)
            && matches!(text.state(), TextState::Ready { .. })
        {
            return AfterScan::Redact;
        }
        match text.status() {
            Some(status) => AfterScan::Status(status),
            None if scan_text_on => AfterScan::Hint,
            None => AfterScan::Quiet,
        }
    }

    /// "Quick redact" clicked: what it does, the words found or not, and whether the
    /// window's picture is still on its way to the recogniser (`reading`). A scan under
    /// way is waited for.
    pub(crate) fn quick_redact(&mut self, text: &TextActions, reading: bool) -> QuickRedact {
        match text.state() {
            TextState::Ready { .. } => QuickRedact::Now,
            TextState::Running { .. } => {
                self.redact_when_ready = true;
                QuickRedact::Waits
            }
            _ if reading => {
                self.redact_when_ready = true;
                QuickRedact::Waits
            }
            TextState::Failed { message, .. } => QuickRedact::Fails(message.clone()),
            TextState::Off => QuickRedact::Scan,
        }
    }
}

/// `at` (the drawing's coordinates) in the pixels of the read picture, whose top-left lies
/// at `origin`.
fn part_point(at: PointF, origin: Point) -> PointF {
    PointF {
        x: at.x - origin.x as f32,
        y: at.y - origin.y as f32,
    }
}

/// Whether a redaction of `doc` lies under `at` (edges count): what a right-click on it in
/// Scan text mode offers to remove.
pub(crate) fn redaction_under(doc: &Document, at: PointF) -> bool {
    doc.objects().any(|(_, o)| {
        matches!(o, Object::Redaction(r)
            if at.x >= r.rect.left && at.x <= r.rect.right
                && at.y >= r.rect.top && at.y <= r.rect.bottom)
    })
}

/// The text menu's "Remove redaction": takes away the redactions of `doc` at `at`, one
/// undo step ([`remove_redactions_under`]).
pub(crate) fn remove_redactions_at(doc: &mut Document, at: PointF) -> &'static str {
    let point = RectF {
        left: at.x,
        top: at.y,
        right: at.x,
        bottom: at.y,
    };
    remove_redactions_under(doc, point)
}

/// The QR chip of `chips` under `p` (the last painted, on top, first), and its button
/// there if any.
pub(crate) fn chip_at(chips: &[Chip], p: Point) -> Option<(&Chip, Option<ControlId>)> {
    chips
        .iter()
        .rev()
        .find(|c| c.rect.contains(p))
        .map(|c| (c, c.hit(p)))
}

/// Shows button `id` of `chips` in `state` (pressed, or at rest).
pub(crate) fn chip_look(chips: &mut [Chip], id: ControlId, state: ControlState) {
    for c in chips {
        for b in c.primary.iter_mut().chain(std::iter::once(&mut c.copy)) {
            if b.id == id {
                b.state = state;
            }
        }
    }
}
