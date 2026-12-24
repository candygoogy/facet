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

/// The same after a piece that reads as an address: a space and more. A word too many hidden
/// beside a link is better than a part of the link left.
const LINK_GAP: f32 = 1.0;

/// The same before one that does not show its beginning: "anna" "smith@example.com". Less than
/// most spaces, as a word is oftener on its own there.
const BEFORE_GAP: f32 = 0.5;

/// What addresses are held together by.
const HOLDS: &str = ":/.-_?=&@#%+~";

/// Whether `s`, a word or the pieces of one, reads as an address: a link with its scheme or
/// `www.`, an email address, or a host with a path.
fn is_address(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    let host = |h: &str| {
        let end = h.split(':').next().and_then(|h| h.rsplit_once('.'));
        end.is_some_and(|(_, e)| e.len() > 1 && e.chars().all(|c| c.is_ascii_alphabetic()))
    };
    s.contains("://")
        || s.contains("www.")
        || s.contains('@')
        || s.split_once('/').is_some_and(|(h, _)| host(h))
}

/// Whether address `s` is there from its beginning: nothing before it belongs to it.
fn begins(s: &str) -> bool {
    let s = s.trim_start_matches(|c: char| !c.is_alphanumeric());
    let scheme = s.split_once("://").map(|(scheme, _)| scheme);
    s.to_ascii_lowercase().starts_with("www.")
        || scheme.is_some_and(|s| s.chars().all(char::is_alphanumeric))
}

/// Whether `w` may be a part of an address: something that holds one together is in it, not
/// just the punctuation after a word.
fn is_part(w: &Word) -> bool {
    let s = w.text.trim_end_matches(['.', ',', ':', ';', '!', '?', ')']);
    s.contains(|c| HOLDS.contains(c)) && s.contains(char::is_alphanumeric)
}

/// Which of the `words` of a line are one piece with the word after them: pieces of the same
/// link, address or number the recogniser took apart, by the gaps between them.
fn joined_words(words: &[Word]) -> Vec<bool> {
    let heights = words.iter().map(|w| w.rect.bottom - w.rect.top);
    let tallest = heights.fold(0.0, f32::max);
    let near = |i: usize, most: f32| {
        let gap = words[i + 1].rect.left - words[i].rect.right;
        gap > -tallest && gap < most * tallest
    };
    let holds = |c: Option<char>| c.is_some_and(|c| HOLDS.contains(c));
    let last = words.len().saturating_sub(1);
    let mut joined: Vec<bool> = (0..last)
        .map(|i| {
            let (a, b) = (&words[i].text, &words[i + 1].text);
            let held = holds(a.chars().next_back()) || holds(b.chars().next());
            near(i, if held { ADDRESS_GAP } else { PIECE_GAP })
        })
        .collect();
    // An address takes the word on each side with it, and goes on through what may be more of
    // it, but not on through ordinary words.
    let more = |i: usize, most: f32, joined: &[bool]| {
        near(i, most) && (joined[i] || is_part(&words[i]) || is_part(&words[i + 1]))
    };
    let mut from = 0;
    while from < words.len() {
        let to = (from..last).find(|&i| !joined[i]).unwrap_or(last);
        let text: String = words[from..=to].iter().map(|w| w.text.as_str()).collect();
        if is_address(&text) {
            let mut i = to;
            while i < last && (i == to && near(i, LINK_GAP) || more(i, LINK_GAP, &joined)) {
                joined[i] = true;
                i += 1;
            }
            let mut i = from;
            while i > 0
                && !begins(&text)
                && (i == from && near(i - 1, BEFORE_GAP) || more(i - 1, BEFORE_GAP, &joined))
            {
                i -= 1;
                joined[i] = true;
            }
        }
        from = to + 1;
    }
    joined
}

