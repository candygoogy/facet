//! Picking words with the pointer, and the text and rectangles of a picked range.

use std::ops::Range;

use crate::join::join_lines;
use crate::model::{Recognised, Word, contains, distance_sq, union_all};
use snip_geometry::{PointF, RectF};

/// Where a word sits: its line and its place in that line. Orders in reading order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WordIndex {
    /// The line, from the top.
    pub line: usize,
    /// The word in that line, from the start.
    pub word: usize,
}

/// Every word with its index, in reading order.
fn indexed(r: &Recognised) -> impl Iterator<Item = (WordIndex, &Word)> {
    r.lines.iter().enumerate().flat_map(|(line, l)| {
        l.words
            .iter()
            .enumerate()
            .map(move |(word, w)| (WordIndex { line, word }, w))
    })
}

/// The word whose rectangle holds `p`, if any; the first in reading order if several do.
pub fn word_at(r: &Recognised, p: PointF) -> Option<WordIndex> {
    indexed(r)
        .find(|(_, w)| contains(&w.rect, p))
        .map(|(i, _)| i)
}

/// A direct hit wins even at a shared edge. Otherwise take the closest word, in
/// reading order on a tie.
fn nearest(r: &Recognised, p: PointF) -> Option<WordIndex> {
    let mut best: Option<(WordIndex, f32)> = None;
    for (i, w) in indexed(r) {
        let d = distance_sq(&w.rect, p);
        if d == 0.0 && contains(&w.rect, p) {
            return Some(i);
        }
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((i, d));
        }
    }
    best.map(|(i, _)| i)
}

/// Dragging horizontally into the margin of a short line should end on that
/// line, even when the line below extends further. A word under the pointer
/// (for example in a second column) always wins.
fn in_margin(r: &Recognised, hit: WordIndex, p: PointF, nearest: WordIndex) -> WordIndex {
    let words = &r.lines[hit.line].words;
    let anchor = &words[hit.word].rect;
    let other = &r.lines[nearest.line].words[nearest.word].rect;
    if p.y < anchor.top || p.y >= anchor.bottom || (other.top..other.bottom).contains(&p.y) {
        return nearest;
    }
    words
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| distance_sq(&a.rect, p).total_cmp(&distance_sq(&b.rect, p)))
        .map_or(hit, |(word, _)| WordIndex {
            line: hit.line,
            word,
        })
}

/// The words from the one nearest `from` to the one nearest `to`, inclusive, the first in
/// reading order first, whichever way the pointer moved. `None` when there are no words.
pub fn select_range(r: &Recognised, from: PointF, to: PointF) -> Option<(WordIndex, WordIndex)> {
    let mut a = nearest(r, from)?;
    let mut b = nearest(r, to)?;
    if a.line != b.line {
        let on = |i: WordIndex, p| contains(&r.lines[i.line].words[i.word].rect, p);
        match (on(a, from), on(b, to)) {
            (true, false) => b = in_margin(r, a, to, b),
            (false, true) => a = in_margin(r, b, from, a),
            _ => {}
        }
    }
    Some((a.min(b), a.max(b)))
}

/// The first and the last word. `None` when there are no words.
pub fn select_all(r: &Recognised) -> Option<(WordIndex, WordIndex)> {
    let first = r
        .lines
        .iter()
        .enumerate()
        .find(|(_, l)| !l.words.is_empty())
        .map(|(line, _)| WordIndex { line, word: 0 })?;
    let last = r
        .lines
        .iter()
        .enumerate()
        .rev()
        .find(|(_, l)| !l.words.is_empty())
        .map(|(line, l)| WordIndex {
            line,
            word: l.words.len() - 1,
        })?;
    Some((first, last))
}

/// Each line that `range` reaches, with which of its words are inside. Indices past the end
/// are skipped.
fn range_lines(
    r: &Recognised,
    range: (WordIndex, WordIndex),
) -> impl Iterator<Item = (usize, Range<usize>)> {
    let (from, to) = (range.0.min(range.1), range.0.max(range.1));
    r.lines
        .iter()
        .enumerate()
        .skip(from.line)
        .take_while(move |(i, _)| *i <= to.line)
        .map(move |(i, l)| {
            let start = if i == from.line { from.word } else { 0 };
            let end = if i == to.line {
                to.word.saturating_add(1)
            } else {
                l.words.len()
            };
            let end = end.min(l.words.len());
            (i, start.min(end)..end)
        })
}

/// The text of the words in `range`, by the same rules as [`crate::all_text`].
pub fn text_of(r: &Recognised, range: (WordIndex, WordIndex), redacted: &[RectF]) -> String {
    join_lines(&r.lines, range_lines(r, range), redacted, 0)
}

/// One rectangle per line of `range`: the union of the line's words inside the range.
pub fn line_rects(r: &Recognised, range: (WordIndex, WordIndex)) -> Vec<RectF> {
    range_lines(r, range)
        .filter_map(|(i, range)| union_all(r.lines[i].words[range].iter().map(|w| &w.rect)))
        .collect()
}

