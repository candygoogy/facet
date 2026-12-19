//! Text belongs to the drawing. Keep the caret and unfinished edits out of
//! the document so a whole typing session costs one undo step.
use super::{Effect, Markup, Object, PointF, Rect, RectF};
use snip_draw::{Color, ObjectId, TextBox};
use snip_render::annotation_width;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};

#[derive(Debug, Clone)]
pub(super) struct Draft {
    id: Option<ObjectId>,
    anchor: PointF,
    clip: Rect,
    label: TextBox,
    cursor: usize,
    high: Option<u16>,
}

impl Draft {
    fn layout(&mut self) {
        let t = &mut self.label;
        let width = annotation_width(&t.text, t.size).ceil().max(t.size) + 4.0;
        let height = (t.text.split('\n').count() as f32 * t.size * 1.4).ceil();
        let left = self
            .anchor
            .x
            .min(self.clip.right as f32 - width)
            .max(self.clip.left as f32);
        let top = self
            .anchor
            .y
            .min(self.clip.bottom as f32 - height)
            .max(self.clip.top as f32);
        t.rect = RectF {
            left,
            top,
            right: left + width,
            bottom: top + height,
        };
    }

    fn insert(&mut self, ch: char) {
        self.label.text.insert(self.cursor, ch);
        self.cursor += ch.len_utf8();
    }

    fn character(&mut self, unit: u16) -> bool {
        if (0xd800..=0xdbff).contains(&unit) {
            self.high = Some(unit);
            return false;
        }
        let ch = if (0xdc00..=0xdfff).contains(&unit) {
            self.high
                .take()
                .and_then(|high| char::decode_utf16([high, unit]).next()?.ok())
        } else {
            self.high = None;
            char::from_u32(u32::from(unit))
        };
        let Some(ch) = ch.filter(|c| !c.is_control()) else {
            return false;
        };
        self.insert(ch);
        true
    }

    fn navigate(&mut self, vk: u16) {
        if ![
            VK_LEFT, VK_RIGHT, VK_HOME, VK_END, VK_BACK, VK_DELETE, VK_UP, VK_DOWN,
        ]
        .iter()
        .any(|key| key.0 == vk)
        {
            return;
        }
        let s = &self.label.text;
        let i = self.cursor;
        let start = s[..i].rfind('\n').map_or(0, |p| p + 1);
        let end = s[i..].find('\n').map_or(s.len(), |p| i + p);
        let prev = || s[..i].char_indices().next_back().map_or(0, |(p, _)| p);
        self.cursor = match vk {
            k if k == VK_LEFT.0 => prev(),
            k if k == VK_RIGHT.0 => i + s[i..].chars().next().map_or(0, char::len_utf8),
            k if k == VK_HOME.0 => start,
            k if k == VK_END.0 => end,
            k if k == VK_BACK.0 && i > 0 => {
                let p = prev();
                self.label.text.remove(p);
                p
            }
            k if k == VK_DELETE.0 && i < s.len() => {
                self.label.text.remove(i);
                i
            }
            k if k == VK_UP.0 || k == VK_DOWN.0 => {
                let target = if k == VK_UP.0 && start > 0 {
                    s[..start - 1].rfind('\n').map_or(0, |p| p + 1)
                } else if k == VK_DOWN.0 && end < s.len() {
                    end + 1
                } else {
                    return;
                };
                let col = s[start..i].chars().count();
                target
                    + s[target..]
                        .chars()
                        .take_while(|&c| c != '\n')
                        .take(col)
                        .map(char::len_utf8)
                        .sum::<usize>()
            }
            _ => i,
        }
    }
}

impl Markup {
    pub(crate) fn editing_label(&self) -> bool {
        self.draft.is_some()
    }

