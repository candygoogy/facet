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
    rects.into_iter().copied().reduce(|a, b| a.union(&b))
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
mod tests;
