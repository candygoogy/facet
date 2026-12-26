//! The recognised text as one string, for "Copy all text".

use std::ops::Range;

use crate::model::{Line, Recognised, hidden_words};
use crate::sensitive::{one_address, split_emails};
use snip_geometry::RectF;

/// What a run of redacted words becomes.
const MARKER: &str = "[REDACTED]";

/// All the text: words joined by one space (none within an email that is one only when
/// joined), lines by `"\r\n"`.
/// A run of words on one line hidden by a `redacted` rectangle (a black box, a blur
/// or a filled shape over any part of them) becomes one `"[REDACTED]"`.
pub fn all_text(r: &Recognised, redacted: &[RectF]) -> String {
    let cap: usize = r
        .lines
        .iter()
        .map(|l| l.words.iter().map(|w| w.text.len() + 1).sum::<usize>() + 2)
        .sum();
    let whole = r.lines.iter().map(|l| 0..l.words.len());
    join_lines(&r.lines, whole.enumerate(), redacted, cap)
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

/// The words of `lines` in each of the `ranges` (a line's number, and its words) joined by one
/// space except within an email, the lines by `"\r\n"`, each run of redacted words
/// on a line as one [`MARKER`].
pub(crate) fn join_lines(
    lines: &[Line],
    ranges: impl IntoIterator<Item = (usize, Range<usize>)>,
    redacted: &[RectF],
    capacity: usize,
) -> String {
    let mut out = String::with_capacity(capacity);
    // Of all the lines whole: what is hidden outside the ranges can hide a part of them.
    let hidden = hidden_words(lines, redacted);
    for (i, (line, range)) in ranges.into_iter().enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        let mut in_run = false;
        let words = &lines[line].words;
        let hidden = &hidden[line];
        let mut emails = split_emails(words)
            .into_iter()
            .filter(|r| !hidden[r.clone()].contains(&true) && one_address(&words[r.clone()]))
            .peekable();
        let start = range.start;
        for j in range {
            let w = &words[j];
            let hidden = hidden[j];
            if hidden && in_run {
                continue;
            }
            while emails.next_if(|r| r.end <= j).is_some() {}
            if j > start && emails.peek().is_none_or(|r| j <= r.start) {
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
    fn finds_the_whole_address_for_copy_and_selection() {
        let r = Recognised {
            lines: vec![line(&[
                "To:",
                "anna.smith-jones",
                "@",
                "example",
                ".",
                "com",
                "today",
            ])],
        };
        assert_eq!(all_text(&r, &[]), "To: anna.smith-jones@example.com today");
        let at = |word| crate::WordIndex { line: 0, word };
        assert_eq!(
            crate::text_of(&r, (at(1), at(5)), &[]),
            "anna.smith-jones@example.com"
        );
        for w in &r.lines[0].words[1..6] {
            let copied = all_text(&r, &[w.rect]);
            assert!(copied.contains(MARKER), "{copied}");
            assert!(!copied.contains("smith-jones"), "{copied}");
        }
    }

    /// The words around a whole address may be ordinary text: nothing is glued to it.
    #[test]
    fn copy_adds_nothing_to_an_address_that_is_whole() {
        for text in [
            "Dr. rossi@example.com",
            "Email - anna@example.com",
            "info@acme.com - www.acme.com",
            "info@acme.com . fax",
            "Dr. rossi@example . com",
            "anna@example . co . uk",
        ] {
            let words: Vec<&str> = text.split(' ').collect();
            let r = Recognised {
                lines: vec![line(&words)],
            };
            assert_eq!(all_text(&r, &[]), text);
        }
    }

    #[test]
    fn copy_keeps_sentence_breaks_and_separate_addresses() {
        let r = Recognised {
            lines: vec![
                line(&[
                    "1.",
                    "anna.",
                    "rossi+news@example.co.uk",
                    "or",
                    "mary.",
                    "smith@example.com.",
                    "Next",
                ]),
                line_at(
                    &[
                        "البريد",
                        "a",
                        "@",
                        "b.org",
                        "電話",
                        "+81",
                        "3",
                        "5555",
                        "0142",
                    ],
                    20.0,
                ),
            ],
        };
        assert_eq!(
            all_text(&r, &[]),
            "1. anna. rossi+news@example.co.uk or mary. smith@example.com. Next\r\nالبريد a@b.org 電話 +81 3 5555 0142"
        );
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
