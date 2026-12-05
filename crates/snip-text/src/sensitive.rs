//! Email addresses and phone numbers in the recognised text, for Quick redact.

use crate::model::{Recognised, Word, union_all};
use regex_lite::Regex;
use snip_geometry::RectF;
use std::borrow::Cow;
use std::sync::LazyLock;

/// A kind of sensitive text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sensitive {
    /// An email address.
    Email,
    /// A phone number.
    Phone,
}

/// One piece of sensitive text found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    /// What it is.
    pub kind: Sensitive,
    /// The union of the words that make up the match.
    pub rect: RectF,
}

/// Every email address and phone number of the given `kinds`, line by line in reading
/// order. A match may span several words of one line, never two lines.
///
/// Matching runs on each line's words joined by one space, so an address the recogniser
/// split into words ("anna", "@", "example.com") is still one match.
///
/// - Email: letters, digits and `._%+-`, then `@` (a space on either side allowed), then a
///   domain with at least one dot and an ending of 2 or more letters.
/// - Phone: an optional `+` and country code, then 8 to 15 digits in groups separated by
///   spaces, dots, hyphens or brackets; a run with no separator needs 9 to 15 digits. Dates
///   (`18.11.2026`, `2026-11-18`) are not phones, nor is a run touching a letter, a digit or
///   a `/`, nor digits inside an email address.
pub fn find_sensitive(r: &Recognised, kinds: &[Sensitive]) -> Vec<Found> {
    let want_email = kinds.contains(&Sensitive::Email);
    let want_phone = kinds.contains(&Sensitive::Phone);
    let mut found = Vec::new();
    if !want_email && !want_phone {
        return found;
    }
    for line in &r.lines {
        let (text, spans) = joined(&line.words);
        let emails = email_matches(&text);
        let mut hits: Vec<(usize, usize, Sensitive)> = Vec::new();
        if want_email {
            hits.extend(emails.iter().map(|&(s, e)| (s, e, Sensitive::Email)));
        }
        if want_phone {
            hits.extend(
                matches(&PHONE, &text)
                    .filter(|&(s, e)| !emails.iter().any(|&(es, ee)| s < ee && e > es))
                    .filter(|&(s, e)| is_phone(&text, s, e))
                    .map(|(s, e)| (s, e, Sensitive::Phone)),
            );
        }
        hits.sort_by_key(|h| h.0);
        for (s, e, kind) in hits {
            let rects = line
                .words
                .iter()
                .zip(&spans)
                .filter(|&(_, &(ws, we))| ws < e && we > s)
                .map(|(w, _)| &w.rect);
            if let Some(rect) = union_all(rects) {
                found.push(Found { kind, rect });
            }
        }
    }
    found
}

/// An email address, spaces around the `@` allowed for addresses split into words.
///
/// regex-lite's `\b` knows only ASCII word characters; [`email_matches`] runs this on
/// [`ascii_words`]' copy of the text so the ending's `\b` also sees letters and digits of
/// other scripts as word characters.
const EMAIL_PATTERN: &str =
    r"[A-Za-z0-9._%+-]+ ?@ ?[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}\b";

/// Something that may be a phone number: digits, spaces, dots, hyphens and brackets,
/// starting with a digit, a bracket or `+` and ending with a digit. [`is_phone`] decides.
const PHONE_PATTERN: &str = r"\+?[(0-9][0-9 ().\-]*[0-9]";

/// A date in one of the usual digit orders.
const DATE_PATTERN: &str =
    r"^(?:[0-9]{1,2}[./-][0-9]{1,2}[./-][0-9]{2,4}|[0-9]{4}[./-][0-9]{1,2}[./-][0-9]{1,2})$";

static EMAIL: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(EMAIL_PATTERN).ok());
static PHONE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(PHONE_PATTERN).ok());
static DATE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(DATE_PATTERN).ok());

/// The byte ranges of `re`'s matches in `text`; none when the pattern failed to build.
fn matches<'a>(
    re: &'a LazyLock<Option<Regex>>,
    text: &'a str,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    re.as_ref()
        .into_iter()
        .flat_map(move |re| re.find_iter(text).map(|m| (m.start(), m.end())))
}

/// `text` with every byte of each non-ASCII letter replaced by `_`: same length, same byte
/// offsets, and an ASCII word character where Unicode sees a letter.
///
/// Letters only: a superscript or fraction after an address (`anna@example.com²`) must
/// still end it, and std cannot tell those from decimal digits. So a decimal digit or a
/// combining mark of another script right after an address ends it here, where `regex`'s
/// Unicode `\b` found no address: more is redacted, never less.
fn ascii_words(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() || !c.is_alphabetic() {
            out.push(c);
        } else {
            out.extend(std::iter::repeat_n('_', c.len_utf8()));
        }
    }
    Cow::Owned(out)
}

/// The byte ranges of the email addresses in `text`, as a Unicode-aware `\b` would find
/// them.
///
/// The search runs on [`ascii_words`]' copy. A stand-in `_` is not part of any address, so
/// a match whose local part holds one starts after the last one, and one with nothing left
/// before the `@` is no match: the search goes on after its `@`.
fn email_matches(text: &str) -> Vec<(usize, usize)> {
    let Some(re) = EMAIL.as_ref() else {
        return Vec::new();
    };
    let mapped = ascii_words(text);
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(m) = re.find_at(&mapped, from) {
        let (s, e) = (m.start(), m.end());
        let Some(at) = mapped[s..e].find('@').map(|i| s + i) else {
            break;
        };
        // Bytes of a stand-in are the original's non-ASCII bytes, so the last of them
        // ends a character.
        let start = bytes[s..at]
            .iter()
            .rposition(|b| !b.is_ascii())
            .map_or(s, |i| s + i + 1);
        if mapped[start..at].trim_end_matches(' ').is_empty() {
            from = at + 1;
            continue;
        }
        found.push((start, e));
        from = e;
    }
    found
}

