//! A preedit is visible in the draft but adds no undo step until accepted.
//! Keep the old selection and its complete rich text, even across many updates.
use super::{CaptionCaret, Edit, Effect, FormatMenu, Markup, Object, PointF, history};

impl Markup {
    pub(crate) fn ime_typing(&self) -> bool {
        self.editing_label() && !self.caption_menu_open() && self.format.menu == FormatMenu::Closed
    }

    pub(crate) fn composing(&self) -> bool {
        self.draft.as_ref().is_some_and(|d| d.before_ime.is_some())
    }

    pub(crate) fn ime_caret(&self) -> Option<(PointF, PointF)> {
        let Object::Text(t) = self.tools.in_progress()? else {
            return None;
        };
        snip_render::caption_caret(t)
    }

    pub(crate) fn start_composition(&mut self) {
        if let Some(d) = &mut self.draft
            && d.before_ime.is_none()
        {
            d.high = None;
            d.before_ime = Some(Box::new(history::State::new(d, self.format.style)));
        }
    }

    /// One IMM update can commit a prefix and begin a new preedit together.
    /// Restore the original selection before replacing it with either one.
    pub(crate) fn compose(&mut self, result: &str, preedit: &str, cursor: usize) -> Effect {
        let Some(d) = &mut self.draft else {
            return Effect::None;
        };
        if let Some(before) = d.before_ime.take() {
            before.restore(d, &mut self.format.style);
        } else if result.is_empty() && preedit.is_empty() {
            return Effect::None;
        }
        d.high = None;
        let style = self.format.style;
        if !result.is_empty() {
            d.checkpoint(Edit::Single, style);
            d.insert(result, style);
        }
        if !preedit.is_empty() {
            d.before_ime = Some(Box::new(history::State::new(d, style)));
            let start = d.range().start;
            d.insert(preedit, style);
            // IMM counts UTF-16 units. Clamp a malformed offset inside a surrogate
            // pair to its leading edge, never into a UTF-8 character.
            let mut left = cursor;
            let offset = preedit
                .chars()
                .take_while(|ch| {
                    if let Some(n) = left.checked_sub(ch.len_utf16()) {
                        left = n;
                        true
                    } else {
                        false
                    }
                })
                .map(char::len_utf8)
                .sum::<usize>();
            d.mark = start + offset;
            d.cursor = if offset == 0 {
                CaptionCaret::at(start)
            } else {
                CaptionCaret::after(d.mark)
            };
        }
        self.show_label(true)
    }

    /// If the IME has no final result on a handoff, keep exactly what is visible.
    pub(crate) fn keep_composition(&mut self) {
        if let Some(d) = &mut self.draft
            && let Some(before) = d.before_ime.take()
        {
            d.finish_format(*before, self.format.style);
        }
    }
}
