//! A draft has its own history. Only committing the caption touches the document.
use super::{CaptionCaret, Draft, Effect, LetterStyle, Markup, PointF, TextBox};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Edit {
    Typing,
    Backspace,
    Delete,
    Single,
}

#[derive(Clone, Debug)]
pub(super) struct State {
    label: TextBox,
    anchor: PointF,
    cursor: CaptionCaret,
    mark: usize,
    style: LetterStyle,
}

impl State {
    pub(super) fn new(d: &Draft, style: LetterStyle) -> Self {
        Self {
            label: d.label.clone(),
            anchor: d.anchor,
            cursor: d.cursor,
            mark: d.mark,
            style,
        }
    }

    fn bytes(&self) -> usize {
        self.label.text.len() + std::mem::size_of_val(self.label.changes.as_slice())
    }

    pub(super) fn restore(self, d: &mut Draft, style: &mut LetterStyle) {
        d.label = self.label;
        d.anchor = self.anchor;
        d.cursor = self.cursor;
        d.mark = self.mark;
        *style = self.style;
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct History {
    back: VecDeque<State>,
    ahead: Vec<State>,
    group: Option<(Edit, Instant)>,
    gesture: Option<Box<State>>,
}

impl History {
    fn record(&mut self, state: State) {
        self.ahead.clear();
        // Keep one large paste undoable without retaining dozens of copies.
        let mut bytes = state.bytes() + self.back.iter().map(State::bytes).sum::<usize>();
        while (self.back.len() >= 64 || bytes > 4 * 1024 * 1024)
            && let Some(old) = self.back.pop_front()
        {
            bytes -= old.bytes();
        }
        self.back.push_back(state);
    }

    pub(super) fn split(&mut self) {
        self.group = None;
    }
}

impl Draft {
    pub(super) fn checkpoint(&mut self, edit: Edit, style: LetterStyle) {
        let now = Instant::now();
        let same = edit != Edit::Single
            && self.history.group.is_some_and(|(kind, at)| {
                kind == edit && now.duration_since(at) < Duration::from_millis(900)
            });
        if !same {
            self.history.record(State::new(self, style));
        }
        self.history.group = Some((edit, now));
    }

    /// Re-selecting the same face, size or colour leaves Redo intact.
    pub(super) fn finish_format(&mut self, before: State, style: LetterStyle) {
        if before.label != self.label || before.style != style {
            self.history.split();
            self.history.record(before);
        }
    }

    pub(super) fn begin_gesture(&mut self, style: LetterStyle) {
        self.history.gesture = Some(Box::new(State::new(self, style)));
    }

    pub(super) fn end_gesture(&mut self) {
        if let Some(before) = self.history.gesture.take()
            && before.label != self.label
        {
            self.history.record(*before);
        }
    }
}

impl Markup {
    pub(in crate::markup) fn history_buttons(&self) -> (bool, bool) {
        self.draft.as_ref().map_or_else(
            || (self.doc.can_undo(), self.doc.can_redo()),
            |d| (!d.history.back.is_empty(), !d.history.ahead.is_empty()),
        )
    }

    pub(in crate::markup) fn label_history(&mut self, redo: bool) -> Effect {
        let Some(d) = &mut self.draft else {
            return Effect::None;
        };
        let state = if redo {
            d.history.ahead.pop()
        } else {
            d.history.back.pop_back()
        };
        let Some(mut state) = state else {
            return Effect::None;
        };
        std::mem::swap(&mut d.label, &mut state.label);
        std::mem::swap(&mut d.anchor, &mut state.anchor);
        std::mem::swap(&mut d.cursor, &mut state.cursor);
        std::mem::swap(&mut d.mark, &mut state.mark);
        std::mem::swap(&mut self.format.style, &mut state.style);
        self.format.align = d.label.alignment;
        self.format.plain = d.label.plain;
        self.format.menu = snip_render::FormatMenu::Closed;
        d.drag = None;
        d.high = None;
        d.last_click = None;
        d.history.split();
        d.history.gesture = None;
        if redo {
            d.history.back.push_back(state);
        } else {
            d.history.ahead.push(state);
        }
        self.show_label(false)
    }
}
