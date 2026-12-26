//! Email addresses and phone numbers in the recognised text, for Quick redact.

use crate::model::{ADDRESS_GAP, Recognised, Word, tallest, union_all};
use regex_lite::Regex;
use snip_geometry::RectF;
use std::borrow::Cow;
use std::ops::Range;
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
/// Matching runs on each line's words joined by one space, then checks for
/// addresses the recogniser split at punctuation.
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
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut hits: Vec<(usize, usize, Sensitive)> = Vec::new();
    for line in &r.lines {
        if line.words.is_empty() {
            continue;
        }
        let has_at = line.words.iter().any(|w| w.text.as_bytes().contains(&b'@'));
        let enough_digits = want_phone && {
            let mut digits = 0usize;
            line.words.iter().any(|w| {
                digits += w.text.bytes().filter(u8::is_ascii_digit).count();
                digits >= 8
            })
        };
        if !(want_email && has_at) && !enough_digits {
            continue;
        }
        join_into(&line.words, &mut text, &mut spans);
        let mut emails = if has_at {
            email_matches(&text)
        } else {
            Vec::new()
        };
        hits.clear();
        if enough_digits {
            hits.extend(
                phone_candidates(&text)
                    .filter(|&(s, e)| !emails.iter().any(|&(es, ee)| s < ee && e > es))
                    .filter(|&(s, e)| is_phone(&text, s, e))
                    .map(|(s, e)| (s, e, Sensitive::Phone)),
            );
        }
        if want_email && has_at {
            // Extend a partial match or add a new one. Keep every earlier
            // match, including phones found with the original spacing.
            for range in split_emails(&line.words) {
                let start = spans[range.start].0;
                let end = spans[range.end - 1].1;
                if let Some(old) = emails.iter_mut().find(|old| old.0 < end && old.1 > start) {
                    old.0 = old.0.min(start);
                    old.1 = old.1.max(end);
                } else {
                    emails.push((start, end));
                }
            }
            hits.extend(emails.into_iter().map(|(s, e)| (s, e, Sensitive::Email)));
        }
        if hits.len() > 1 {
            // Put the whole email first when its first word also looks like a phone.
            hits.sort_by_key(|h| (h.0, h.2 == Sensitive::Phone));
        }
        for &(s, e, kind) in &hits {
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
/// Matched directly in O(n) by [`phone_candidates`].
#[cfg(test)]
const PHONE_PATTERN: &str = r"\+?[(0-9][0-9 ().\-]*[0-9]";

/// A date in one of the usual digit orders.
const DATE_PATTERN: &str =
    r"^(?:[0-9]{1,2}[./-][0-9]{1,2}[./-][0-9]{2,4}|[0-9]{4}[./-][0-9]{1,2}[./-][0-9]{1,2})$";

static EMAIL: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(EMAIL_PATTERN).ok());
static DATE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(DATE_PATTERN).ok());

