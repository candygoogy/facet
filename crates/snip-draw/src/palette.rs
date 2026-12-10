//! The colour palette of the pen, highlighter and shapes flyouts, and the default style.
//!
//! The names are Snipping Tool's 30 colour names in the order the editor shows
//! them. The values are guesses
//! from the names until Snipping Tool's are observed. TODO(F7 observe): palette values.

use crate::object::{BLUR_DEFAULT_STRENGTH, Color};
use crate::tools::{BlurStyle, BlurToolLook, Style};

/// A palette entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamedColor {
    /// The name shown in the tooltip and read by Narrator.
    pub name: &'static str,
    /// The colour, opaque.
    pub color: Color,
}

const fn named(name: &'static str, rgb: u32) -> NamedColor {
    NamedColor {
        name,
        color: Color {
            r: (rgb >> 16) as u8,
            g: (rgb >> 8) as u8,
            b: rgb as u8,
            a: 255,
        },
    }
}

/// The 30 colours, row by row of the 6 × 5 swatch grid.
pub const PALETTE: [NamedColor; 30] = [
    named("Black", 0x000000),
    named("Iron grey", 0x3b3a39),
    named("Dark grey", 0x605e5c),
    named("Grey", 0x8a8886),
    named("Silver", 0xc8c6c4),
    named("White", 0xffffff),
    named("Red", 0xe81224),
    named("Red-orange", 0xf7630c),
    named("Orange", 0xff8c00),
    named("Gold", 0xffb900),
    named("Yellow", 0xfce100),
    named("Pastel yellow", 0xfff4a3),
    named("Grass green", 0x8cbd18),
    named("Green", 0x16c60c),
    named("Dark green", 0x0b6a0b),
    named("Teal", 0x00b7c3),
    named("Blue", 0x0078d4),
    named("Indigo", 0x4f4bd9),
    named("Violet", 0x8764b8),
    named("Purple", 0x881798),
    named("Magenta", 0xe3008c),
    named("Beige", 0xe3d7c1),
    named("Light brown", 0xc19c6b),
    named("Brown", 0x8e562e),
    named("Dark brown", 0x4d291c),
    named("Pastel orange", 0xffc89b),
    named("Pastel pink", 0xf7b4d2),
    named("Pastel purple", 0xcdb8f0),
    named("Pastel blue", 0xa9d4f5),
    named("Pastel green", 0xb8e6a8),
];

/// "No fill", offered for a shape's fill (Snipping Tool says "Transparent", which read as
/// white beside the colours).
pub const TRANSPARENT: NamedColor = NamedColor {
    name: "No fill",
    color: Color {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    },
};

/// The highlighter's opacity (40%). TODO(F7 observe).
pub const HIGHLIGHTER_ALPHA: u8 = 102;

/// The style a new session starts with. TODO(F7 observe): every default.
pub fn default_style() -> Style {
    let red = PALETTE[6].color;
    let yellow = PALETTE[10].color;
    Style {
        pen: (red, 4.0),
        highlighter: (
            Color {
                a: HIGHLIGHTER_ALPHA,
                ..yellow
            },
            16.0,
        ),
        shape_outline: (red, 4.0),
        shape_fill: None,
        blur: BlurStyle {
            look: BlurToolLook::Blur,
            blur_strength: BLUR_DEFAULT_STRENGTH,
            pixel_strength: BLUR_DEFAULT_STRENGTH,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The palette entry with this colour, alpha aside.
    fn palette_entry(c: Color) -> Option<&'static NamedColor> {
        PALETTE
            .iter()
            .find(|n| (n.color.r, n.color.g, n.color.b) == (c.r, c.g, c.b))
    }

    #[test]
    fn thirty_distinct_names_and_colours() {
        for (i, a) in PALETTE.iter().enumerate() {
            for b in &PALETTE[i + 1..] {
                assert_ne!(a.name, b.name);
                assert_ne!(a.color, b.color);
            }
        }
    }

    #[test]
    fn every_default_is_a_palette_colour() {
        let s = default_style();
        let in_palette = |c: Color| palette_entry(c).is_some();
        assert!(in_palette(s.pen.0), "pen");
        assert!(in_palette(s.highlighter.0), "highlighter");
        assert!(in_palette(s.shape_outline.0), "outline");
        assert!(s.shape_fill.is_none_or(in_palette), "fill");
        assert_eq!(palette_entry(s.pen.0).map(|n| n.name), Some("Red"));
        assert_eq!(
            palette_entry(s.highlighter.0).map(|n| n.name),
            Some("Yellow")
        );
        assert_eq!(s.highlighter.0.a, HIGHLIGHTER_ALPHA);
        assert_eq!(
            (s.pen.1, s.highlighter.1, s.shape_outline.1),
            (4.0, 16.0, 4.0)
        );
    }
}