/// The words joined by one space, and each word's byte range in that text.
fn joined(words: &[Word]) -> (String, Vec<(usize, usize)>) {
    let mut text = String::new();
    let mut spans = Vec::with_capacity(words.len());
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            text.push(' ');
        }
        let start = text.len();
        text.push_str(&w.text);
        spans.push((start, text.len()));
    }
    (text, spans)
}

/// True when the phone candidate `text[s..e]` passes the digit-count, date and neighbour
/// rules.
fn is_phone(text: &str, s: usize, e: usize) -> bool {
    let touches = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '/');
    let before = text.get(..s).and_then(|t| t.chars().next_back());
    let after = text.get(e..).and_then(|t| t.chars().next());
    let Some(candidate) = text.get(s..e) else {
        return false;
    };
    if touches(before) || touches(after) {
        return false;
    }
    if DATE.as_ref().is_some_and(|d| d.is_match(candidate)) {
        return false;
    }
    let (plus, body) = match candidate.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, candidate),
    };
    let mut groups = body
        .split(|c: char| !c.is_ascii_digit())
        .filter(|g| !g.is_empty());
    let first = groups.next().map_or(0, str::len);
    let total = first + groups.map(str::len).sum::<usize>();
    if body.chars().all(|c| c.is_ascii_digit()) {
        return (9..=15).contains(&total);
    }
    let national = if plus && first <= 3 {
        total - first
    } else {
        total
    };
    (8..=15).contains(&national)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::line;

    const BOTH: &[Sensitive] = &[Sensitive::Email, Sensitive::Phone];

    fn one_line(words: &[&str]) -> Recognised {
        Recognised {
            lines: vec![line(words)],
        }
    }

    /// The text split at spaces into words.
    fn split(text: &str) -> Recognised {
        one_line(&text.split(' ').collect::<Vec<_>>())
    }

    #[test]
    fn finds_a_plain_email() {
        let r = one_line(&["Write", "to", "anna.rossi@example.com", "today"]);
        let found = find_sensitive(&r, BOTH);
        assert_eq!(
            found,
            vec![Found {
                kind: Sensitive::Email,
                rect: r.lines[0].words[2].rect
            }]
        );
    }

    #[test]
    fn finds_an_email_split_into_words() {
        let r = one_line(&["anna", "@", "example.com"]);
        let found = find_sensitive(&r, BOTH);
        assert_eq!(
            found,
            vec![Found {
                kind: Sensitive::Email,
                rect: RectF {
                    left: 0.0,
                    top: 0.0,
                    right: 34.0,
                    bottom: 10.0
                }
            }]
        );
    }

    #[test]
    fn finds_international_and_local_phones() {
        for text in [
            "+39 090 555 0142",
            "(090) 555-0142",
            "3475550142",
            "Call 090.555.0142 now",
        ] {
            let found = find_sensitive(&split(text), BOTH);
            assert_eq!(found.len(), 1, "{text}: {found:?}");
            assert_eq!(found[0].kind, Sensitive::Phone, "{text}");
        }
        let found = find_sensitive(&split("+39 090 555 0142"), BOTH);
        assert_eq!(found[0].rect.left, 0.0);
        assert_eq!(found[0].rect.right, 46.0, "all four words");
    }

    #[test]
    fn dates_times_and_short_numbers_are_not_phones() {
        for text in [
            "18/11/2026",
            "21:45:00",
            "12345",
            "2026",
            "on 18.11.2026 at 21:45",
            "2026-11-18",
            "12345678",
        ] {
            assert_eq!(find_sensitive(&split(text), BOTH), vec![], "{text}");
        }
    }

    #[test]
    fn kinds_filter_applies() {
        let r = split("anna@example.com or 3475550142");
        let emails = find_sensitive(&r, &[Sensitive::Email]);
        assert_eq!(emails.len(), 1);
        assert_eq!(emails[0].kind, Sensitive::Email);
        let phones = find_sensitive(&r, &[Sensitive::Phone]);
        assert_eq!(phones.len(), 1);
        assert_eq!(phones[0].kind, Sensitive::Phone);
        assert_eq!(find_sensitive(&r, BOTH).len(), 2);
        assert_eq!(find_sensitive(&r, &[]), vec![]);
    }

    #[test]
    fn digits_inside_an_email_are_not_a_phone() {
        let found = find_sensitive(&split("3475550142@example.com"), BOTH);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, Sensitive::Email);
    }

    #[test]
    fn every_pattern_builds() {
        // A pattern that fails to build finds nothing, silently.
        for pattern in [EMAIL_PATTERN, PHONE_PATTERN, DATE_PATTERN] {
            assert!(Regex::new(pattern).is_ok(), "{pattern}");
        }
    }

    #[test]
    fn letters_of_other_scripts_around_an_email_count_as_word_characters() {
        // Results as with a Unicode-aware `\b` (the `regex` crate's).
        let cases: [(&str, &[(usize, usize)]); 6] = [
            ("anna@example.comé", &[]),
            ("anna@mail.example.comЖ", &[(0, 17)]),
            ("anna@example.com²", &[(0, 16)]),
            ("Жanna@example.com", &[(2, 18)]),
            ("Ж@example.com", &[]),
            ("é@b.com@c.org", &[(3, 14)]),
        ];
        for (text, want) in cases {
            assert_eq!(email_matches(text), want, "{text}");
        }
    }
}
