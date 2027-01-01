//! The things a drawing is made of.

use snip_geometry::{PointF, RectF};

/// A colour with straight (not premultiplied) alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Color {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Opacity, 255 opaque.
    pub a: u8,
}

/// The kinds of shape the Shapes tool draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ShapeKind {
    /// A rectangle from corner `a` to corner `b`.
    #[default]
    Rectangle,
    /// The oval inside the rectangle from `a` to `b`.
    Oval,
    /// A straight line from `a` to `b`.
    Line,
    /// A line from `a` to `b` with a head at `b`.
    Arrow,
}

/// How many segments of a stroke the painter tessellates together (`snip-render`'s ink
/// chunks): chunk `k` holds points `k * INK_CHUNK ..= (k + 1) * INK_CHUNK`. Once the stroke
/// has its last point, no chunk but the last changes; the tools repaint a chunk in whole
/// once, when it is complete ([`crate::ToolState`]).
pub const INK_CHUNK: usize = 256;

/// Points are append-only while drawing. Keeping complete chunks here avoids
/// guessing from a buffer address whether the next paint is the same stroke.
#[derive(Debug, Clone, Default)]
pub struct InkPoints {
    points: Vec<PointF>,
    finished: Option<Box<FinishedInk>>,
}

#[derive(Debug, Clone)]
struct FinishedInk {
    bounds: RectF,
    chunks: Vec<(RectF, u64)>,
}

impl From<Vec<PointF>> for InkPoints {
    fn from(points: Vec<PointF>) -> Self {
        Self {
            points,
            finished: None,
        }
    }
}

impl std::ops::Deref for InkPoints {
    type Target = [PointF];
    fn deref(&self) -> &[PointF] {
        &self.points
    }
}

impl PartialEq for InkPoints {
    fn eq(&self, other: &Self) -> bool {
        self.points == other.points
    }
}

impl InkPoints {
    /// Centreline bounds. Only the unfinished tail can have changed.
    pub fn bounds(&self) -> RectF {
        let Some(done) = &self.finished else {
            return crate::hit::ink_area(self, 0.0);
        };
        let tail = &self[done.chunks.len() * INK_CHUNK..];
        if tail.len() == 1 {
            done.bounds
        } else {
            done.bounds.union(&crate::hit::ink_area(tail, 0.0))
        }
    }

    /// The point bounds and geometry hash of a finished live chunk.
    pub fn chunk(&self, index: usize) -> Option<(RectF, u64)> {
        self.finished.as_ref()?.chunks.get(index).copied()
    }

    pub(crate) fn straighten(&mut self, start: PointF, end: PointF) {
        if let [_, last] = &mut self.points[..] {
            *last = end;
        } else {
            *self = vec![start, end].into();
        }
    }

    pub(crate) fn push(&mut self, point: PointF) -> Option<RectF> {
        let end = self.points.len();
        self.points.push(point);
        if end == 0 || !end.is_multiple_of(INK_CHUNK) {
            return None;
        }
        let chunk = &self.points[end - INK_CHUNK..];
        let bounds = crate::hit::ink_area(chunk, 0.0);
        let done = self.finished.get_or_insert_with(|| {
            Box::new(FinishedInk {
                bounds,
                chunks: Vec::new(),
            })
        });
        done.bounds = done.bounds.union(&bounds);
        done.chunks.push((bounds, ink_hash(chunk)));
        Some(bounds)
    }

    pub(crate) fn commit(&mut self) {
        // Committed objects use the renderer's stamp cache instead.
        self.finished = None;
    }
}

