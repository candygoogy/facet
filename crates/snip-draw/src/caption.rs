//! Rich text stays in the document. Offsets are UTF-8 boundaries, like String.
use crate::{Color, Shape, ShapeKind, TextBox};
use snip_geometry::PointF;
use std::ops::Range;

/// The fonts offered by both annotation toolbars.
pub const CAPTION_FONTS: &[&str] = &[
    "Segoe UI",
    "Arial",
    "Calibri",
    "Cambria",
    "Consolas",
    "Georgia",
    "Impact",
    "Times New Roman",
    "Verdana",
];

/// Formatting at an insertion point or over a range of text.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct LetterStyle {
    /// DirectWrite font family.
    pub family: &'static str,
    /// Size in picture pixels.
    pub size: u16,
    /// Foreground ink.
    pub color: Color,
    /// Marker behind the glyphs.
    pub highlight: Option<Color>,
    /// Heavy type.
    pub bold: bool,
    /// Slanted type.
    pub italic: bool,
    /// Underlined type.
    pub underline: bool,
}

impl Default for LetterStyle {
    fn default() -> Self {
        Self {
            family: CAPTION_FONTS[0],
            size: 28,
            color: Color {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
            highlight: None,
            bold: false,
            italic: false,
            underline: false,
        }
    }
}

/// Horizontal alignment of a caption's lines.
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, Hash)]
pub enum Alignment {
    /// Flush left.
    #[default]
    Left,
    /// Centred.
    Center,
    /// Flush right.
    Right,
}

impl TextBox {
    /// Geometry shared by handles, pointer input and damage tracking.
    pub fn frame(&self) -> Shape {
        Shape {
            kind: ShapeKind::Rectangle,
            a: PointF {
                x: self.rect.left,
                y: self.rect.top,
            },
            b: PointF {
                x: self.rect.right,
                y: self.rect.bottom,
            },
            angle: self.angle,
            ..Default::default()
        }
    }

    /// Keep the caret and end letters inside the usable part of the frame.
    /// The gap is in screen DIPs and never affects wrapping or export.
    pub fn edit_frame(&self, scale: f32) -> Shape {
        let r = self.rect.grow(8. * scale);
        Shape {
            a: PointF {
                x: r.left,
                y: r.top,
            },
            b: PointF {
                x: r.right,
                y: r.bottom,
            },
            ..self.frame()
        }
    }

    /// Move and Rotate share a pill centred above the frame. Like the
    /// frame corners, the centres here precede rotation about the box.
    pub fn edit_handles(&self, scale: f32) -> (PointF, PointF) {
        let frame = self.edit_frame(scale);
        let x = frame.centre().x;
        let y = frame.a.y - frame.width * 0.5 - crate::ROTATION_HANDLE_DIP * scale;
        (
            PointF {
                x: x - 11. * scale,
                y,
            },
            PointF {
                x: x + 11. * scale,
                y,
            },
        )
    }

    /// Bounding rectangle including any rotation, without editing marks.
    pub fn bounds(&self) -> snip_geometry::RectF {
        crate::hit::around(self.frame().corners())
    }

    /// Damage includes glyph overhang, the controls, the short alignment
    /// marks and the degree label on the opposite edge during rotation.
    pub fn edit_bounds(&self) -> snip_geometry::RectF {
        let reach = match self.feedback {
            crate::TextFeedback::Rotating { .. } => 52.,
            _ => crate::ROTATION_HANDLE_DIP + 26.,
        };
        self.bounds()
            .grow((self.handle_scale * reach).max(self.em()))
    }

    /// Convert a picture point to the unrotated text frame.
    pub fn local(&self, p: PointF) -> PointF {
        crate::rotate_about(p, self.frame().centre(), -self.angle)
    }

    /// Style of the character starting at this byte, or the final style at end.
    pub fn style_at(&self, byte: usize) -> LetterStyle {
        let i = self.changes.partition_point(|(start, _)| *start <= byte);
        if i == 0 {
            self.style
        } else {
            self.changes[i - 1].1
        }
    }

    /// Largest em, in picture pixels.
    pub fn em(&self) -> f32 {
        f32::from(
            self.changes
                .iter()
                .map(|(_, s)| s.size)
                .fold(self.style.size, u16::max),
        )
    }

    /// Each distinct run, in order.
    pub fn runs(&self) -> impl Iterator<Item = (Range<usize>, LetterStyle)> + '_ {
        std::iter::once((0, self.style))
            .chain(self.changes.iter().copied())
            .enumerate()
            .map(|(i, (start, style))| {
                (
                    start..self.changes.get(i).map_or(self.text.len(), |r| r.0),
                    style,
                )
            })
    }

    fn coalesce(&mut self) {
        let mut last = self.style;
        self.changes.retain(|&(start, style)| {
            if start == 0 {
                self.style = style;
            }
            let keep = start > 0 && start < self.text.len() && last != style;
            last = style;
            keep
        });
    }

    /// Replace a selection without changing the style of either neighbour.
    pub fn replace_text(&mut self, range: Range<usize>, value: &str, style: LetterStyle) {
        let after = self.style_at(range.end);
        let pos = self
            .changes
            .partition_point(|(start, _)| *start < range.start);
        self.changes
            .retain(|&(start, _)| start < range.start || start > range.end);
        for (start, _) in &mut self.changes[pos..] {
            *start = *start - range.len() + value.len();
        }
        self.text.replace_range(range.clone(), value);
        let end = range.start + value.len();
        if end < self.text.len() {
            self.changes.insert(pos, (end, after));
        }
        if !value.is_empty() {
            self.changes.insert(pos, (range.start, style));
        }
        if self.text.is_empty() {
            self.style = style;
        }
        self.coalesce();
    }

    /// Change one attribute without flattening any other mixed attributes.
    pub fn format(&mut self, range: Range<usize>, apply: impl Fn(&mut LetterStyle)) {
        for edge in [range.start, range.end] {
            if edge > 0
                && edge < self.text.len()
                && let Err(i) = self.changes.binary_search_by_key(&edge, |r| r.0)
            {
                self.changes.insert(i, (edge, self.style_at(edge)));
            }
        }
        if range.start == 0 {
            apply(&mut self.style);
        }
        for (start, style) in &mut self.changes {
            if range.contains(start) {
                apply(style);
            }
        }
        self.coalesce();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_and_formatting_preserve_neighbours_across_utf8_boundaries() {
        let mut t = TextBox {
            text: "Aé🦉B".into(),
            ..Default::default()
        };
        t.format(1..7, |s| s.bold = true);
        t.format(3..8, |s| s.italic = true);
        let plain = t.style;
        t.replace_text(1..3, "漢", plain);
        assert_eq!(t.text, "A漢🦉B");
        assert_eq!(t.changes.len(), 2);
        assert!(t.style_at(4).bold && t.style_at(4).italic);
        assert!(!t.style_at(8).bold && t.style_at(8).italic);
        t.replace_text(4..9, "", plain);
        assert!(t.changes.is_empty());
    }
}
