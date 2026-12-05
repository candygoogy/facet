//! The recognised words, and the rectangle helpers the other modules share.

use snip_geometry::{PointF, RectF};

/// One recognised word and where it sits in the picture.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Word {
    /// The word's text.
    pub text: String,
    /// The word's bounding box, in the picture's pixels.
    pub rect: RectF,
}

/// One line of words, left to right in reading order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line {
    /// The words, in reading order.
    pub words: Vec<Word>,
}

/// Everything the recogniser found in a picture: lines in reading order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Recognised {
    /// The lines, in reading order.
    pub lines: Vec<Line>,
}

impl Recognised {
    /// True when there is not a single word.
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|l| l.words.is_empty())
    }

    /// The number of words over all lines.
    pub fn word_count(&self) -> usize {
        self.lines.iter().map(|l| l.words.len()).sum()
    }

    /// Keeps only the words for which `keep` is true. Lines left without words are removed.
    pub fn retain_words(&mut self, keep: impl Fn(&Word) -> bool) {
        for l in &mut self.lines {
            l.words.retain(&keep);
        }
        self.lines.retain(|l| !l.words.is_empty());
    }
}

/// The union of all `rects`, or `None` when there are none.
pub(crate) fn union_all<'a>(rects: impl IntoIterator<Item = &'a RectF>) -> Option<RectF> {
    rects.into_iter().fold(None, |acc, r| match acc {
        None => Some(*r),
        Some(a) => Some(a.union(r)),
    })
}

/// The middle of `r`.
pub(crate) fn centre(r: &RectF) -> PointF {
    PointF {
        x: (r.left + r.right) / 2.0,
        y: (r.top + r.bottom) / 2.0,
    }
}

/// True when `p` is inside `r`; the left and top edges count as inside, the right and
/// bottom edges do not.
pub(crate) fn contains(r: &RectF, p: PointF) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// The squared distance from `p` to the nearest point of `r`; 0 inside.
pub(crate) fn distance_sq(r: &RectF, p: PointF) -> f32 {
    let dx = (r.left - p.x).max(p.x - r.right).max(0.0);
    let dy = (r.top - p.y).max(p.y - r.bottom).max(0.0);
    dx * dx + dy * dy
}

/// True when the word's centre is under one of the `redacted` rectangles.
pub(crate) fn is_redacted(w: &Word, redacted: &[RectF]) -> bool {
    let c = centre(&w.rect);
    redacted.iter().any(|r| contains(r, c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::line;

    #[test]
    fn counts_and_emptiness() {
        let mut r = Recognised {
            lines: vec![line(&["a", "bb"]), line(&[]), line(&["c"])],
        };
        assert!(!r.is_empty());
        assert_eq!(r.word_count(), 3);
        assert!(Recognised::default().is_empty());
        assert!(
            Recognised {
                lines: vec![line(&[])]
            }
            .is_empty()
        );
        r.retain_words(|w| w.text != "c");
        assert_eq!(r.word_count(), 2);
        assert_eq!(r.lines.len(), 1, "lines left empty are removed");
    }
}
