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

/// True when the word is hidden by one of the `redacted` rectangles (black boxes, blurs,
/// filled shapes): one reaches into its box at all, however long the word is. The
/// recogniser's boxes end where the letters' ink does, so there is no margin: one that only
/// touches the box covers no ink, and any further it covers part of a character.
fn is_redacted(w: &Word, redacted: &[RectF]) -> bool {
    let w = &w.rect;
    redacted.iter().any(|r| {
        r.right.min(w.right) > r.left.max(w.left) && r.bottom.min(w.bottom) > r.top.max(w.top)
    })
}

/// The widest gap between two pieces of one address, as a part of the line's tallest box,
/// where one of them ends or begins with a character addresses are held together by: the
/// recogniser often takes a link apart there. A space after a full stop is wider.
const ADDRESS_GAP: f32 = 0.37;

/// The same between any two pieces: less than any space.
const PIECE_GAP: f32 = 0.2;

/// Which `words` of one line are hidden by the `redacted` rectangles: each one covered in any
/// part, and with it all pieces of the same link, address or number the recogniser took apart.
pub(crate) fn hidden_words(words: &[Word], redacted: &[RectF]) -> Vec<bool> {
    let mut hidden: Vec<bool> = words.iter().map(|w| is_redacted(w, redacted)).collect();
    if !hidden.contains(&true) {
        return hidden;
    }
    let tallest = words
        .iter()
        .map(|w| w.rect.bottom - w.rect.top)
        .fold(0.0, f32::max);
    let holds = |c: Option<char>| c.is_some_and(|c| ":/.-_?=&@#%+~".contains(c));
    let one = |i: usize| {
        let (a, b) = (&words[i], &words[i + 1]);
        let most = if holds(a.text.chars().next_back()) || holds(b.text.chars().next()) {
            ADDRESS_GAP
        } else {
            PIECE_GAP
        };
        let gap = b.rect.left - a.rect.right;
        gap > -tallest && gap < most * tallest
    };
    for i in 1..words.len() {
        hidden[i] |= hidden[i - 1] && one(i - 1);
    }
    for i in (1..words.len()).rev() {
        hidden[i - 1] |= hidden[i] && one(i - 1);
    }
    hidden
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::line;

    /// A word under a box, or partly under it, is hidden; one a box only touches is not.
    #[test]
    fn a_word_partly_covered_is_hidden() {
        let w = &line(&["word"]).words[0];
        let (l, t, r, b) = (w.rect.left, w.rect.top, w.rect.right, w.rect.bottom);
        let rect = |left, top, right, bottom| RectF {
            left,
            top,
            right,
            bottom,
        };
        assert!(is_redacted(w, &[rect(l, t, r, b)]));
        let third = l + (r - l) / 3.0;
        assert!(
            is_redacted(w, &[rect(l - 5.0, t - 5.0, third, b + 5.0)]),
            "a third of it"
        );
        let sliver = r - 0.5;
        assert!(
            is_redacted(w, &[rect(sliver, t - 5.0, r + 5.0, b + 5.0)]),
            "half a pixel of its last letter"
        );
        assert!(!is_redacted(w, &[rect(l - 5.0, t, l, b)]), "touching");
        assert!(!is_redacted(w, &[rect(r, t, r + 10.0, b)]), "touching");
        assert!(!is_redacted(w, &[]));
    }

    /// However long a word is, a box over any part of one of its characters hides it: the
    /// recogniser gives a whole link, account number or path as one word.
    #[test]
    fn a_long_word_with_a_part_of_one_character_covered_is_hidden() {
        const CHAR: f32 = 10.0;
        for text in [
            "https://shop.example.com/account/reset-password?user=anna&code=482139",
            "postgres://app:hunter2@db.internal.example.com:5432/production-main",
            "DE89370400440532013000",
        ] {
            let n = text.chars().count() as f32;
            let r = Recognised {
                lines: vec![Line {
                    words: vec![Word {
                        text: text.to_owned(),
                        rect: RectF {
                            left: 0.0,
                            top: 0.0,
                            right: n * CHAR,
                            bottom: 20.0,
                        },
                    }],
                }],
            };
            // The last six, the last one, half of the first, one in the middle; each over the
            // whole height, and over the lower half only.
            for (from, to) in [(n - 6.0, n), (n - 1.0, n), (-1.0, 0.5), (16.0, 17.0)] {
                for top in [-4.0, 10.0] {
                    let over = RectF {
                        left: from * CHAR,
                        top,
                        right: to * CHAR,
                        bottom: 24.0,
                    };
                    assert_eq!(
                        crate::all_text(&r, &[over]),
                        "[REDACTED]",
                        "{text}, {over:?}"
                    );
                }
            }
        }
    }

    /// A link the recogniser took apart is hidden whole when any piece of it is, in all the
    /// text and in a selection that leaves the covered piece out; the words beside it are not.
    /// The boxes are those of a 20 px monospaced line.
    #[test]
    fn a_link_read_in_pieces_is_hidden_whole() {
        let mut left = 0.0;
        let words: Vec<Word> = [
            ("see", 33.0, 11.0),
            ("https", 53.0, 5.0),
            (":", 3.0, 5.0),
            ("//shop.example.com/reset", 262.0, 3.0),
            ("?", 8.0, 2.0),
            ("code=482139", 119.0, 13.0),
            ("today.", 60.0, 11.0),
            ("Bye", 32.0, 0.0),
        ]
        .map(|(text, wide, gap)| {
            let w = Word {
                text: text.to_owned(),
                rect: RectF {
                    left,
                    top: 0.0,
                    right: left + wide,
                    bottom: 18.0,
                },
            };
            left = w.rect.right + gap;
            w
        })
        .into();
        let last = words[5].rect;
        let over = RectF {
            left: last.right - 10.0,
            ..last
        };
        let r = Recognised {
            lines: vec![Line { words }],
        };
        assert_eq!(crate::all_text(&r, &[over]), "see [REDACTED] today. Bye");
        let at = |word| crate::WordIndex { line: 0, word };
        assert_eq!(
            crate::text_of(&r, (at(0), at(3)), &[over]),
            "see [REDACTED]"
        );
        assert_eq!(crate::text_of(&r, (at(6), at(7)), &[over]), "today. Bye");
    }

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
