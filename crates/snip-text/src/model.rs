//! The recognised words, and the rectangle helpers the other modules share.

use std::borrow::Cow;

use snip_geometry::{PointF, RectF};

/// One recognised word and where it sits in the picture.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Word {
    /// The word's text.
    pub text: String,
    /// The word's bounding box, in the picture's pixels.
    pub rect: RectF,
    /// How tall it is across its own direction where it stands tilted, in the picture's
    /// pixels: its box is taller. `None` where it is level or not known to be tilted.
    pub height: Option<f32>,
}

impl Word {
    /// How tall the letters are at most. The recogniser finds one tilt for all it reads, so
    /// a tilted word among level ones comes with only a box: one far too tall for letters
    /// that take up so little of its width.
    pub fn letter_height(&self) -> f32 {
        let (w, h) = (
            self.rect.right - self.rect.left,
            self.rect.bottom - self.rect.top,
        );
        let h = self.height.map_or(h, |level| level.min(h));
        // A few letters are too far from the average, and their box is hardly too tall.
        if self.text.chars().nth(3).is_none() {
            return h;
        }
        // No letters are taller than 1.3 font sizes, with room for a wide font.
        let sizes: f32 = self.text.chars().map(advance).sum();
        h.min(1.3 * w / sizes)
    }
}

/// About how wide a letter is, in font sizes: more than it is for the narrow ones, which are
/// as wide as the rest in some fonts.
fn advance(c: char) -> f32 {
    match c {
        'i' | 'j' | 'l' | 't' | 'f' | 'r' | 'I' | ' '..='/' | ':' | ';' | '[' | ']' | '|' => 0.4,
        'm' | 'w' | 'M' | 'W' | '@' => 0.9,
        'A'..='Z' => 0.65,
        // Chinese, Japanese and Korean letters fill a square.
        '\u{2e80}'.. => 1.0,
        _ => 0.54,
    }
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
pub(crate) const ADDRESS_GAP: f32 = 0.37;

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

/// Literal and Misread are the two 0.9.0 interpretations. Keep their row
/// and spacing rules intact when teaching Extended about new OCR errors.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    Literal,
    Misread,
    Extended,
}

/// Whether `s`, in small letters, begins with `www.`, `http://` or `https://` as the
/// recogniser often misreads it: a colon with more punctuation or a host right behind it, or
/// two slashes ("https:/[example.com", "https:Vexample.com", "https-//example.com"). What
/// stands in ordinary text is none: "HTTP/1.1", "http(s)", "http_proxy", "http:80".
fn has_misread_scheme(s: &str, extended: bool) -> bool {
    let s = s.trim_start_matches(|c: char| !c.is_alphanumeric());
    let host_path = |tail: &str| {
        tail.split_once('/')
            .is_some_and(|(host, path)| !path.is_empty() && is_host(host))
    };
    if extended && let Some(after) = s.strip_prefix("www") {
        let host = after.trim_start_matches(|c: char| !c.is_alphanumeric());
        return host.len() < after.len() && host_path(host);
    }
    let Some(s) = s.strip_prefix("http") else {
        return false;
    };
    let s = s.strip_prefix('s').unwrap_or(s);
    let (marks, host) = s.split_at(s.find(char::is_alphanumeric).unwrap_or(s.len()));
    let colon = match marks.strip_prefix([':', ';']) {
        Some("") => host.starts_with(char::is_alphabetic) && host.contains('.'),
        Some(more) => !more.starts_with(':') && !host.is_empty(),
        None => false,
    };
    // The colon and slashes can be separated by other punctuation.
    // Require both a host and a path when reading such a prefix.
    let broken =
        marks.contains('/') && (marks.contains([':', ';']) || marks.matches('/').count() >= 2);
    colon || marks.contains("//") && !host.is_empty() || extended && broken && host_path(host)
}

/// A host ending in a dot and at least two letters, with an optional port.
fn is_host(h: &str) -> bool {
    let end = h.split(':').next().and_then(|h| h.rsplit_once('.'));
    end.is_some_and(|(_, e)| e.len() > 1 && e.chars().all(|c| c.is_ascii_alphabetic()))
}

/// Whether `s`, a word or the pieces of one, reads as an address: a link with its scheme or
/// `www.`, an email address, or a host with a path. The two tolerant readings also accept
/// a link whose scheme the recogniser misread.
fn is_address(s: &str, reading: Reading) -> bool {
    let s = s.to_ascii_lowercase();
    s.contains("://")
        || reading != Reading::Literal && has_misread_scheme(&s, reading == Reading::Extended)
        || s.contains("www.")
        || s.contains('@')
        || s.split_once('/').is_some_and(|(h, _)| is_host(h))
}

/// Whether address `s` is there from its beginning: nothing before it belongs to it. Only a
/// scheme read right counts: a wrong yes would leave a part of an address uncovered.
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

/// Only the extended reading can stop at prose. A query assignment on
/// an earlier line can make even a short ordinary word part of the code.
/// The original readings keep that whole group together independently.
fn followed_by_prose(words: &[Word], height: f32) -> bool {
    let Some(run) = words.get(..4) else {
        return false;
    };
    let piece = &run[0];
    is_part(piece)
        && !parameter(piece)
        && matches!(run[1].text.as_str(), "for" | "in" | "on" | "to" | "with")
        && matches!(run[2].text.as_str(), "a" | "an" | "the")
        && piece.text.contains(char::is_numeric)
        && !piece.text.ends_with(|c| HOLDS.contains(c))
        && run.windows(2).all(|pair| {
            let gap = pair[1].rect.left - pair[0].rect.right;
            (BEFORE_GAP * height..LINK_GAP * height).contains(&gap)
                && !pair[1].text.is_empty()
                && pair[1].text.chars().all(|c| c.is_ascii_lowercase())
        })
}

/// Most pieces are intact words. Borrow them while checking a cover.
fn joined_text(words: &[Word]) -> Cow<'_, str> {
    match words {
        [one] => Cow::Borrowed(&one.text),
        _ => Cow::Owned(words.iter().map(|w| w.text.as_str()).collect()),
    }
}

/// Which of the `words` of a line are one piece with the word after them: pieces of the same
/// link, address or number the recogniser took apart, by the gaps between them. With `rest`
/// the first word goes on with an address of the line before. And where the address begins
/// that the line ends in.
fn joined_words(words: &[Word], rest: bool, reading: Reading) -> (Vec<bool>, Option<f32>) {
    let tallest = tallest(words);
    let near = |i: usize, most: f32| {
        let gap = words[i + 1].rect.left - words[i].rect.right;
        gap > -tallest && gap < most * tallest
    };
    let holds = |c: Option<char>| c.is_some_and(|c| HOLDS.contains(c));
    let last = words.len().saturating_sub(1);
    let mut joined: Vec<bool> = (0..last)
        .map(|i| {
            let (a, b) = (&words[i].text, &words[i + 1].text);
            // A colon and the first slash in "https : / /" can be
            // almost a space apart. Require the scheme directly before it.
            if reading == Reading::Extended
                && b.starts_with('/')
                && let Some(prefix) = a.strip_suffix(':')
            {
                let scheme = if prefix.is_empty() && i > 0 {
                    &words[i - 1].text
                } else {
                    prefix
                };
                if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
                    return near(i, BEFORE_GAP);
                }
            }
            let held = holds(a.chars().next_back()) || holds(b.chars().next());
            near(i, if held { ADDRESS_GAP } else { PIECE_GAP })
        })
        .collect();
    // An address takes the word on each side with it, and goes on through what may be more of
    // it, but not on through ordinary words.
    let more = |i: usize, most: f32, joined: &[bool]| {
        near(i, most) && (joined[i] || is_part(&words[i]) || is_part(&words[i + 1]))
    };
    let mut ends = None;
    let mut from = 0;
    while from < words.len() {
        let to = (from..last).find(|&i| !joined[i]).unwrap_or(last);
        let text = joined_text(&words[from..=to]);
        let address = is_address(&text, reading);
        if address || rest && from == 0 {
            let mut i = to;
            while i < last && (i == to && near(i, LINK_GAP) || more(i, LINK_GAP, &joined)) {
                if reading == Reading::Extended
                    && !address
                    && i == to
                    && followed_by_prose(&words[i..], tallest)
                {
                    break;
                }
                joined[i] = true;
                i += 1;
            }
            let ending = i == last && (to == last || is_part(&words[last]));
            let mut i = from;
            while i > 0
                && !begins(&text)
                && (i == from && near(i - 1, BEFORE_GAP) || more(i - 1, BEFORE_GAP, &joined))
            {
                i -= 1;
                joined[i] = true;
            }
            ends = ending.then(|| words[i].rect.left).or(ends);
        }
        from = to + 1;
    }
    (joined, ends)
}