/// Linear-time byte scanner equivalent to `\+?[(0-9][0-9 ().\-]*[0-9]`: finds non-overlapping
/// leftmost-longest phone candidates without regex NFA simulation.
fn phone_candidates(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    std::iter::from_fn(move || {
        while i < bytes.len() {
            let b = bytes[i];
            let (plus, body_start) = if b == b'+' {
                if bytes
                    .get(i + 1)
                    .is_some_and(|&c| c == b'(' || c.is_ascii_digit())
                {
                    (true, i + 2)
                } else {
                    i += 1;
                    continue;
                }
            } else if b == b'(' || b.is_ascii_digit() {
                (false, i + 1)
            } else {
                i += 1;
                continue;
            };
            let mut j = body_start;
            while j < bytes.len()
                && matches!(bytes[j], b'0'..=b'9' | b' ' | b'(' | b')' | b'.' | b'-')
            {
                j += 1;
            }
            let min_end = if plus { i + 3 } else { i + 2 };
            let mut end = j;
            while end >= min_end && !bytes[end - 1].is_ascii_digit() {
                end -= 1;
            }
            if end >= min_end {
                let start = i;
                i = end;
                return Some((start, end));
            }
            // `bytes[min_end - 1..j]` has no ASCII digit and `bytes[j]` ends any run, so no
            // valid match can start inside `i..j`.
            i = j;
        }
        None
    })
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
    if !text.as_bytes().contains(&b'@') {
        return Vec::new();
    }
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

/// Word ranges that read as one email when the narrow gaps at punctuation
/// are removed. A dot alone may be only two pixels high, so use the line's
/// height, as for hiding parts of an address.
pub(crate) fn split_emails(words: &[Word]) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    if words.len() < 2 || !words.iter().any(|w| w.text.contains('@')) {
        return ranges;
    }
    let height = tallest(words);
    let parts = words.chunk_by(|a, b| {
        let gap = b.rect.left - a.rect.right;
        let punctuation = ['.', '-', '_', '+', '%', '@'];
        if gap <= -height || gap >= height * ADDRESS_GAP {
            return false;
        }
        // Keep list numbers and the end of a sentence separate.
        if let Some(prefix) = a.text.strip_suffix('.')
            && !prefix.is_empty()
            && (prefix.bytes().all(|c| c.is_ascii_digit())
                || b.text.starts_with(char::is_uppercase)
                || !email_matches(prefix).is_empty())
        {
            return false;
        }
        a.text.ends_with(punctuation) || b.text.starts_with(punctuation)
    });
    let mut start = 0;
    for part in parts {
        let end = start + part.len();
        if part.len() > 1 && part.iter().any(|w| w.text.contains('@')) {
            let first = &part[0].text;
            let last = &part[part.len() - 1].text;
            let joined: String = part.iter().map(|w| w.text.as_str()).collect();
            if first.contains(char::is_alphanumeric)
                && last.contains(char::is_alphanumeric)
                && joined.matches('@').count() == 1
                && email_matches(&joined)
                    .iter()
                    .any(|&(s, e)| s < first.len() && e > joined.len() - last.len())
            {
                ranges.push(start..end);
            }
        }
        start = end;
    }
    ranges
}

/// Whether the words of one [`split_emails`] range make an address only all together. When
/// a part of them is one already ("Dr. rossi@example.com"), the rest may be ordinary text:
/// fine to hide, wrong to copy as a part of the address.
pub(crate) fn one_address(words: &[Word]) -> bool {
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return false;
    };
    let joined: String = words.iter().map(|w| w.text.as_str()).collect();
    email_matches(&joined[first.text.len()..]).is_empty()
        && email_matches(&joined[..joined.len() - last.text.len()]).is_empty()
}

