//! The recognised text as one string, for "Copy all text".

use std::ops::Range;

use crate::model::{Recognised, Word, hidden_words};
use snip_geometry::RectF;

/// What a run of redacted words becomes.
const MARKER: &str = "[REDACTED]";

/// All the text: words joined by one space, lines by `"\r\n"`. A run of words on one line
/// hidden by a `redacted` rectangle (a black box, a blur or a filled shape over any part of
/// them) becomes one `"[REDACTED]"`.
pub fn all_text(r: &Recognised, redacted: &[RectF]) -> String {
    let cap: usize = r
        .lines
        .iter()
        .map(|l| l.words.iter().map(|w| w.text.len() + 1).sum::<usize>() + 2)
        .sum();
    join_lines_with_capacity(
        r.lines
            .iter()
            .map(|l| (l.words.as_slice(), 0..l.words.len())),
        redacted,
        cap,
    )
}

/// `text` as one line, for the Text extractor's "Remove line breaks": the
/// lines joined by one space each, lines with nothing on them left out.
pub fn without_line_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines().filter(|l| !l.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(line);
    }
    out
}

/// Each line's words in its range joined by one space, the lines by `"\r\n"`, each run of redacted words
/// on a line as one [`MARKER`].
pub(crate) fn join_lines<'a>(
    lines: impl IntoIterator<Item = (&'a [Word], Range<usize>)>,
    redacted: &[RectF],
) -> String {
    join_lines_with_capacity(lines, redacted, 0)
}

fn join_lines_with_capacity<'a>(
    lines: impl IntoIterator<Item = (&'a [Word], Range<usize>)>,
    redacted: &[RectF],
    capacity: usize,
) -> String {
    let mut out = String::with_capacity(capacity);
    for (i, (words, range)) in lines.into_iter().enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        let mut in_run = false;
        // Of the whole line: what is hidden outside the range can hide a part of it.
        let line = words.iter().zip(hidden_words(words, redacted));
        for (j, (w, hidden)) in line.take(range.end).skip(range.start).enumerate() {
            if hidden && in_run {
                continue;
            }
            if j > 0 {
                out.push(' ');
            }
            out.push_str(if hidden { MARKER } else { &w.text });
            in_run = hidden;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{line, line_at};

    #[test]
    fn removing_line_breaks_joins_the_lines_with_one_space() {
        let r = Recognised {
            lines: vec![
                line(&["Hello", "world"]),
                line_at(&["Bye"], 20.0),
                line_at(&["now"], 40.0),
            ],
        };
        let text = all_text(&r, &[]);
        assert_eq!(text, "Hello world\r\nBye\r\nnow");
        assert_eq!(without_line_breaks(&text), "Hello world Bye now");
        let crlf = ["one", "two", "", "three"].join("\r\n");
        assert_eq!(without_line_breaks(&crlf), "one two three");
        assert_eq!(without_line_breaks("one\ntwo"), "one two");
        assert_eq!(without_line_breaks("one line"), "one line");
        assert_eq!(without_line_breaks(""), "");
    }

    #[test]
    fn redacted_words_become_one_marker() {
        let r = Recognised {
            lines: vec![line(&["call", "555", "0142", "now"])],
        };
        // Over the second and third words (x 12..22 and 24..34).
        let over = RectF {
            left: 11.0,
            top: -1.0,
            right: 35.0,
            bottom: 11.0,
        };
        assert_eq!(all_text(&r, &[over]), "call [REDACTED] now");
    }
}