/// Whether `p` is on the highlight of `range` ([`line_rects`]), on a word or in the gap
/// between two, or in the narrow space between two of its lines, where they lie one above
/// the other.
pub fn in_range(r: &Recognised, range: (WordIndex, WordIndex), p: PointF) -> bool {
    let lines = line_rects(r, range);
    let between = |a: &RectF, b: &RectF| {
        let space = RectF {
            left: a.left.max(b.left),
            top: a.bottom,
            right: a.right.min(b.right),
            bottom: b.top,
        };
        space.bottom - space.top <= (a.bottom - a.top).max(b.bottom - b.top) && contains(&space, p)
    };
    lines.iter().any(|l| contains(l, p)) || lines.windows(2).any(|l| between(&l[0], &l[1]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{line, line_at};

    fn two_lines() -> Recognised {
        Recognised {
            lines: vec![
                line(&["The", "end"]),
                line_at(&["Start", "again", "here"], 20.0),
            ],
        }
    }

    fn at(line: usize, word: usize) -> WordIndex {
        WordIndex { line, word }
    }

    fn p(x: f32, y: f32) -> PointF {
        PointF { x, y }
    }

    #[test]
    fn word_at_finds_the_word_under_the_point() {
        let r = two_lines();
        assert_eq!(word_at(&r, p(15.0, 5.0)), Some(at(0, 1)));
        assert_eq!(word_at(&r, p(27.0, 25.0)), Some(at(1, 2)));
        assert_eq!(word_at(&r, p(11.0, 5.0)), None, "in the gap");
        assert_eq!(word_at(&r, p(5.0, 15.0)), None, "between lines");
        assert_eq!(word_at(&Recognised::default(), p(5.0, 5.0)), None);
    }

    #[test]
    fn a_range_holds_the_gaps_between_its_words_and_lines() {
        let r = two_lines();
        let first_line = (at(0, 0), at(0, 1));
        assert!(in_range(&r, first_line, p(11.0, 5.0)), "in the gap");
        assert!(!in_range(&r, first_line, p(5.0, 15.0)), "between lines");
        assert!(!in_range(&r, first_line, p(15.0, 25.0)), "the next line");
        assert!(!in_range(&r, (at(0, 0), at(0, 0)), p(11.0, 5.0)));
        // Between two of its lines, but not beside them or across a wide space.
        let both = (at(0, 0), at(1, 2));
        assert!(in_range(&r, both, p(5.0, 15.0)));
        assert!(!in_range(&r, both, p(-5.0, 15.0)));
        let far = Recognised {
            lines: vec![line(&["The", "end"]), line_at(&["Start"], 60.0)],
        };
        assert!(!in_range(&far, (at(0, 0), at(1, 0)), p(5.0, 30.0)));
    }

    #[test]
    fn range_runs_in_reading_order_even_when_dragged_backwards() {
        let r = two_lines();
        let forward = select_range(&r, p(15.0, 5.0), p(15.0, 25.0));
        assert_eq!(forward, Some((at(0, 1), at(1, 1))));
        assert_eq!(select_range(&r, p(15.0, 25.0), p(15.0, 5.0)), forward);
        // Off the words, the nearest word counts.
        assert_eq!(
            select_range(&r, p(-50.0, -50.0), p(500.0, 500.0)),
            Some((at(0, 0), at(1, 2)))
        );
        assert_eq!(
            select_range(&Recognised::default(), p(0.0, 0.0), p(1.0, 1.0)),
            None
        );
    }

    #[test]
    fn dragging_past_a_short_line_stays_on_it() {
        let r = Recognised {
            lines: vec![line(&["Title"]), line_at(&["A", "longer", "line"], 20.0)],
        };
        let start = p(5.0, 5.0);
        let end = p(32.0, 5.0);
        let title = Some((at(0, 0), at(0, 0)));
        assert_eq!(select_range(&r, start, end), title);
        assert_eq!(select_range(&r, end, start), title);
        assert_eq!(select_range(&r, start, p(32.0, 21.0)), select_all(&r));
    }

    #[test]
    fn dragging_from_a_shared_edge_keeps_the_word_under_the_press() {
        let mut r = two_lines();
        r.lines[0].words[0].rect.right = 12.0;
        let edge = p(12.0, 5.0);
        assert_eq!(word_at(&r, edge), Some(at(0, 1)));
        assert_eq!(
            select_range(&r, edge, p(15.0, 5.0)),
            Some((at(0, 1), at(0, 1)))
        );
    }

    #[test]
    fn a_drag_can_enter_another_column_on_the_same_row() {
        let mut r = two_lines();
        let mut right = line(&["Right"]);
        right.words[0].rect.left += 80.0;
        right.words[0].rect.right += 80.0;
        r.lines.push(right);
        for x in [79.0, 80.0, 81.0] {
            assert_eq!(select_range(&r, p(2.0, 5.0), p(x, 5.0)), select_all(&r));
        }
    }

    #[test]
    fn select_all_spans_every_word() {
        assert_eq!(select_all(&two_lines()), Some((at(0, 0), at(1, 2))));
        assert_eq!(select_all(&Recognised::default()), None);
        // Empty leading and trailing lines are skipped cleanly.
        let padded = Recognised {
            lines: vec![line(&[]), line(&["only"]), line(&[])],
        };
        assert_eq!(select_all(&padded), Some((at(1, 0), at(1, 0))));
    }

    #[test]
    fn text_of_range_spans_lines() {
        let r = two_lines();
        assert_eq!(text_of(&r, (at(0, 1), at(1, 0)), &[]), "end\r\nStart");
        assert_eq!(text_of(&r, (at(1, 0), at(1, 1)), &[]), "Start again");
        let over_again = RectF {
            left: 12.0,
            top: 20.0,
            right: 22.0,
            bottom: 30.0,
        };
        assert_eq!(
            text_of(&r, (at(1, 0), at(1, 2)), &[over_again]),
            "Start [REDACTED] here"
        );
    }

    #[test]
    fn line_rects_one_per_line() {
        let rects = line_rects(&two_lines(), (at(0, 1), at(1, 1)));
        assert_eq!(
            rects,
            vec![
                RectF {
                    left: 12.0,
                    top: 0.0,
                    right: 22.0,
                    bottom: 10.0
                },
                RectF {
                    left: 0.0,
                    top: 20.0,
                    right: 22.0,
                    bottom: 30.0
                },
            ]
        );
    }
}