/// Joins `words` by one space into `text` and writes each word's byte range into `spans`.
fn join_into(words: &[Word], text: &mut String, spans: &mut Vec<(usize, usize)>) {
    text.clear();
    spans.clear();
    let needed: usize =
        words.iter().map(|w| w.text.len()).sum::<usize>() + words.len().saturating_sub(1);
    text.reserve(needed.saturating_sub(text.capacity()));
    spans.reserve(words.len().saturating_sub(spans.capacity()));
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            text.push(' ');
        }
        let start = text.len();
        text.push_str(&w.text);
        spans.push((start, text.len()));
    }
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
    let (plus, body) = match candidate.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, candidate),
    };
    let mut groups = body
        .split(|c: char| !c.is_ascii_digit())
        .filter(|g| !g.is_empty());
    let first = groups.next().map_or(0, str::len);
    let total = first + groups.map(str::len).sum::<usize>();
    if total < 8 {
        return false;
    }
    if body.bytes().all(|b| b.is_ascii_digit()) {
        return (9..=15).contains(&total);
    }
    // `DATE_PATTERN` starts with a digit and matches at most 8 digits, so check it only when
    // a non-plus candidate has exactly 8 digits.
    if !plus && total == 8 && DATE.as_ref().is_some_and(|d| d.is_match(candidate)) {
        return false;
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
    fn finds_the_whole_address_when_split_at_punctuation() {
        for address in [
            "anna@example . com",
            "anna@example. com",
            "anna @ example . co . uk",
            "anna . rossi@example.com",
            "anna+ tag@example.com",
            "anna@example-site . com",
        ] {
            let r = split(&format!("To: {address} today"));
            let words = &r.lines[0].words;
            let rect = words[1].rect.union(&words[words.len() - 2].rect);
            assert_eq!(
                find_sensitive(&r, BOTH),
                [Found {
                    kind: Sensitive::Email,
                    rect
                }],
                "{address}"
            );
        }
    }

    #[test]
    fn addresses_stay_separate_from_lists_sentences_and_other_columns() {
        for text in [
            "1. anna@example.org",
            "anna@example.org. Next",
            "a@b.it. c@d.it",
            "anna@example.com. please",
        ] {
            assert!(
                split_emails(&split(text).lines[0].words).is_empty(),
                "{text}"
            );
        }
        let mut r = split("anna@example . com");
        r.lines[0].words[0].rect.right = 5.0;
        assert!(find_sensitive(&r, BOTH).is_empty());
    }

    #[test]
    fn split_addresses_preserve_phone_only_and_both_options() {
        let r = split("3475550142@example . com");
        let phone = find_sensitive(&r, &[Sensitive::Phone]);
        assert_eq!(phone.len(), 1);
        assert!(find_sensitive(&r, BOTH).contains(&phone[0]));
        assert_eq!(find_sensitive(&r, &[Sensitive::Email]).len(), 1);
    }

    #[test]
    fn finds_international_and_local_phones() {
        let phone = |text: &str| {
            let found = find_sensitive(&split(text), BOTH);
            assert_eq!(found.len(), 1, "{text}: {found:?}");
            assert_eq!(found[0].kind, Sensitive::Phone, "{text}");
            found[0].rect
        };
        let rect = phone("+39 090 555 0142");
        assert_eq!((rect.left, rect.right), (0.0, 46.0), "all four words");
        for text in ["(090) 555-0142", "3475550142", "Call 090.555.0142 now"] {
            phone(text);
        }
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
        for kind in [Sensitive::Email, Sensitive::Phone] {
            let found = find_sensitive(&r, &[kind]);
            assert_eq!(found.len(), 1, "{kind:?}");
            assert_eq!(found[0].kind, kind);
        }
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

    #[test]
    fn cjk_rtl_and_unicode_around_sensitive_text() {
        // CJK and Arabic words next to emails and phones separated by spaces still match,
        // while directly attached letters block phone numbers as expected.
        for text in [
            "連絡先 anna@example.com 電話 +81 3 5555 0142",
            "البريد user@example.org الهاتف +971 50 555 0142",
        ] {
            let found = find_sensitive(&split(text), BOTH);
            assert_eq!(found.len(), 2, "{text}: {found:?}");
            assert_eq!(found[0].kind, Sensitive::Email, "{text}");
            assert_eq!(found[1].kind, Sensitive::Phone, "{text}");
        }

        // Attached non-ASCII letter blocks a phone match.
        assert!(find_sensitive(&split("電話090-5555-0142"), BOTH).is_empty());
    }

    #[test]
    fn phone_scanner_matches_regex_reference_on_edge_cases() {
        let re = Regex::new(PHONE_PATTERN).unwrap();
        for text in [
            "",
            "+",
            "+5",
            "+(5)",
            "+(5-",
            "++55",
            "5+67",
            "+ 56",
            "+5+67",
            "((5",
            "((",
            "(5",
            "+39 090 555 0142 and (090) 555-0142",
            "a 5 - + ( ) . 99 b +5-6 c 1234567890",
            "日本語 +81 3 5555 0142 (123) 456-7890",
        ] {
            let got: Vec<(usize, usize)> = phone_candidates(text).collect();
            let want: Vec<(usize, usize)> =
                re.find_iter(text).map(|m| (m.start(), m.end())).collect();
            assert_eq!(got, want, "{text:?}");
        }
    }
}