pub(crate) fn tallest(words: &[Word]) -> f32 {
    let heights = words.iter().map(|w| w.rect.bottom - w.rect.top);
    heights.fold(0.0, f32::max)
}

/// A line with the box round it and its tallest word's height.
struct Row<'a> {
    /// Index of its first word before sorting the lines.
    first: usize,
    words: &'a [Word],
    rect: RectF,
    tall: f32,
}

impl<'a> Row<'a> {
    /// `None` for a line without words.
    fn of(first: usize, Line { words }: &'a Line) -> Option<Row<'a>> {
        let rect = union_all(words.iter().map(|w| &w.rect))?;
        let tall = tallest(words);
        Some(Row {
            first,
            words,
            rect,
            tall,
        })
    }

    /// Whether the next line aligns with the left edge, the centre or the address.
    /// The visible line can include a separate larger label on the left.
    fn aligns(&self, other: &Row<'_>, from: f32, span: Option<(RectF, f32)>) -> bool {
        let (p, q) = (self.rect, other.rect);
        let (pa, ta) = span.unwrap_or((p, self.tall));
        let tall = ta.max(other.tall);
        let near = |x: f32, y: f32| (x - y).abs() < 2.0 * tall;
        let below = q.top > (p.top + p.bottom) / 2.0
            && q.top > (pa.top + pa.bottom) / 2.0
            && q.top - pa.bottom < 1.5 * tall;
        let centred =
            near(p.left + p.right, q.left + q.right) || near(pa.left + pa.right, q.left + q.right);
        below && (near(p.left, q.left) || near(pa.left, q.left) || near(from, q.left) || centred)
    }
}

/// Nearby lines beginning below the middle of this one, in order from the top.
fn below(rows: &[Row<'_>], reach: f32, at: usize) -> impl Iterator<Item = usize> {
    let p = rows[at].rect;
    (at + 1..rows.len())
        .take_while(move |&b| rows[b].rect.top - p.top <= reach)
        .filter(move |&b| rows[b].rect.top > (p.top + p.bottom) / 2.0)
}

/// The visual line holding `rows[at]`, extended left across any adjacent row that overlaps
/// it vertically: the recogniser splits a large word from a normal-size link beside it into
/// two lines, while a wrapped continuation begins back under the visual line's left edge (or
/// centred under the whole visual line).
fn visual_span(rows: &[Row<'_>], at: usize) -> (RectF, f32) {
    let base = rows[at].rect;
    let mut span = base;
    let mut tall = rows[at].tall;
    loop {
        let prev = rows
            .iter()
            .enumerate()
            .filter(|&(i, s)| {
                i != at
                    && s.rect.top < base.bottom
                    && s.rect.bottom > base.top
                    && s.rect.left < span.left
                    && s.rect.right <= span.left + tall
                    && span.left - s.rect.right < 2.0 * tall.max(s.tall)
            })
            .max_by(|(_, a), (_, b)| a.rect.right.total_cmp(&b.rect.right));
        let Some((_, s)) = prev else {
            break;
        };
        span.left = s.rect.left;
        span.top = span.top.min(s.rect.top);
        span.bottom = span.bottom.max(s.rect.bottom);
        tall = tall.max(s.tall);
    }
    (span, tall)
}

/// The one of `rows` (from the top down) that row `at`, which ends in an address begun at
/// `from`, goes on in: the next one of its column, beginning under the row's beginning or the
/// address's (or both rows in the middle), unless its first word had found room behind the
/// address, as wide as the rows round there are, or begins an address of its own. No row is
/// next to one that begins `reach` away. In the tolerant readings row `at` may also end
/// in what is no address by itself (`half`: "anna.smith-"): the next one has to read as one.
fn goes_on(
    rows: &[Row<'_>],
    reach: f32,
    at: usize,
    (from, half): (f32, bool),
    reading: Reading,
) -> Option<usize> {
    let close = |a: usize, b: usize| (rows[a].rect.top - rows[b].rect.top).abs() <= reach;
    // A neighbouring column can start a little higher. Prefer the
    // address's own column and measure its width using only that column.
    let after = |a, from| below(rows, reach, a).find(|&b| rows[a].aligns(&rows[b], from, None));
    let to = after(at, from).or_else(|| {
        if reading != Reading::Extended {
            return None;
        }
        // A larger label may have been read as a separate line on the left.
        // Look for its left edge once, only if there is another line below.
        let mut candidates = below(rows, reach, at).peekable();
        candidates.peek()?;
        let span = visual_span(rows, at);
        candidates.find(|&b| rows[at].aligns(&rows[b], from, Some(span)))
    })?;
    let words = rows[to].words;
    let (joined, _) = joined_words(words, false, reading);
    let first = &words[..=joined.iter().take_while(|j| **j).count()];
    let text = joined_text(first);
    let email = |w: &Word| w.text.contains('@');
    let mut ending = rows[at]
        .words
        .iter()
        .filter(|w| !half || w.rect.left >= from);
    if half && !is_address(&text, reading)
        || begins(&text)
        || ending.any(email) && first.iter().any(email)
    {
        return None;
    }
    let mut above = (0..at).rev().take_while(|&b| close(at, b));
    let before = above.find(|&b| rows[b].aligns(&rows[at], rows[b].rect.left, None));
    let around = [before, Some(at), Some(to), after(to, rows[to].rect.left)];
    let rights = around.iter().flatten().map(|&i| rows[i].rect.right);
    let wide = union_all(first.iter().map(|w| &w.rect)).map_or(0.0, |b| b.right - b.left);
    let end = rows[at].rect.right + wide + rows[to].tall / 2.0;
    (end > rights.fold(f32::MIN, f32::max)).then_some(to)
}

/// A wrap before the recognisable part of an address. Return where the
/// first piece starts, and whether two full lines cut a host in half.
fn split_start(row: &Row<'_>, next: &Row<'_>) -> Option<(usize, bool)> {
    let head = &next.words[0].text;
    if !head.contains(['@', '/']) || row.words.last()?.text.contains('@') {
        return None;
    }
    let words = row.words;
    let mut at = words.len() - 1;
    // The dot in "anna." "smith-" can have a little space after it.
    while at > 0 && words[at - 1].text.ends_with('.') {
        let gap = words[at].rect.left - words[at - 1].rect.right;
        if gap <= -row.tall || gap >= BEFORE_GAP * row.tall {
            break;
        }
        at -= 1;
    }
    let part = joined_text(&words[at..]);
    if head.contains('@') && !head.contains('/') {
        let local = part
            .chars()
            .all(|c| c.is_alphanumeric() || ".-_+".contains(c));
        // A dot on its own is common in amounts, versions and file names.
        let incomplete = part.ends_with(['-', '+']) || part.contains('_');
        return (local && incomplete && !part.ends_with('.')).then_some((at, false));
    }
    // A cut inside "https://" can make the second line look like a new scheme.
    if !part.is_empty()
        && ["http://", "https://"].iter().any(|scheme| {
            let Some((before, after)) = scheme.split_at_checked(part.len()) else {
                return false;
            };
            !after.is_empty()
                && before.eq_ignore_ascii_case(&part)
                && head
                    .get(..after.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(after))
        })
    {
        return Some((at, false));
    }
    let (p, q) = (row.rect, next.rect);
    let margin = row.tall.max(next.tall) * 0.5;
    let (rest, _) = head.split_once('/')?;
    let full = (p.right - q.right).abs() < margin;
    // A cut inside the last label can leave neither half a host
    // ("example.t" and "est/path"). The path may end mid-line.
    let cut = !part.ends_with('.') && !is_host(&part) && !is_host(rest);
    if (p.left - q.left).abs() >= margin
        || !full && !cut
        || part.len() < 2
        || begins(&part)
        || begins(head)
    {
        return None;
    }
    let host = part + rest;
    let valid = host.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    });
    (valid && is_host(&host)).then_some((at, full))
}

/// A host split across full lines may have a path running on to a
/// third line. A short last piece can be read separately from the text
/// beside it. Look directly under the left margin, even in that case.
fn path_end(rows: &[Row<'_>], reach: f32, at: usize) -> Option<usize> {
    let row = &rows[at];
    if row.words.len() > 2 {
        return None;
    }
    let to = below(rows, reach, at).find(|&b| {
        let q = &rows[b];
        let h = row.tall.max(q.tall);
        q.rect.top - row.rect.bottom < 1.5 * h && (row.rect.left - q.rect.left).abs() < h * 0.5
    })?;
    let first = &rows[to].words[0];
    let digits = !first.text.is_empty() && first.text.chars().all(|c| c.is_ascii_digit());
    ((digits || is_part(first)) && !begins(&first.text) && !first.text.contains('@')).then_some(to)
}

/// Query punctuation survives where letters (and even whole words) can
/// be missing. The recogniser sometimes reads '=' as a long dash.
fn parameter(word: &Word) -> bool {
    word.text.contains(['?', '=', '&', '%'])
        || word.text.contains('\u{2014}') && word.text.contains(char::is_alphanumeric)
}

/// A code split by OCR can contain both letters and digits, or leave
/// a block of capitals on its own.
fn code_piece(text: &str) -> bool {
    !text.is_empty()
        && (text.bytes().all(|c| c.is_ascii_uppercase())
            || text.bytes().all(|c| c.is_ascii_alphanumeric())
                && text.bytes().any(|c| c.is_ascii_digit()))
}

/// Even if the next piece appears to fit beside the first, the recogniser
/// may have lost the words between them. Require address evidence on both
/// lines before relaxing the width check.
fn query_continuation(
    rows: &[Row<'_>],
    reach: f32,
    at: usize,
    from: Option<f32>,
    rest: bool,
) -> Option<usize> {
    let row = &rows[at];
    let last = &row.words.last()?.text;
    let query = last.ends_with(['?', '&', '=']);
    let dash = last.ends_with('-');
    let short_rest = rest && row.words.len() <= 2;
    let split = short_rest && row.words.iter().any(parameter);
    let code = rest && row.words.len() == 1 && code_piece(last);
    if last.contains('@') || !query && !dash && !split && !code {
        return None;
    }
    if from.is_none() && !short_rest {
        let line = joined_text(row.words);
        let lower = line.to_ascii_lowercase();
        let broken = (lower.contains("https") || lower.contains("www"))
            && lower.contains('/')
            && (lower.contains('.') || lower.matches('/').count() >= 2);
        if !broken
            && !row
                .words
                .iter()
                .any(|w| !w.text.contains('@') && is_address(&w.text, Reading::Extended))
        {
            return None;
        }
    }
    for to in below(rows, reach, at) {
        let next = &rows[to];
        let first = &next.words[0];
        let overlap = row.rect.left < first.rect.right && first.rect.left < row.rect.right;
        let marked = parameter(first)
            || next
                .words
                .windows(2)
                .take(2)
                .take_while(|pair| pair[1].rect.left - pair[0].rect.right < next.tall)
                .any(|pair| parameter(&pair[1]));
        let short = next.rect.top - row.rect.bottom < 1.5 * row.tall.max(next.tall);
        if !(row.aligns(next, from.unwrap_or(row.rect.left), None) || marked && short && overlap) {
            continue;
        }
        let text = &first.text;
        if begins(text) || text.contains('@') {
            return None;
        }
        let path = text.contains(['-', '/'])
            || !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
        return (marked || path && (query || dash) || code && code_piece(text)).then_some(to);
    }
    None
}

/// Follow the query only through its own pieces. Ordinary text or the
/// beginning of another address stops it, including after a wide gap.
fn query_end(row: &Row<'_>, joined: &[bool]) -> usize {
    for (i, &together) in joined.iter().enumerate() {
        if together {
            continue;
        }
        let word = &row.words[i + 1];
        let gap = word.rect.left - row.words[i].rect.right;
        let close = gap > -row.tall && gap < row.tall;
        let text = &word.text;
        let piece = close && (matches!(text.as_str(), "." | "_" | "-") || code_piece(text));
        let continues = (close
            || text.starts_with(['?', '&', '=', '%', '\u{2014}'])
            || text.contains('&') && parameter(&row.words[i]))
            && parameter(word)
            && !is_address(text, Reading::Extended);
        if !piece && !continues {
            return i;
        }
    }
    joined.len()
}

/// Follow a word to the first piece of its group, shortening the path for
/// later lookups. Group zero holds every word under a cover.
fn group(parent: &mut [usize], mut i: usize) -> usize {
    while i != parent[i] {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// Which words of `lines` are hidden by the `redacted` rectangles: each one covered in any
/// part, and with it all pieces of the same link, address or number ([`joined_words`]), in the
/// next line too ([`goes_on`]).
pub(crate) fn hidden_words(lines: &[Line], redacted: &[RectF]) -> Vec<Vec<bool>> {
    // A new reading can change which row or box follows an address.
    // Always include both 0.9.0 readings with their own continuation state.
    // The extra edges can merge their groups, never split them.
    hidden_with(
        lines,
        redacted,
        &[Reading::Literal, Reading::Misread, Reading::Extended],
    )
}

fn hidden_with(lines: &[Line], redacted: &[RectF], readings: &[Reading]) -> Vec<Vec<bool>> {
    let under = |l: &Line| l.words.iter().map(|w| is_redacted(w, redacted)).collect();
    let mut hidden: Vec<Vec<bool>> = lines.iter().map(under).collect();
    if !hidden.iter().flatten().any(|h| *h) {
        return hidden;
    }
    // Different readings can give a piece two different continuations.
    // Joining whole groups keeps both hidden whichever part was covered.
    let mut parent = Vec::with_capacity(1 + hidden.iter().map(Vec::len).sum::<usize>());
    parent.push(0);
    let mut rows = Vec::new();
    for (line, covered) in lines.iter().zip(&hidden) {
        if let Some(row) = Row::of(parent.len(), line) {
            rows.push(row);
        }
        for &under in covered {
            parent.push(if under { 0 } else { parent.len() });
        }
    }
    let mut join = |a, b| {
        let a = group(&mut parent, a);
        let b = group(&mut parent, b);
        parent[a.max(b)] = a.min(b);
    };
    // From the top down, so that a line's rest is known before the line it goes on in.
    rows.sort_by(|a, b| a.rect.top.total_cmp(&b.rect.top));
    let reach = rows
        .iter()
        .map(|r| r.rect.bottom - r.rect.top)
        .fold(0.0, f32::max)
        * 2.5;
    // As the text reads, and then with addresses the recogniser misread: these only ever hide
    // more, whatever they change in the words round them.
    let mut query = vec![false; rows.len()];
    for &reading in readings {
        let mut rest = vec![false; rows.len()];
        for (at, row) in rows.iter().enumerate() {
            let (joined, ends) = joined_words(row.words, rest[at], reading);
            for (i, &together) in joined.iter().enumerate() {
                if together {
                    join(row.first + i, row.first + i + 1);
                }
            }
            // A line may break inside an address before the part that shows it to be one.
            let begun = joined.iter().rposition(|j| !j).map_or(0, |i| i + 1);
            if reading == Reading::Extended
                && let Some(to) = below(&rows, reach, at)
                    .find(|&b| row.aligns(&rows[b], row.words[begun].rect.left, None))
                && let Some((start, host)) = split_start(row, &rows[to])
            {
                for i in start..joined.len() {
                    join(row.first + i, row.first + i + 1);
                }
                join(row.first + joined.len(), rows[to].first);
                if host && let Some(end) = path_end(&rows, reach, to) {
                    join(rows[to].first, rows[end].first);
                }
            }
            if reading == Reading::Extended {
                // Add only to the ordinary joins. A damaged query must
                // never supersede a reading that already hides a piece.
                let continued = rest[at] || query[at];
                if continued {
                    let end = query_end(row, &joined);
                    for (i, &together) in joined[..end].iter().enumerate() {
                        if !together {
                            join(row.first + i, row.first + i + 1);
                        }
                    }
                }
                if let Some(to) = query_continuation(&rows, reach, at, ends, continued) {
                    query[to] = true;
                    join(row.first + joined.len(), rows[to].first);
                }
            }
            let held = reading != Reading::Literal
                && row.words[joined.len()].text.ends_with(['-', '_', '+', '/']);
            let half = held.then(|| (row.words[begun].rect.left, true));
            let ends = ends.map(|from| (from, false)).or(half);
            if let Some(to) = ends.and_then(|ends| goes_on(&rows, reach, at, ends, reading)) {
                rest[to] = true;
                join(row.first + joined.len(), rows[to].first);
            }
        }
    }
    for (i, covered) in hidden.iter_mut().flatten().enumerate() {
        *covered = group(&mut parent, i + 1) == 0;
    }
    hidden
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::line;

    /// A level word's letters are as tall as its box, a tilted one's are not: with its height
    /// as read, or without.
    #[test]
    fn a_tilted_word_s_letters_are_not_as_tall_as_its_box() {
        let word = |text: &str, w: f32, h: f32, height| {
            let rect = RectF {
                left: 5.0,
                top: 7.0,
                right: 5.0 + w,
                bottom: 7.0 + h,
            };
            let text = text.to_owned();
            Word { text, rect, height }.letter_height()
        };
        // As Segoe UI 20 px is read.
        for (text, w, h) in [("fill", 20.0, 15.0), ("Page", 43.0, 19.0), ("I", 2.0, 14.0)] {
            assert_eq!(word(text, w, h, None), h, "{text}");
        }
        assert_eq!(word("1234567890123456", 120.0, 32.0, Some(15.0)), 15.0);
        // 26 digits 11 px tall, turned by 12 degrees on a page of level text.
        let letters = word("23456789023456789023456789", 200.0, 50.0, None);
        assert!((11.0..20.0).contains(&letters), "{letters}");
        // 16 wide capitals 16 px tall in Verdana, turned the same way.
        let letters = word("MWMWMWMWMWMWMWMW", 286.0, 76.0, None);
        assert!((16.0..32.0).contains(&letters), "{letters}");
    }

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
                        height: None,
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
                height: None,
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
            Word {
                text,
                rect,
                height: None,
            }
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

    /// Where a line begins, and its words with their widths.
    type Placed<'a> = (f32, &'a [(&'a str, f32)]);

    /// Lines 12 px high, 20 px apart, each beginning at its first number: words with their
    /// widths, 5 px apart.
    fn paragraph(lines: &[Placed<'_>]) -> Recognised {
        let mut r = Recognised::default();
        for (i, (left, words)) in lines.iter().enumerate() {
            let words: Vec<_> = words.iter().map(|&(t, wide)| (t, wide, 5.0)).collect();
            let mut line = spaced(&words).lines.remove(0);
            for w in &mut line.words {
                w.rect.left += left;
                w.rect.right += left;
                w.rect.top += 20.0 * i as f32;
                w.rect.bottom += 20.0 * i as f32;
            }
            r.lines.push(line);
        }
        r
    }

    /// An address that goes on in the next line, and the one after, is hidden whole whichever
    /// line is covered, in all the text and in a selection of one line.
    #[test]
    fn an_address_over_lines_is_hidden_whole() {
        let r = paragraph(&[
            (
                0.0,
                &[
                    ("Please", 40.0),
                    ("reset", 30.0),
                    ("it", 10.0),
                    ("today,", 40.0),
                    ("here", 50.0),
                ],
            ),
            (
                0.0,
                &[("at", 15.0), ("https://example.com/account/", 180.0)],
            ),
            (0.0, &[("reset-password-for-the-user-", 195.0)]),
            (
                0.0,
                &[
                    ("anna?code=482139", 120.0),
                    ("or", 12.0),
                    ("call", 25.0),
                    ("me.", 18.0),
                ],
            ),
        ]);
        let want = [
            "Please reset it today, here",
            "at [REDACTED]",
            "[REDACTED]",
            "[REDACTED] call me.",
        ];
        for (line, word) in [(1, 1), (2, 0), (3, 0)] {
            let over = [r.lines[line].words[word].rect];
            assert_eq!(crate::all_text(&r, &over), want.join("\r\n"), "line {line}");
            for (line, want) in want.iter().enumerate() {
                let at = |word| crate::WordIndex { line, word };
                assert_eq!(&crate::text_of(&r, (at(0), at(9)), &over), want);
            }
        }
        // Beginning under the address, beside a name in front of it; and in the middle.
        let link = ("https://example.com/", 150.0);
        let cases: [&[Placed<'_>]; 2] = [
            &[
                (0.0, &[("Link:", 60.0), link]),
                (65.0, &[("account", 70.0)]),
            ],
            &[(0.0, &[link]), (45.0, &[("account", 60.0)])],
        ];
        for lines in cases {
            let r = paragraph(lines);
            let text = crate::all_text(&r, &[r.lines[1].words[0].rect]);
            assert!(!text.contains("example"), "{text:?}");
        }
    }

    /// An email address that breaks at its hyphen, and a link whose `://` was misread, are
    /// hidden whole whichever line is covered. Where the next line is no address, a hyphen
    /// joins nothing.
    #[test]
    fn an_address_that_does_not_read_as_one_in_its_first_line_is_hidden_whole() {
        let cases: [&[Placed<'_>]; 5] = [
            &[
                (0.0, &[("Write", 40.0), ("to", 12.0), ("anna.smith-", 80.0)]),
                (0.0, &[("jones@example.com", 130.0), ("or", 12.0)]),
            ],
            &[
                (
                    0.0,
                    &[
                        ("From", 40.0),
                        ("me@example.org,", 110.0),
                        ("copy", 40.0),
                        ("to", 12.0),
                        ("anna.smith-", 80.0),
                    ],
                ),
                (0.0, &[("jones@example.com", 130.0), ("or", 12.0)]),
            ],
            &[
                (0.0, &[("See", 20.0), ("https:/[example.com/", 160.0)]),
                (0.0, &[("reset?code=482139", 130.0), ("or", 12.0)]),
            ],
            &[
                (0.0, &[("See", 20.0), ("https:\"example.com/", 160.0)]),
                (0.0, &[("reset?code=482139", 130.0), ("or", 12.0)]),
            ],
            &[
                (0.0, &[("See", 20.0), ("http;//example.com/", 160.0)]),
                (0.0, &[("reset?code=482139", 130.0), ("or", 12.0)]),
            ],
        ];
        for lines in cases {
            let r = paragraph(lines);
            for at in [r.lines[0].words.len() - 1, r.lines[0].words.len()] {
                let line = usize::from(at == r.lines[0].words.len());
                let word = if line == 0 { at } else { 0 };
                let text = crate::all_text(&r, &[r.lines[line].words[word].rect]);
                let shown = ["smith", "jones", "example.com", "482139"];
                assert!(!shown.iter().any(|s| text.contains(s)), "{text:?}");
            }
        }
        let r = paragraph(&[
            (0.0, &[("a", 10.0), ("well-", 150.0)]),
            (
                0.0,
                &[("known", 60.0), ("HTTP-Server", 80.0), ("https,", 40.0)],
            ),
        ]);
        let over = |line: usize, word: usize| {
            let text = crate::all_text(&r, &[r.lines[line].words[word].rect]);
            text.replace("\r\n", " ")
        };
        assert_eq!(over(0, 1), "a [REDACTED] known HTTP-Server https,");
        assert_eq!(over(1, 0), "a well- [REDACTED] HTTP-Server https,");
        assert_eq!(over(1, 1), "a well- known [REDACTED] https,");
        assert_eq!(over(1, 2), "a well- known HTTP-Server [REDACTED]");
    }

    /// An address goes on over a line's end into what only looks like a link's beginning, and
    /// takes the piece before one with it.
    #[test]
    fn a_part_of_an_address_that_begins_with_http_is_hidden_with_it() {
        for next in [
            "http_redirect=1&token=SECRET",
            "https_only=true&code=SECRET",
            "http/callback?secret=SECRET",
            "https.verify?key=SECRET",
            "https:/[SECRET.example",
        ] {
            let r = paragraph(&[
                (
                    0.0,
                    &[("See", 20.0), ("https://example.com/auth?next=", 190.0)],
                ),
                (0.0, &[(next, 180.0), ("now", 20.0)]),
            ]);
            let text = crate::all_text(&r, &[r.lines[0].words[1].rect]);
            assert!(!text.contains("SECRET"), "{text:?}");
            let text = crate::all_text(&r, &[r.lines[1].words[0].rect]);
            assert!(!text.contains("example"), "{text:?}");
        }
        let r = spaced(&[("anna", 40.0, 5.0), ("http_user@example.com", 150.0, 20.0)]);
        assert_eq!(copied(&r, 0), "[REDACTED]");
        assert_eq!(copied(&r, 1), "[REDACTED]");
    }

    /// A misread address further on in the next line takes nothing away from what is hidden
    /// without it, here by looking like a second email address.
    #[test]
    fn a_misread_address_only_adds_to_what_is_hidden() {
        let mut r = paragraph(&[
            (0.0, &[("Write", 40.0), ("anna@example.com", 260.0)]),
            (
                0.0,
                &[
                    ("&token=SECRET", 100.0),
                    ("https;//example.org", 120.0),
                    ("bo@example.net", 90.0),
                ],
            ),
        ]);
        r.lines[1].words[2].rect.left += 3.0;
        let text = crate::all_text(&r, &[r.lines[0].words[1].rect]);
        assert!(!text.contains("SECRET"), "{text:?}");
        let text = crate::all_text(&r, &[r.lines[1].words[0].rect]);
        assert!(!text.contains("anna"), "{text:?}");
    }

    /// Two parts of a continuation, read right first. The ordinary pass
    /// follows the host, the misread scheme follows the start of the line.
    #[test]
    fn covering_either_continuation_hides_the_whole_address() {
        let mut r = paragraph(&[
            (0.0, &[]),
            (149.0, &[("part-two", 70.0)]),
            (0.0, &[("code=part-one-", 145.0)]),
            (0.0, &[("Done", 40.0)]),
        ]);
        r.lines[0] = spaced(&[
            ("https:Vhost.test", 110.0, 7.0),
            ("go/", 25.0, 7.0),
            ("example.test/r?", 100.0, 0.0),
        ])
        .lines
        .remove(0);
        let left = &mut r.lines[2].words[0].rect;
        left.top = 21.0;
        left.bottom = 33.0;
        for (line, word) in [(0, 2), (1, 0), (2, 0)] {
            let over = r.lines[line].words[word].rect;
            assert_eq!(
                crate::all_text(&r, &[over]),
                "[REDACTED]\r\n[REDACTED]\r\n[REDACTED]\r\nDone"
            );
        }
    }

    #[test]
    fn a_wrapped_address_prefers_its_own_column() {
        let mut r = paragraph(&[
            (0.0, &[("Owner", 84.0)]),
            (96.0, &[("https://example.test/download?", 200.0)]),
            (0.0, &[("Alice", 50.0)]),
            (96.0, &[("code=1234", 90.0)]),
        ]);
        for (i, line) in r.lines.iter_mut().enumerate() {
            let rect = &mut line.words[0].rect;
            rect.top = (i / 2) as f32 * 20.0;
            rect.bottom = rect.top + 12.0;
        }
        for i in [1, 3] {
            let over = r.lines[i].words[0].rect;
            assert_eq!(
                crate::all_text(&r, &[over]),
                "Owner\r\n[REDACTED]\r\nAlice\r\n[REDACTED]"
            );
        }
    }

    #[test]
    fn a_neighbouring_column_does_not_make_an_address_line_wider() {
        let mut r = paragraph(&[
            (0.0, &[("www.example.test/orders/", 210.0)]),
            (0.0, &[("2026/december/482139/d", 205.0)]),
            (0.0, &[("etails", 30.0)]),
            (224.0, &[("Alice", 50.0)]),
        ]);
        let beside = &mut r.lines[3].words[0].rect;
        beside.top = 8.0;
        beside.bottom = 20.0;
        for i in 0..3 {
            let over = r.lines[i].words[0].rect;
            assert_eq!(
                crate::all_text(&r, &[over]),
                "[REDACTED]\r\n[REDACTED]\r\n[REDACTED]\r\nAlice"
            );
        }
    }

    #[test]
    fn a_host_cut_at_the_margin_stays_hidden_with_its_path() {
        for (start, end) in [
            ("exam", "ple.test/share/1234"),
            ("example.te", "st/share/1234"),
            ("htt", "ps://example.test/share"),
        ] {
            let r = paragraph(&[
                (0.0, &[("See", 30.0), (start, 65.0)]),
                (0.0, &[(end, 100.0)]),
            ]);
            for (line, word) in [(0, 1), (1, 0)] {
                let over = r.lines[line].words[word].rect;
                assert_eq!(crate::all_text(&r, &[over]), "See [REDACTED]\r\n[REDACTED]");
            }
        }
        let r = paragraph(&[
            (0.0, &[("Please", 38.0), ("open", 28.0)]),
            (0.0, &[("example.test/share", 144.0)]),
        ]);
        let over = r.lines[1].words[0].rect;
        assert_eq!(crate::all_text(&r, &[over]), "Please open\r\n[REDACTED]");
    }

    #[test]
    fn a_host_cut_in_its_last_label_can_end_on_a_short_line() {
        for (start, end, hidden) in [
            ("example.t", "est/path", true),
            ("report.pdf", "notes/date", false),
            ("End.", "notes/date", false),
            ("Open", "example.test/path", false),
        ] {
            let r = paragraph(&[(0.0, &[(start, 136.0)]), (0.0, &[(end, 95.0)])]);
            for i in 0..2 {
                let over = [r.lines[i].words[0].rect];
                let other = crate::WordIndex {
                    line: 1 - i,
                    word: 0,
                };
                assert_eq!(
                    crate::text_of(&r, (other, other), &over) == "[REDACTED]",
                    hidden,
                    "{start}, {end}"
                );
            }
        }
    }

    #[test]
    fn a_dot_read_apart_and_a_misread_hyphen_stay_with_the_email() {
        for pieces in [
            &[("anna.", 40.0), ("smith-", 45.0)][..],
            &[("anna_smith", 90.0)],
        ] {
            let r = paragraph(&[(0.0, pieces), (0.0, &[("jones@example.test", 125.0)])]);
            for word in r.lines.iter().flat_map(|l| &l.words) {
                assert_eq!(
                    crate::all_text(&r, &[word.rect]),
                    "[REDACTED]\r\n[REDACTED]"
                );
            }
        }
    }

    #[test]
    fn a_path_can_wrap_again_after_the_host() {
        let mut r = paragraph(&[
            (0.0, &[("See", 30.0), ("example.", 40.0), ("co", 20.0)]),
            (0.0, &[("m/share/48213", 100.0)]),
            (14.0, &[("to", 16.0), ("continue", 58.0)]),
            (0.0, &[("9", 8.0)]),
        ]);
        let digit = &mut r.lines[3].words[0].rect;
        digit.top = 41.0;
        digit.bottom = 53.0;
        for (line, word) in [(0, 1), (0, 2), (1, 0), (3, 0)] {
            let over = [r.lines[line].words[word].rect];
            assert_eq!(
                crate::all_text(&r, &over),
                "See [REDACTED]\r\n[REDACTED]\r\nto continue\r\n[REDACTED]"
            );
            let at = |line, word| crate::WordIndex { line, word };
            assert_eq!(
                crate::text_of(&r, (at(3, 0), at(3, 0)), &over),
                "[REDACTED]"
            );
        }
    }

    #[test]
    fn two_separate_addresses_and_a_note_stay_copyable() {
        for (first, last) in [
            ("End.", "alice@example.test"),
            ("Alice", "alice@example.test"),
            ("h", "example.test/orders"),
            ("...", "example.test/orders"),
            ("work-in-progress", "https://example.test"),
            ("well-known", "alice@example.test"),
            ("report.pdf", "alice@example.test"),
            ("10.80", "alice@example.test"),
            ("v1.2.3", "alice@example.test"),
            ("https://first.test?", "https://second.test?key=value"),
        ] {
            let r = paragraph(&[(0.0, &[(first, 110.0)]), (0.0, &[(last, 110.0)])]);
            let over = [r.lines[0].words[0].rect];
            assert_eq!(crate::all_text(&r, &over), format!("[REDACTED]\r\n{last}"));
        }
    }

    #[test]
    fn a_short_query_after_a_wrap_can_be_missing_letters() {
        let mut r = paragraph(&[
            (0.0, &[("https://example.test/reset-", 220.0)]),
            (0.0, &[("password?", 66.0)]),
            (0.0, &[("user=an", 44.0), ("&next=home", 66.0)]),
            (0.0, &[("Done", 40.0)]),
        ]);
        let tail = &mut r.lines[2].words[1].rect;
        tail.left += 80.0;
        tail.right += 80.0;
        for i in 0..3 {
            let mask = r.lines[i].words[0].rect;
            assert_eq!(
                crate::all_text(&r, &[mask]),
                "[REDACTED]\r\n[REDACTED]\r\n[REDACTED]\r\nDone"
            );
        }
    }

    #[test]
    fn a_damaged_query_can_start_inside_the_left_margin() {
        for (start, end, left) in [
            ("https:/'example.test/account?", "code=482139", 78.0),
            ("https_/]example.test/reset-", "file-482139", 30.0),
        ] {
            let r = paragraph(&[
                (30.0, &[(start, 210.0)]),
                (left, &[(end, 81.0)]),
                (30.0, &[("Done", 40.0)]),
            ]);
            for i in 0..2 {
                let over = [r.lines[i].words[0].rect];
                assert_eq!(
                    crate::all_text(&r, &over),
                    "[REDACTED]\r\n[REDACTED]\r\nDone"
                );
            }
        }
        let r = paragraph(&[(0.0, &[("Order?", 70.0)]), (0.0, &[("id=7234", 90.0)])]);
        let over = [r.lines[0].words[0].rect];
        assert_eq!(crate::all_text(&r, &over), "[REDACTED]\r\nid=7234");
    }

    #[test]
    fn a_misread_equals_sign_can_precede_missing_letters() {
        let mut r = paragraph(&[
            (0.0, &[("https://example.test/reset-", 220.0)]),
            (0.0, &[("password?", 66.0)]),
            (0.0, &[("user\u{2014}anna.", 54.0), ("907&next=home", 72.0)]),
        ]);
        let right = &mut r.lines[2].words[1].rect;
        right.left += 72.0;
        right.right += 72.0;
        for word in r.lines.iter().flat_map(|line| &line.words) {
            assert_eq!(
                crate::all_text(&r, &[word.rect]),
                "[REDACTED]\r\n[REDACTED]\r\n[REDACTED]"
            );
        }
    }

    #[test]
    fn unrelated_numbers_after_a_path_stay_copyable() {
        for other in ["total=246", "2026", "tax 7%"] {
            let mut r = paragraph(&[
                (0.0, &[("https://example.test/download/", 280.0)]),
                (0.0, &[("build/file", 82.0), (other, 70.0)]),
            ]);
            let beside = &mut r.lines[1].words[1].rect;
            beside.left += 80.0;
            beside.right += 80.0;
            let over = [r.lines[0].words[0].rect];
            assert_eq!(
                crate::all_text(&r, &over),
                format!("[REDACTED]\r\n[REDACTED] {other}")
            );
        }
    }

    #[test]
    fn a_space_before_the_slashes_does_not_expose_the_next_line() {
        let mut r = paragraph(&[(0.0, &[]), (0.0, &[("abc12/join", 85.0)])]);
        r.lines[0] = spaced(&[
            ("https", 38.0, 3.0),
            (":", 3.0, 5.0),
            ("/", 4.0, 3.0),
            ("/", 4.0, 3.0),
            ("example.test/invite/9", 120.0, 0.0),
        ])
        .lines
        .remove(0);
        for word in r.lines.iter().flat_map(|line| &line.words) {
            assert_eq!(
                crate::all_text(&r, &[word.rect]),
                "[REDACTED]\r\n[REDACTED]"
            );
        }
        let note = spaced(&[("Note:", 40.0, 5.0), ("/tmp", 60.0, 0.0)]);
        assert_eq!(copied(&note, 1), "Note: [REDACTED]");
    }

    #[test]
    fn punctuation_in_a_web_prefix_does_not_expose_a_wrapped_path() {
        for prefix in [
            "https_;/]cdn.example.org/services/",
            "HTTPS/_/_cdn.example.org/services/",
            "www_:_example.org/orders/",
        ] {
            let r = paragraph(&[(0.0, &[(prefix, 270.0)]), (0.0, &[("details", 48.0)])]);
            for row in &r.lines {
                assert_eq!(
                    crate::all_text(&r, &[row.words[0].rect]),
                    "[REDACTED]\r\n[REDACTED]",
                    "{prefix}"
                );
            }
        }
        for word in ["http/user.id/profile", "http/1.1/home", "www_:_notes/today"] {
            let r = paragraph(&[(0.0, &[(word, 210.0)]), (0.0, &[("details", 48.0)])]);
            assert_eq!(copied(&r, 0), "[REDACTED]\r\ndetails", "{word}");
        }
    }

    #[test]
    fn a_cover_on_either_side_of_a_wrap_protects_the_query_in_both_copy_modes() {
        let mut r = paragraph(&[
            (0.0, &[("https://example.test/confirm?code=", 272.0)]),
            (
                0.0,
                &[
                    ("abc-12345", 72.0),
                    ("for", 24.0),
                    ("the", 24.0),
                    ("log", 24.0),
                ],
            ),
        ]);
        for (i, w) in r.lines[1].words.iter_mut().enumerate() {
            w.rect.left += i as f32 * 2.0;
            w.rect.right += i as f32 * 2.0;
        }
        for word in r.lines.iter().flat_map(|l| &l.words).take(3) {
            let mut cover = word.rect;
            cover.left -= 2.0;
            cover.right += 2.0;
            cover.top -= 2.0;
            cover.bottom += 2.0;
            assert_eq!(
                crate::all_text(&r, &[cover]),
                "[REDACTED]\r\n[REDACTED] the log"
            );
            for (line, word) in [(0, 0), (1, 0), (1, 1)] {
                let at = crate::WordIndex { line, word };
                assert_eq!(crate::text_of(&r, (at, at), &[cover]), "[REDACTED]");
            }
        }
    }

    fn wrapped_lines(rows: &[Vec<String>], tail: &str, height: f32, gap: f32) -> Vec<Line> {
        let mut lines = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let mut words = row.clone();
            if i + 1 == rows.len() {
                words.extend(tail.split_whitespace().map(str::to_owned));
            }
            let mut left = 0.0;
            let top = i as f32 * (height + 8.0);
            let mut line = Line::default();
            for text in words {
                let right = left + text.len() as f32 * 8.0;
                let rect = RectF {
                    left,
                    top,
                    right,
                    bottom: top + height,
                };
                line.words.push(Word {
                    text,
                    rect,
                    height: None,
                });
                left = right + gap;
            }
            lines.push(line);
        }
        lines
    }

    #[test]
    fn wrapped_addresses_never_reveal_a_box_hidden_in_090() {
        // Each boundary can stay inside a box, split the box or start a new row.
        // Cover every box, including each word that looks like prose after a wrap.
        let mut totals = (0, 0, 0);
        for pieces in [
            [
                "https://example.test/",
                "confirm?",
                "code=",
                "abc-12345",
                "XYZ",
            ],
            ["https:/[example.org/", "report=", "new-", "user-", "482139"],
            ["https", ":", "//example.test/", "?code=", "abc-12345"],
            ["www.example.test/", "orders/", "123", "item-", "42"],
            ["anna.", "smith-", "x@", "example.", "test"],
        ] {
            for mut layout in 0..3_usize.pow(4) {
                let mut rows = vec![vec![pieces[0].to_owned()]];
                for piece in pieces.iter().skip(1) {
                    match layout % 3 {
                        0 => rows.last_mut().unwrap().last_mut().unwrap().push_str(piece),
                        1 => rows.last_mut().unwrap().push((*piece).into()),
                        _ => rows.push(vec![(*piece).into()]),
                    }
                    layout /= 3;
                }
                if !(2..=3).contains(&rows.len()) {
                    continue;
                }
                for (height, gap) in [
                    (12.0, 7.0),
                    (16.0, 3.0),
                    (20.0, 10.0),
                    (10.0, 11.0),
                    (18.0, 8.0),
                ] {
                    for tail in [
                        "",
                        "for the log",
                        "in the log",
                        "to a friend",
                        "ABC then continue",
                    ] {
                        let lines = wrapped_lines(&rows, tail, height, gap);
                        for word in lines.iter().flat_map(|l| &l.words) {
                            let cover = [word.rect];
                            let old =
                                hidden_with(&lines, &cover, &[Reading::Literal, Reading::Misread]);
                            totals.0 += 1;
                            totals.1 += old.iter().flatten().count();
                            totals.2 += old.iter().flatten().filter(|h| **h).count();
                            let new = hidden_words(&lines, &cover);
                            assert!(
                                old.iter()
                                    .flatten()
                                    .zip(new.iter().flatten())
                                    .all(|(&a, &b)| !a || b),
                                "{rows:?} {height}/{gap} {tail} cover {word:?}: {old:?} -> {new:?}"
                            );
                        }
                    }
                }
            }
        }
        // Recorded directly with 597ab3e4: covers, word decisions and hidden words.
        // Guard against accidentally changing both sides of the comparison together.
        assert_eq!(totals, (42_800, 276_700, 108_802));
    }

    #[test]
    fn a_split_code_before_prose_stays_with_its_link() {
        for (prefix, code, suffix, then, rest) in [
            (
                "https://example.test/confirm?",
                "code=482139",
                "ABC",
                "then",
                "continue",
            ),
            (
                "https://example.test/confirm?code=",
                "abc-12345",
                "SECRET",
                "for",
                "Alice",
            ),
            (
                "https://example.test/confirm?",
                "code=482139",
                "abc",
                "then",
                "continue",
            ),
        ] {
            let tail = [code, suffix, then, rest].map(|t| (t, t.len() as f32 * 8.0));
            let mut r = paragraph(&[(0.0, &[(prefix, prefix.len() as f32 * 8.0)]), (0.0, &tail)]);
            for (i, w) in r.lines[1].words.iter_mut().enumerate() {
                w.rect.left += i as f32 * 2.0;
                w.rect.right += i as f32 * 2.0;
            }
            for word in r.lines.iter().flat_map(|l| &l.words).take(3) {
                let mut cover = word.rect;
                cover.left -= 2.0;
                cover.right += 2.0;
                cover.top -= 2.0;
                cover.bottom += 2.0;
                assert_eq!(
                    crate::all_text(&r, &[cover]),
                    format!("[REDACTED]\r\n[REDACTED] {then} {rest}")
                );
            }
        }
    }

    #[test]
    fn a_code_can_break_into_several_pieces_before_the_next_parameter() {
        let r = paragraph(&[
            (0.0, &[("https://example.test/confirm?", 232.0)]),
            (
                0.0,
                &[
                    ("code=482139", 88.0),
                    ("ABC", 24.0),
                    ("DEF", 24.0),
                    ("XYZ", 24.0),
                    ("&id=333", 56.0),
                ],
            ),
        ]);
        for w in r.lines.iter().flat_map(|l| &l.words) {
            assert_eq!(crate::all_text(&r, &[w.rect]), "[REDACTED]\r\n[REDACTED]");
        }
    }

    #[test]
    fn a_query_code_can_span_three_rows() {
        let r = paragraph(&[
            (0.0, &[("https://example.test/confirm?code=", 272.0)]),
            (0.0, &[("1234567", 56.0)]),
            (0.0, &[("89ABC", 40.0)]),
        ]);
        for row in &r.lines {
            assert_eq!(
                crate::all_text(&r, &[row.words[0].rect]),
                "[REDACTED]\r\n[REDACTED]\r\n[REDACTED]"
            );
        }
    }

    #[test]
    fn text_after_the_last_part_of_a_damaged_link_stays_copyable() {
        let mut r = paragraph(&[
            (0.0, &[("https:/[example.org/report=", 270.0)]),
            (
                0.0,
                &[
                    ("new-user-482139", 112.0),
                    ("for", 24.0),
                    ("the", 24.0),
                    ("log", 24.0),
                ],
            ),
        ]);
        for (i, w) in r.lines[1].words.iter_mut().enumerate() {
            w.rect.left += i as f32 * 4.0;
            w.rect.right += i as f32 * 4.0;
        }
        let cover = r.lines[0].words[0].rect;
        // At this gap 0.9.0 included "for" in the possible code. The other
        // words remain copyable, and a distinct gap keeps the whole phrase.
        let mut separate = r.clone();
        for word in &mut separate.lines[1].words[1..] {
            word.rect.left += 4.0;
            word.rect.right += 4.0;
        }
        assert_eq!(
            crate::all_text(&separate, &[cover]),
            "[REDACTED]\r\n[REDACTED] for the log"
        );
        assert_eq!(
            crate::all_text(&r, &[cover]),
            "[REDACTED]\r\n[REDACTED] the log"
        );
        r.lines[1].words[1].text = "part=2".into();
        assert!(!crate::all_text(&r, &[cover]).contains("part=2"));

        // The last word of the address may itself be in three pieces.
        for (i, t) in ["con", "ti", "nue"].into_iter().enumerate() {
            let w = &mut r.lines[1].words[1 + i];
            w.text = t.into();
            w.rect.left -= i as f32 * 8.0;
            w.rect.right -= i as f32 * 8.0;
        }
        assert_eq!(crate::all_text(&r, &[cover]), "[REDACTED]\r\n[REDACTED]");
    }

    /// What has "http" in it and is no link is a word like others: covered, it hides nothing
    /// beside it or in the next line, and nothing beside it hides it.
    #[test]
    fn ordinary_words_with_http_in_them_are_no_addresses() {
        for word in [
            "HTTP/1.1",
            "HTTP/2",
            "http(s)",
            "HTTP's",
            "http_proxy",
            "http.server",
            "http::StatusCode",
            "http:80",
            "http,https",
            "http+tls",
            "\"http\":80",
            "HTTP:",
        ] {
            let r = paragraph(&[
                (0.0, &[("Enable", 60.0), (word, 80.0)]),
                (0.0, &[("requests", 70.0), ("today", 50.0)]),
            ]);
            let over = |line: usize, at: usize| {
                crate::all_text(&r, &[r.lines[line].words[at].rect]).replace("\r\n", " ")
            };
            assert_eq!(over(0, 0), format!("[REDACTED] {word} requests today"));
            assert_eq!(over(0, 1), "Enable [REDACTED] requests today");
            assert_eq!(over(1, 0), format!("Enable {word} [REDACTED] today"));
        }
    }

    /// The text after a link that ends before its line is full is copied, and so are a list's
    /// other addresses, and what stands in another column or further down.
    #[test]
    fn what_follows_a_covered_address_in_the_next_line_is_copied() {
        let link = ("https://example.com/", 150.0);
        let long: &[_] = &[("Then", 30.0), ("call", 25.0), ("me", 200.0)];
        let cases: [&[Placed<'_>]; 6] = [
            &[(0.0, &[link]), (0.0, long)],
            &[(0.0, long), (0.0, &[link]), (0.0, &[("Bye", 20.0)])],
            &[
                (0.0, &[link][..]),
                (0.0, &[("https://example.org/", 148.0)]),
            ],
            &[
                (0.0, &[("anna@example.com", 130.0)][..]),
                (0.0, &[("bo@example.org", 110.0)]),
            ],
            &[(0.0, &[link][..]), (300.0, &[("account", 60.0)])],
            &[
                (0.0, &[link][..]),
                (0.0, &[]),
                (0.0, &[]),
                (0.0, &[("account", 60.0)]),
            ],
        ];
        for lines in cases {
            let r = paragraph(lines);
            let of = |l: &Line| l.words.iter().any(|w| w.text.contains("example.com"));
            let at = r.lines.iter().position(of).unwrap();
            let text = crate::all_text(&r, &[r.lines[at].words[0].rect]);
            let mut want: Vec<String> = Vec::new();
            for (i, l) in r.lines.iter().enumerate() {
                let words: Vec<_> = l.words.iter().map(|w| w.text.as_str()).collect();
                want.push(if i == at {
                    "[REDACTED]".into()
                } else {
                    words.join(" ")
                });
            }
            assert_eq!(text, want.join("\r\n"));
        }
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

    /// A link standing behind larger text on the same visual line (which OCR splits into
    /// two lines) is followed into the wrapped line below, both left-aligned and centred,
    /// while a distant column on the left is not joined.
    #[test]
    fn a_link_behind_larger_text_is_followed_into_the_next_line() {
        let word = |text: &str, left: f32, top: f32, right: f32, bottom: f32| Word {
            text: text.to_owned(),
            rect: RectF {
                left,
                top,
                right,
                bottom,
            },
            height: None,
        };
        // Left-aligned: large word on the left, normal link beside it, continuation under the
        // large word's left edge.
        let left_aligned = Recognised {
            lines: vec![
                Line {
                    words: vec![word("Notice", 20.0, 10.0, 180.0, 42.0)],
                },
                Line {
                    words: vec![word(
                        "https://portal.example.com/reset?",
                        192.0,
                        24.0,
                        460.0,
                        38.0,
                    )],
                },
                Line {
                    words: vec![
                        word(
                            "user=anna_smith&code=48213907&next=home",
                            20.0,
                            46.0,
                            360.0,
                            60.0,
                        ),
                        word("or", 368.0, 46.0, 384.0, 60.0),
                        word("call", 392.0, 46.0, 420.0, 60.0),
                        word("me.", 428.0, 46.0, 452.0, 60.0),
                    ],
                },
            ],
        };
        for over in [
            left_aligned.lines[1].words[0].rect,
            left_aligned.lines[2].words[0].rect,
        ] {
            let text = crate::all_text(&left_aligned, &[over]);
            assert!(!text.contains("portal.example.com"), "{text:?}");
            assert!(!text.contains("anna_smith"), "{text:?}");
            assert!(!text.contains("48213907"), "{text:?}");
            assert!(text.contains("Notice"), "{text:?}");
            assert!(text.contains("call me."), "{text:?}");
        }

        // Centred, with generous line height: large word + link span 100..520 (centre 310),
        // continuation spans 160..460 (centre 310).
        let centred = Recognised {
            lines: vec![
                Line {
                    words: vec![word("Reset", 100.0, 10.0, 210.0, 50.0)],
                },
                Line {
                    words: vec![word(
                        "https://portal.example.com/reset?",
                        222.0,
                        23.0,
                        520.0,
                        37.0,
                    )],
                },
                Line {
                    words: vec![word(
                        "user=anna_smith&code=48213907&next=home",
                        160.0,
                        58.0,
                        460.0,
                        72.0,
                    )],
                },
            ],
        };
        for over in [
            centred.lines[1].words[0].rect,
            centred.lines[2].words[0].rect,
        ] {
            let text = crate::all_text(&centred, &[over]);
            assert!(!text.contains("portal.example.com"), "{text:?}");
            assert!(!text.contains("48213907"), "{text:?}");
            assert!(text.contains("Reset"), "{text:?}");
        }

        // Separate column far to the left: must not be joined into the right column's link.
        let two_columns = Recognised {
            lines: vec![
                Line {
                    words: vec![word("Sidebar", 20.0, 10.0, 100.0, 40.0)],
                },
                Line {
                    words: vec![word("https://example.com/", 300.0, 22.0, 560.0, 36.0)],
                },
                Line {
                    words: vec![word("account", 20.0, 46.0, 220.0, 60.0)],
                },
            ],
        };
        let text = crate::all_text(&two_columns, &[two_columns.lines[1].words[0].rect]);
        assert!(text.contains("Sidebar"), "{text:?}");
        assert!(text.contains("account"), "{text:?}");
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
