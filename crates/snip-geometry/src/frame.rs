//! Frame sizes use picture pixels, independent of monitor scale and the editor's zoom.

use crate::{Point, Rect, Size};

pub mod wallpaper;

/// Aspect of the outside canvas.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Ratio {
    /// Just the chosen padding.
    #[default]
    Auto,
    /// 16:9.
    Wide,
    /// 4:3.
    Standard,
    /// 1:1.
    Square,
}

/// Controls independent of the chosen background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// Minimum inset per side, 0 to 100 px.
    pub space: u8,
    /// Corner radius, 0 to 32 px.
    pub corners: u8,
    /// Shadow strength in percent.
    pub shadow: u8,
    /// How much extra space to add.
    pub ratio: Ratio,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            space: 52,
            corners: 12,
            shadow: 55,
            ratio: Ratio::Auto,
        }
    }
}

/// Checked once, before preparing a background or allocating output. Keep the last
/// accepted layout if a new ratio or crop would make the file too large to reopen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    source: Rect,
    picture: Rect,
    size: Size,
    shape: Shape,
}

/// Same side and decoded BGRA limits as opening a file in snip-output.
pub fn byte_len(size: Size) -> Option<usize> {
    if !(1..=65536).contains(&size.w) || !(1..=65536).contains(&size.h) {
        return None;
    }
    let bytes = u64::from(size.w) * u64::from(size.h) * 4;
    (bytes <= 1 << 30).then_some(bytes as usize)
}

impl Layout {
    /// Centre the visible crop, growing only the canvas.
    pub fn new(source: Rect, shape: Shape) -> Option<Self> {
        byte_len(source.size())?;
        if shape.space > 100 || shape.corners > 32 || shape.shadow > 100 {
            return None;
        }
        let pad = 2 * u32::from(shape.space);
        let mut w = source.width() + pad;
        let mut h = source.height() + pad;
        let ratio = match shape.ratio {
            Ratio::Auto => None,
            Ratio::Wide => Some((16, 9)),
            Ratio::Standard => Some((4, 3)),
            Ratio::Square => Some((1, 1)),
        };
        if let Some((a, b)) = ratio {
            if w * b < h * a {
                w = (h * a).div_ceil(b);
            } else {
                h = (w * b).div_ceil(a);
            }
        }
        let size = Size { w, h };
        byte_len(size)?;
        // An odd spare pixel belongs to the right/bottom. No half-pixel translation.
        let left = ((w - source.width()) / 2) as i32;
        let top = ((h - source.height()) / 2) as i32;
        let picture = Rect {
            left,
            top,
            right: left + source.width() as i32,
            bottom: top + source.height() as i32,
        };
        Some(Self {
            source,
            picture,
            size,
            shape,
        })
    }

    /// Full resolution of the framed output.
    pub fn size(self) -> Size {
        self.size
    }

    /// Required bytes for one full BGRA image.
    pub fn byte_len(self) -> usize {
        self.size.w as usize * self.size.h as usize * 4
    }

    /// The visible crop in document coordinates.
    pub fn source(self) -> Rect {
        self.source
    }

    /// That same rectangle in output coordinates.
    pub fn picture(self) -> Rect {
        self.picture
    }

    /// Effective radius, limited by the shorter edge.
    pub fn radius(self) -> f32 {
        f32::from(self.shape.corners)
            .min(self.source.width().min(self.source.height()) as f32 * 0.5)
    }

    /// Shadow strength from zero to one.
    pub fn shadow(self) -> f32 {
        f32::from(self.shape.shadow) / 100.0
    }

    /// Map a document pixel inside the crop to the framed output.
    pub fn output_at(self, p: Point) -> Option<Point> {
        translate(p, self.source, self.picture)
    }

    /// Padding is never a drawing, OCR or zone target.
    pub fn source_at(self, p: Point) -> Option<Point> {
        translate(p, self.picture, self.source)
    }
}

fn translate(p: Point, from: Rect, to: Rect) -> Option<Point> {
    from.contains(p).then(|| Point {
        x: (p.x - from.left) + to.left,
        y: (p.y - from.top) + to.top,
    })
}

#[cfg(test)]
mod tests;
