//! The recognised words over the picture while Scan text is on: a faint accent over each
//! word, a stronger one over the selection, one band per line of it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use snip_geometry::{Point, PointF, RectF};
use snip_text::{Recognised, Word, WordIndex};

use crate::draw::ViewTransform;
use crate::painter::Painter;

/// The accent's opacity over a word, and over the selected words, 0 to 255.
// TODO(F8 observe): Snipping Tool's text highlight; snip's own strengths.
const WORD_ALPHA: u8 = 0x40;
const SELECTED_ALPHA: u8 = 0x99;
/// Corner radius of a highlight, in target pixels.
const RADIUS_PX: f32 = 2.0;
/// How far past a highlight's rectangle its pixels can reach, in target pixels: its
/// smoothed edge.
const EDGE_PX: f32 = 1.0;

/// The selected words, first and last, inclusive.
pub type WordRange = (WordIndex, WordIndex);

/// What [`paint_text_layer`] and [`WordLines::changed`] need of a scan's words, worked out
/// once per scan ([`WordLines::of`]): each line's word count and bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct WordLines {
    /// Tells the words of one scan from another's ([`WordLines::id`]).
    id: u64,
    /// Per line, in order: how many words it has and the union of their rectangles
    /// (`None` without any), in picture pixels.
    lines: Vec<(usize, Option<RectF>)>,
}

/// The next [`WordLines::id`].
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl WordLines {
    /// The lines of `r`.
    pub fn of(r: &Recognised) -> WordLines {
        WordLines {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            lines: r
                .lines
                .iter()
                .map(|l| (l.words.len(), union_of(&l.words)))
                .collect(),
        }
    }

    /// Different for the lines of every call of [`WordLines::of`], the same for their
    /// clones: two equal ids describe the same words.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The bounds of each line that has words, in picture pixels, in order.
    pub(crate) fn bounds(&self) -> impl Iterator<Item = RectF> + '_ {
        self.lines.iter().filter_map(|&(_, b)| b)
    }

    /// The bounds of every word, in picture pixels: where the highlights can paint (grow
    /// it by [`TEXT_LAYER_REACH_PX`] once placed). `None` without any.
    pub fn area(&self) -> Option<RectF> {
        self.bounds().reduce(|a, b| a.union(&b))
    }

    /// Where the highlights differ between the selection `a` and the selection `b`, in
    /// picture pixels: the bounds of each run of neighbouring lines whose selected words
    /// differ. Other lines look the same under both. Empty when nothing differs.
    pub fn changed(&self, a: Option<WordRange>, b: Option<WordRange>) -> Vec<RectF> {
        let mut out: Vec<RectF> = Vec::new();
        let mut last: Option<usize> = None;
        for (i, &(count, bounds)) in self.lines.iter().enumerate() {
            let Some(bounds) = bounds else { continue };
            if span(a, i, count) == span(b, i, count) {
                continue;
            }
            match out.last_mut() {
                Some(run) if last == Some(i.wrapping_sub(1)) => *run = run.union(&bounds),
                _ => out.push(bounds),
            }
            last = Some(i);
        }
        out
    }
}

/// Scan text's highlights as they show ([`paint_text_layer`]): the words, their lines, the
/// selection and where the read picture's top-left lies. Kept, shared, while they fade in
/// and out ([`crate::TIP`]); cloning one copies no words. Two are equal when they show the
/// same words (by their [`Arc`]s) the same way.
#[derive(Debug, Clone)]
pub struct Highlights {
    /// The words, in the read picture's pixels.
    pub words: Arc<Recognised>,
    /// Their lines ([`WordLines::of`] them).
    pub lines: Arc<WordLines>,
    /// The selected words, first and last, inclusive.
    pub selected: Option<WordRange>,
    /// Where the read picture's top-left lies, in the target's coordinates before its view
    /// (desktop pixels on the overlay, picture pixels in the editor).
    pub origin: Point,
}

impl PartialEq for Highlights {
    fn eq(&self, other: &Highlights) -> bool {
        Arc::ptr_eq(&self.words, &other.words)
            && Arc::ptr_eq(&self.lines, &other.lines)
            && self.selected == other.selected
            && self.origin == other.origin
    }
}

impl Highlights {
    /// Whether `a` and `b` are the highlights of one scan (its selection may differ): a new
    /// scan's replace them with a cross-fade, a new selection does not.
    pub fn same_scan(a: &Highlights, b: &Highlights) -> bool {
        Arc::ptr_eq(&a.lines, &b.lines)
    }
}

