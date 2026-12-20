//! Pointer and keyboard selection use UTF-8 byte offsets, including over shaped text.
use super::{Draft, Drag, LetterStyle, Point, PointF};
use snip_render::{CaptionCaret, CaptionMove, caption_hit, caption_move};
use std::ops::Range;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK};

fn word_at(text: &str, index: usize) -> Range<usize> {
    text.split_word_bound_indices()
        .find_map(|(i, part)| (index < i + part.len()).then_some(i..i + part.len()))
        .unwrap_or(text.len()..text.len())
}

#[derive(Debug, Clone, Copy)]
pub(in crate::markup) struct Click {
    point: Point,
    time: Instant,
    double: bool,
}

impl Click {
    pub(super) fn first(point: Point, time: Instant) -> Self {
        Self {
            point,
            time,
            double: false,
        }
    }

    pub(super) fn follows(&self, p: Point, now: Instant) -> bool {
        // SAFETY: read-only system queries. Compare client pixels before editor zoom.
        unsafe {
            now.duration_since(self.time) <= Duration::from_millis(u64::from(GetDoubleClickTime()))
                && p.x.abs_diff(self.point.x) <= (GetSystemMetrics(SM_CXDOUBLECLK) / 2) as u32
                && p.y.abs_diff(self.point.y) <= (GetSystemMetrics(SM_CYDOUBLECLK) / 2) as u32
        }
    }
}

fn paragraph_at(text: &str, index: usize) -> Range<usize> {
    let start = text[..index].rfind('\n').map_or(0, |i| i + 1);
    let end = text[index..].find('\n').map_or(text.len(), |i| index + i);
    start..end
}

/// Store the original unit so reversing a drag never drops half a word.
#[derive(Debug, Clone)]
pub(super) enum SelectionUnit {
    Character,
    Word(Range<usize>),
    Paragraph(Range<usize>),
}

impl SelectionUnit {
    pub(super) fn extend(
        &self,
        label: &snip_draw::TextBox,
        mark: usize,
        at: PointF,
    ) -> (usize, CaptionCaret) {
        let hit = caption_hit(label, at);
        let (anchor, next) = match self {
            Self::Character => return (mark, hit.position()),
            Self::Word(range) | Self::Paragraph(range) if range.contains(&hit.character) => {
                return (range.start, CaptionCaret::after(range.end));
            }
            Self::Word(range) => (range, word_at(&label.text, hit.character)),
            Self::Paragraph(range) => (range, paragraph_at(&label.text, hit.character)),
        };
        if next.start < anchor.start {
            (anchor.end, CaptionCaret::at(next.start))
        } else {
            (anchor.start, CaptionCaret::after(next.end))
        }
    }
}

impl Draft {
    pub(super) fn select(
        &mut self,
        p: Point,
        at: PointF,
        shift: bool,
        previous: Option<Click>,
    ) -> Drag {
        let now = Instant::now();
        let hit = caption_hit(&self.label, at);
        let unit = if shift {
            self.cursor = hit.position();
            SelectionUnit::Character
        } else if let Some(last) = previous.filter(|c| c.follows(p, now)) {
            let range = if last.double {
                paragraph_at(&self.label.text, hit.character)
            } else {
                word_at(&self.label.text, hit.character)
            };
            self.mark = range.start;
            self.cursor = CaptionCaret::after(range.end);
            if last.double {
                SelectionUnit::Paragraph(range)
            } else {
                self.last_click = Some(Click {
                    double: true,
                    ..Click::first(p, now)
                });
                SelectionUnit::Word(range)
            }
        } else {
            self.cursor = hit.position();
            self.mark = self.cursor.offset;
            self.last_click = Some(Click::first(p, now));
            SelectionUnit::Character
        };
        Drag::Select { last: at, unit }
    }

    // Ctrl+Right skips following spaces. Ctrl+Left skips preceding spaces.
    pub(super) fn word_edge(&self, forward: bool) -> usize {
        let s = &self.label.text;
        if forward {
            let end = word_at(s, self.cursor.offset).end;
            s.len() - s[end..].trim_start().len()
        } else {
            let end = s[..self.cursor.offset].trim_end().len();
            word_at(s, end.saturating_sub(1)).start
        }
    }

    pub(super) fn navigate(&mut self, vk: u16, shift: bool, style: LetterStyle) -> bool {
        let i = self.cursor.offset;
        let s = &self.label.text;
        let prev = || {
            s[..i]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(p, _)| p)
        };
        let next = || i + s[i..].graphemes(true).next().map_or(0, str::len);
        let selected = self.range();
        self.cursor = match vk {
            k if k == VK_LEFT.0 => CaptionCaret::at(if shift || selected.is_empty() {
                prev()
            } else {
                selected.start
            }),
            k if k == VK_RIGHT.0 => {
                let end = if shift || selected.is_empty() {
                    next()
                } else {
                    selected.end
                };
                if s[..end].ends_with('\n') {
                    CaptionCaret::at(end)
                } else {
                    CaptionCaret::after(end)
                }
            }
            k if k == VK_HOME.0 => caption_move(&self.label, self.cursor, CaptionMove::Home),
            k if k == VK_END.0 => caption_move(&self.label, self.cursor, CaptionMove::End),
            k if k == VK_UP.0 => caption_move(&self.label, self.cursor, CaptionMove::Up),
            k if k == VK_DOWN.0 => caption_move(&self.label, self.cursor, CaptionMove::Down),
            k if k == VK_DELETE.0 || k == VK_BACK.0 => {
                if selected.is_empty() {
                    self.mark = if k == VK_BACK.0 { prev() } else { next() };
                }
                self.insert("", style);
                return true;
            }
            _ => return false,
        };
        self.history.split();
        if !shift {
            self.mark = self.cursor.offset;
        }
        true
    }
}