/// FNV-1a over the points' bits.
pub fn ink_hash(chunk: &[PointF]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for q in chunk {
        for v in [q.x.to_bits(), q.y.to_bits()] {
            h ^= u64::from(v);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// A pen or highlighter stroke, in picture pixels.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stroke {
    /// The points in drawing order; a dot is two equal points.
    pub points: InkPoints,
    /// Ink colour.
    pub color: Color,
    /// Line width in picture pixels.
    pub width: f32,
    /// Drawn with the highlighter: see-through, flat ends.
    pub highlighter: bool,
}

/// A rectangle, oval, line or arrow.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Shape {
    /// Which shape.
    pub kind: ShapeKind,
    /// Where the drag started.
    pub a: PointF,
    /// Where the drag ended; the arrow's tip.
    pub b: PointF,
    /// Outline colour.
    pub outline: Color,
    /// Outline width in picture pixels.
    pub width: f32,
    /// Fill colour; `None` is no fill.
    pub fill: Option<Color>,
    /// How far a rectangle or oval is turned, in radians, clockwise on screen, about the
    /// middle of `a`-`b` (which stay the corners of the shape before it is turned). Always
    /// 0 for lines and arrows: turning one moves its ends ([`Shape::turned`]).
    pub angle: f32,
}

/// Transient feedback drawn over the text preview. Guide coordinates are
/// picture pixels, aligned to the capture even when the box is rotated.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TextFeedback {
    /// Editing text or selecting a range.
    #[default]
    Idle,
    /// Carrying the box by the Move handle.
    Moving {
        /// Position of a vertical guide, if snapped.
        x: Option<f32>,
        /// Position of a horizontal guide, if snapped.
        y: Option<f32>,
    },
    /// Dragging a side or corner.
    Resizing,
    /// Turning the box around its centre.
    Rotating {
        /// Keep the degree label inside the current picture.
        clip: snip_geometry::Rect,
    },
}

/// An editable text annotation in picture pixels.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextBox {
    /// The layout rectangle, also used to select and move the text.
    pub rect: RectF,
    /// The annotation, including line breaks.
    pub text: String,
    /// First style and subsequent changes at UTF-8 byte boundaries.
    pub style: crate::LetterStyle,
    /// Ordered, distinct changes after byte zero.
    pub changes: Vec<(usize, crate::LetterStyle)>,
    /// Horizontal paragraph alignment.
    pub alignment: crate::Alignment,
    /// Suppress the automatic contrasting outline.
    pub plain: bool,
    /// Clockwise rotation in radians.
    pub angle: f32,
    /// Manual wrap width in picture pixels, if dragged.
    pub wrap: Option<f32>,
    /// Height requested by the user in picture pixels. Zero fits the text.
    /// Additional lines can always grow past this minimum.
    pub min_height: f32,
    /// Opposite end of a draft selection.
    pub selection: Option<usize>,
    /// Picture pixels per DIP while editing.
    pub handle_scale: f32,
    /// UTF-8 byte offset of the caret during editing. Always absent in a document.
    pub caret: Option<usize>,
    /// Draw at the previous cluster's trailing edge when one offset spans two rows.
    pub caret_trailing: bool,
    /// Present only on the preview, cleared before entering the document.
    pub feedback: TextFeedback,
}

/// A solid black box over sensitive text (Quick redact).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Redaction {
    /// The covered area, in picture pixels.
    pub rect: RectF,
}

/// How a [`Blur`] hides what is under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlurLook {
    /// A Gaussian blur.
    #[default]
    Blur,
    /// Blocks of one colour each.
    Pixelate,
}

/// The weakest and strongest blur ("Blur intensity").
pub const BLUR_STRENGTHS: std::ops::RangeInclusive<u8> = 1..=10;

/// The strength a blur starts with (a bit more
/// than 4): at sigma 9.6, text cannot be read while shapes behind it still show.
pub const BLUR_DEFAULT_STRENGTH: u8 = 6;

/// A rectangle that hides the picture and the objects before it (Snipping Tool's Blur).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Blur {
    /// The covered area, in picture pixels; painted rounded outwards to whole pixels.
    pub rect: RectF,
    /// Blurred or pixelated.
    pub look: BlurLook,
    /// 1 (weakest) to 10 (strongest).
    pub strength: u8,
}

/// The side of the blocks at strengths 1 to 10, for Pixelate and for Blur, which averages in
/// the same ones: the one place that sets how much of the picture either leaves. Smaller
/// blocks let someone who knows the font work hidden digits out again. Multiples of 3, the
/// step the painter blows a blur's blocks up by.
const BLOCKS: [u32; 10] = [24, 24, 27, 27, 30, 30, 33, 36, 39, 42];

/// Maximum side in pixels of a blur or pixelation block.
pub const MAX_BLOCK_SIDE: usize = {
    let mut max = 0;
    let mut i = 0;
    while i < BLOCKS.len() {
        if BLOCKS[i] > max {
            max = BLOCKS[i];
        }
        i += 1;
    }
    max as usize
};

/// The side of a pixelation block, in picture pixels, by [`BLOCKS`].
/// Strengths outside 1 to 10 count as the nearest end.
pub fn pixel_block(strength: u8) -> u32 {
    BLOCKS[usize::from(clamp_strength(strength)) - 1]
}