/// The words of line `line` (of `count` words) inside `range`, as `start..end`; `0..0`
/// when none are.
fn span(range: Option<WordRange>, line: usize, count: usize) -> (usize, usize) {
    let Some((a, z)) = range else {
        return (0, 0);
    };
    let (from, to) = (a.min(z), a.max(z));
    if line < from.line || line > to.line {
        return (0, 0);
    }
    let start = if line == from.line { from.word } else { 0 };
    let end = if line == to.line {
        to.word.saturating_add(1)
    } else {
        count
    };
    let end = end.min(count);
    let start = start.min(end);
    if start == end { (0, 0) } else { (start, end) }
}

/// The union of the rectangles of `words`, or `None` without any.
fn union_of(words: &[Word]) -> Option<RectF> {
    words.iter().map(|w| w.rect).reduce(|a, b| a.union(&b))
}

fn meets(a: &RectF, b: &RectF) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Paints the words of `r` (in picture pixels, placed by `view`; `lines` is
/// [`WordLines::of`] them) in `accent` (`[b, g, r, a]`; its alpha is replaced): faint over
/// each word outside `selected`, and over the words of `selected` (first and last word,
/// inclusive) one stronger band per line, gaps between its words included. Only lines and
/// words that reach the painter's clip are painted.
pub fn paint_text_layer(
    p: &mut Painter<'_>,
    r: &Recognised,
    lines: &WordLines,
    selected: Option<WordRange>,
    view: ViewTransform,
    accent: [u8; 4],
) {
    paint_text_highlights(p, r, lines, selected, view, accent, true, 1.0);
}

/// [`paint_text_layer`] at `opacity` (0.0 to 1.0), while the highlights fade in or out: no
/// two of them overlap, so each is painted that much fainter, without a layer.
pub fn paint_text_layer_faded(
    p: &mut Painter<'_>,
    h: &Highlights,
    view: ViewTransform,
    accent: [u8; 4],
    opacity: f32,
) {
    paint_text_highlights(
        p, &h.words, &h.lines, h.selected, view, accent, true, opacity,
    );
}

/// [`paint_text_layer`] at `opacity`, the faint highlight over each word left out without
/// `faint` (the Text extractor's lines show undimmed instead): only the selection's bands.
#[allow(
    clippy::too_many_arguments,
    reason = "the highlights' full description"
)]
pub(crate) fn paint_text_highlights(
    p: &mut Painter<'_>,
    r: &Recognised,
    lines: &WordLines,
    selected: Option<WordRange>,
    view: ViewTransform,
    accent: [u8; 4],
    faint: bool,
    opacity: f32,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let faded = |alpha: u8| (f32::from(alpha) * opacity).round() as u8;
    let (word_alpha, selected_alpha) = (faded(WORD_ALPHA), faded(SELECTED_ALPHA));
    let Some(shown) = p.area_shown() else {
        return;
    };
    // The pixels that can show, in picture pixels, grown by a highlight's smoothed edge.
    let s = if view.scale.abs() < f32::EPSILON {
        1.0
    } else {
        view.scale.abs()
    };
    let a = view.to_picture(PointF {
        x: shown.left as f32,
        y: shown.top as f32,
    });
    let z = view.to_picture(PointF {
        x: shown.right as f32,
        y: shown.bottom as f32,
    });
    let edge = EDGE_PX / s;
    let area = RectF {
        left: a.x.min(z.x) - edge,
        top: a.y.min(z.y) - edge,
        right: a.x.max(z.x) + edge,
        bottom: a.y.max(z.y) + edge,
    };
    let [b, g, red, _] = accent;
    // The lines that reach the area, with their words inside the selection.
    let visible = || {
        r.lines
            .iter()
            .zip(&lines.lines)
            .enumerate()
            .filter(|(_, (_, (_, bounds)))| bounds.is_some_and(|l| meets(&l, &area)))
            .map(|(i, (l, _))| (span(selected, i, l.words.len()), l.words.as_slice()))
    };
    for ((start, end), words) in visible().filter(|_| faint) {
        for (i, w) in words.iter().enumerate() {
            if (i < start || i >= end) && meets(&w.rect, &area) {
                p.fill_round_rect(view.rect(w.rect), RADIUS_PX, [b, g, red, word_alpha]);
            }
        }
    }
    for ((start, end), words) in visible() {
        if let Some(band) = words.get(start..end).and_then(union_of)
            && meets(&band, &area)
        {
            p.fill_round_rect(view.rect(band), RADIUS_PX, [b, g, red, selected_alpha]);
        }
    }
}

/// How far past a line's bounds the highlights [`paint_text_layer`] paints can change
/// pixels, in target pixels: grow a changed area ([`WordLines::changed`]) by it.
pub const TEXT_LAYER_REACH_PX: i32 = RADIUS_PX as i32 + EDGE_PX as i32;