    pub(crate) fn label_modified(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|d| match d.id.and_then(|id| self.doc.get(id)) {
                Some(Object::Text(original)) => original != &d.label,
                _ => !d.label.text.trim().is_empty(),
            })
    }

    pub(super) fn begin_label(&mut self, at: PointF, clip: Rect) -> Effect {
        let existing = self.doc.objects().rev().find_map(|(id, o)| {
            let Object::Text(t) = o else { return None };
            let r = t.rect;
            (at.x >= r.left && at.x < r.right && at.y >= r.top && at.y < r.bottom)
                .then(|| (id, t.clone()))
        });
        let (id, label) = match existing {
            Some((id, t)) => (Some(id), t),
            None => (
                None,
                TextBox {
                    rect: RectF {
                        left: at.x,
                        top: at.y,
                        right: at.x,
                        bottom: at.y,
                    },
                    size: (28.0 * self.tools.handle_scale()).clamp(12.0, 96.0),
                    text: String::new(),
                    color: Color {
                        r: 255,
                        g: 255,
                        b: 255,
                        a: 255,
                    },
                    caret: None,
                },
            ),
        };
        let anchor = PointF {
            x: label.rect.left,
            y: label.rect.top,
        };
        self.draft = Some(Draft {
            id,
            anchor,
            clip,
            cursor: label.text.len(),
            label,
            high: None,
        });
        self.show_label(id.is_none())
    }

    fn show_label(&mut self, layout: bool) -> Effect {
        let Some(draft) = self.draft.as_mut() else {
            return Effect::None;
        };
        if layout {
            draft.layout();
        }
        let mut preview = draft.label.clone();
        preview.caret = Some(draft.cursor);
        self.tools.preview_text(&self.doc, draft.id, preview);
        self.absorb(Effect::Redraw, None)
    }

    pub(crate) fn label_char(&mut self, unit: u16) -> Effect {
        if self.draft.as_mut().is_some_and(|d| d.character(unit)) {
            self.show_label(true)
        } else {
            Effect::None
        }
    }

    /// Keep printable keys away from window shortcuts. Windows delivers
    /// translated characters separately, including dead keys and AltGr.
    pub(crate) fn label_key(
        &mut self,
        vk: u16,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> Option<Effect> {
        if ctrl && !alt && vk == u16::from(b'Z') && self.editing_label() && !self.label_modified() {
            return Some(self.finish_label(false));
        }
        let draft = self.draft.as_mut()?;
        if alt && !ctrl {
            return None;
        }
        if ctrl && !alt {
            match vk {
                0xbb | 0x6b => draft.label.size = (draft.label.size + 2.0).min(256.0),
                0xbd | 0x6d => draft.label.size = (draft.label.size - 2.0).max(8.0),
                // Let the window handle Copy, Save, Pin, Undo/Redo, Blur, Select.
                0x43 | 0x53 | 0x54 | 0x5a | 0x59 | 0x55 | 0x57 => return None,
                _ => return Some(Effect::None),
            }
            return Some(self.show_label(true));
        }
        if vk == VK_ESCAPE.0 {
            return Some(self.finish_label(false));
        }
        if vk == VK_RETURN.0 {
            if !shift {
                return Some(self.finish_label(true));
            }
            draft.insert('\n');
            return Some(self.show_label(true));
        }
        let old = draft.cursor;
        let len = draft.label.text.len();
        draft.navigate(vk);
        let changed = len != draft.label.text.len();
        Some(if changed || old != draft.cursor {
            self.show_label(changed)
        } else {
            Effect::None
        })
    }

    pub(crate) fn finish_label(&mut self, commit: bool) -> Effect {
        let Some(draft) = self.draft.take() else {
            return Effect::None;
        };
        self.tools.end_text_preview();
        self.absorb(Effect::Redraw, None);
        if !commit {
            return Effect::Redraw;
        }
        let empty = draft.label.text.trim().is_empty();
        let label = Object::Text(draft.label);
        match draft.id {
            Some(id) if empty => {
                self.doc.remove(id);
            }
            Some(id) if self.doc.get(id) == Some(&label) => return Effect::Redraw,
            Some(id) => {
                self.doc.replace(id, label);
            }
            None if empty => return Effect::Redraw,
            None => {
                self.doc.add(label);
            }
        }
        self.refresh_toolbar();
        Effect::Changed
    }
}