/// The standard deviation of the blur, in picture pixels: `1.6 * strength` (1.6 to 16).
/// Strengths outside 1 to 10 count as the nearest end.
pub fn blur_sigma(strength: u8) -> f32 {
    1.6 * f32::from(clamp_strength(strength))
}

/// The width of the band outside a blur's box where the blurred picture fades into the
/// sharp one, in whole picture pixels: the standard deviation, at least 4, rounded up.
pub fn blur_feather(strength: u8) -> f32 {
    blur_sigma(strength).max(4.0).ceil()
}

/// The least smoothing, in blocks, a blur gives its block means, so that no block shows.
const BLOCK_SMOOTH_MIN: f32 = 0.5;

/// The side of the blocks a blur averages before it blurs, in picture pixels: Pixelate's own
/// at that strength ([`pixel_block`]), so a blurred area never keeps more of the picture
/// than a pixelated one does (one value a block).
pub fn blur_block(strength: u8) -> u32 {
    pixel_block(strength)
}

/// The standard deviation of the blur over a blur's block means, in blocks: what brings the
/// whole (the block's own averaging counting as `side / sqrt(12)`) to [`blur_sigma`], and at
/// least [`BLOCK_SMOOTH_MIN`].
pub fn blur_block_sigma(strength: u8) -> f32 {
    let n = blur_block(strength) as f32;
    let s = blur_sigma(strength);
    ((s * s - n * n / 12.0).max(0.0).sqrt() / n).max(BLOCK_SMOOTH_MIN)
}

/// How many blocks around a pixel of a blur its value is made from: three deviations of the
/// blur over the blocks, and two for their smooth enlargement (bicubic).
pub fn blur_margin_blocks(strength: u8) -> u32 {
    (3.0 * blur_block_sigma(strength)).ceil() as u32 + 2
}

/// How far past its box a blur reads the picture, in whole picture pixels: its band, then
/// the blocks its outermost pixels are made from ([`blur_margin_blocks`]) and one more block.
pub fn blur_reach(strength: u8) -> f32 {
    blur_feather(strength) + (blur_block(strength) * (blur_margin_blocks(strength) + 1)) as f32
}

fn clamp_strength(s: u8) -> u8 {
    s.clamp(*BLUR_STRENGTHS.start(), *BLUR_STRENGTHS.end())
}

/// One object of a drawing.
#[derive(Debug, Clone, PartialEq)]
pub enum Object {
    /// A pen or highlighter stroke.
    Stroke(Stroke),
    /// A shape.
    Shape(Shape),
    /// An editable text annotation.
    Text(TextBox),
    /// A black box.
    Redaction(Redaction),
    /// A blurred or pixelated rectangle.
    Blur(Blur),
}

/// An object's identity in its document. Never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId(pub u64);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_maps() {
        assert_eq!(pixel_block(1), 24);
        assert_eq!(pixel_block(BLUR_DEFAULT_STRENGTH), 30);
        assert_eq!(pixel_block(10), 42);
        // Never smaller at a higher strength, and whole steps of the painter's 3 px.
        assert!(BLOCKS.is_sorted() && BLOCKS.iter().all(|n| n % 3 == 0));
        assert_eq!(blur_sigma(1), 1.6);
        assert_eq!(blur_sigma(4), 6.4);
        assert_eq!(blur_sigma(10), 16.0);
        // The feather band: sigma, at least 4, whole pixels; the reach three sigma.
        assert_eq!(blur_feather(1), 4.0);
        assert_eq!(blur_feather(4), 7.0);
        assert_eq!(blur_feather(10), 16.0);
        // Strength 4: blocks of 27, smoothed by half a block (the least), four blocks round
        // each pixel; the reach is the band of 7 and five blocks.
        assert_eq!(blur_block(4), 27);
        assert_eq!(blur_block_sigma(4), 0.5);
        assert_eq!(blur_margin_blocks(4), 4);
        assert_eq!(blur_reach(4), 142.0);
        // The blocks are never smaller than Pixelate's.
        for s in 1..=10 {
            assert!(blur_block(s) >= pixel_block(s));
        }
        // Out of range counts as the nearest end.
        assert_eq!(pixel_block(0), 24);
        assert_eq!(blur_sigma(200), 16.0);
    }
}