/// Which `words` of one line are hidden by the `redacted` rectangles: each one covered in any
/// part, and with it all pieces of the same link, address or number ([`joined_words`]).
pub(crate) fn hidden_words(words: &[Word], redacted: &[RectF]) -> Vec<bool> {
    let mut hidden: Vec<bool> = words.iter().map(|w| is_redacted(w, redacted)).collect();
    if !hidden.contains(&true) {
        return hidden;
    }
    let joined = joined_words(words);
    for i in 1..words.len() {
        hidden[i] |= hidden[i - 1] && joined[i - 1];
    }
    for i in (1..words.len()).rev() {
        hidden[i - 1] |= hidden[i] && joined[i - 1];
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
    /// text and in a selection that leaves the covered piece out. The word right after it goes
    /// with it, as that could be a piece too; the words further on do not.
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
        assert_eq!(crate::all_text(&r, &[over]), "see [REDACTED] Bye");
        let at = |word| crate::WordIndex { line: 0, word };
        assert_eq!(
            crate::text_of(&r, (at(0), at(3)), &[over]),
            "see [REDACTED]"
        );
        assert_eq!(crate::text_of(&r, (at(7), at(7)), &[over]), "Bye");
    }

    /// Words of one line, 12 px high, each with its width and the gap after it.
    fn spaced(words: &[(&str, f32, f32)]) -> Recognised {
        let mut left = 0.0;
        let words = words.iter().map(|&(text, wide, gap)| {
            let rect = RectF {
                left,
                top: 0.0,
                right: left + wide,
                bottom: 12.0,
            };
            left = rect.right + gap;
            let text = text.to_owned();
            Word { text, rect }
        });
        Recognised {
            lines: vec![Line {
                words: words.collect(),
            }],
        }
    }

    /// All the text of one line with a box over word `at` alone.
    fn copied(r: &Recognised, at: usize) -> String {
        crate::all_text(r, &[r.lines[0].words[at].rect])
    }

    /// The pieces beside one that reads as an address belong to it at gaps where ordinary words
    /// are two: whichever is covered, none of them is copied. The rest of the line is.
    #[test]
    fn a_piece_beside_an_address_is_hidden_with_it() {
        for line in [
            &[("https://example.com/", 150.0, 5.0), ("account", 60.0, 5.0)][..],
            &[
                ("https://example.com/", 150.0, 11.0),
                ("account", 60.0, 5.0),
            ],
            &[("www.example.com/my", 150.0, 5.0), ("account", 60.0, 5.0)],
            &[("example.com/my", 110.0, 5.0), ("account", 60.0, 5.0)],
            &[("anna", 40.0, 5.0), ("smith@example.com", 130.0, 20.0)],
            &[("anna@", 45.0, 5.0), ("example.com", 90.0, 5.0)],
            &[
                ("https://example.com/", 150.0, 5.0),
                ("my", 20.0, 5.0),
                ("page?code=48", 90.0, 6.0),
                ("2139", 40.0, 5.0),
            ],
        ] {
            let r = spaced(line);
            for at in 0..line.len() {
                assert_eq!(copied(&r, at), "[REDACTED]", "{line:?}, word {at} covered");
            }
        }
        let r = spaced(&[
            ("see", 20.0, 5.0),
            ("https://example.com/", 150.0, 5.0),
            ("then", 30.0, 5.0),
            ("call", 25.0, 5.0),
            ("me.", 20.0, 5.0),
            ("Bye", 20.0, 5.0),
        ]);
        assert_eq!(copied(&r, 1), "see [REDACTED] call me. Bye");
        assert_eq!(
            copied(&r, 3),
            "see https://example.com/ then [REDACTED] me. Bye"
        );
    }

    /// Words of ordinary text, dates and sums stay apart at the same gaps.
    #[test]
    fn ordinary_words_beside_a_covered_one_are_copied() {
        let words = [
            "Pay",
            "1.50/2",
            "by",
            "12.05.",
            "and/or",
            "well-known",
            "end.",
        ];
        let r = spaced(&words.map(|w| (w, 40.0, 5.0)));
        for at in 0..words.len() {
            let mut want = words;
            want[at] = "[REDACTED]";
            assert_eq!(copied(&r, at), want.join(" "));
        }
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
