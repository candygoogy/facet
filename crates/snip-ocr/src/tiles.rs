//! Cutting a picture into pieces the recogniser takes, and putting the words back together.

use snip_geometry::{Rect, RectF, Size};
use snip_text::{Line, Recognised, Word};

use crate::OcrError;
use crate::bands::same_place;

/// A piece of the picture to recognise.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile {
    /// The part of the picture, in its pixels.
    pub source: Rect,
    /// How much the part is enlarged before it is recognised.
    pub scale: f32,
}

/// The fewest pixels a side may have; below it there is nothing to read.
const SMALLEST_SIDE: u32 = 4;

/// The most tiles one picture is cut into.
const MOST_TILES: usize = 64;

/// The tiles that cover a picture of `size`, in reading order (rows top to bottom, each
/// left to right).
///
/// A picture whose shorter side is under `min_side` is enlarged until that side reaches it.
/// A side that is still over `max_side` is cut into tiles of at most `max_side` pixels
/// (after enlarging), neighbours overlapping by `overlap` pixels of the picture.
/// [`OcrError::TooSmall`] for a side under 4 pixels, [`OcrError::TooLarge`] for more than
/// 64 tiles.
pub(crate) fn plan_tiles(
    size: Size,
    min_side: u32,
    max_side: u32,
    overlap: u32,
) -> Result<Vec<Tile>, OcrError> {
    let short = size.w.min(size.h);
    if short < SMALLEST_SIDE {
        return Err(OcrError::TooSmall);
    }
    let scale = if short < min_side {
        min_side as f32 / short as f32
    } else {
        1.0
    };
    // The longest side of a tile, in the picture's pixels.
    let limit = (max_side as f32 / scale).floor() as u32;
    let columns = spans(size.w, limit, overlap).ok_or(OcrError::TooLarge)?;
    let rows = spans(size.h, limit, overlap).ok_or(OcrError::TooLarge)?;
    if columns.len().saturating_mul(rows.len()) > MOST_TILES {
        return Err(OcrError::TooLarge);
    }
    let mut tiles = Vec::with_capacity(columns.len() * rows.len());
    for &(top, bottom) in &rows {
        for &(left, right) in &columns {
            tiles.push(Tile {
                source: Rect {
                    left,
                    top,
                    right,
                    bottom,
                },
                scale,
            });
        }
    }
    Ok(tiles)
}

/// Start and end of each piece of a side `len` long, each at most `limit` long, neighbours
/// overlapping by `overlap`. Pieces are balanced in length so parallel workers receive equal
/// work instead of a full-limit first tile and a small trailing sliver. `None` when the pieces
/// would be more than [`MOST_TILES`] or the overlap leaves no room to advance.
fn spans(len: u32, limit: u32, overlap: u32) -> Option<Vec<(i32, i32)>> {
    let len_i32 = i32::try_from(len).ok()?;
    let limit_i32 = i32::try_from(limit).ok()?;
    if len_i32 <= limit_i32 {
        return Some(vec![(0, len_i32)]);
    }
    let overlap_i32 = i32::try_from(overlap).ok()?;
    let max_step = limit_i32 - overlap_i32;
    if max_step <= 0 {
        return None;
    }
    let count = u64::from(len - overlap).div_ceil(max_step as u64);
    let count_usize = usize::try_from(count).ok()?;
    if count_usize > MOST_TILES {
        return None;
    }
    let span_len = (u64::from(len) + (count - 1) * u64::from(overlap)).div_ceil(count);
    let span_len = i32::try_from(span_len).ok()?;
    let step = span_len - overlap_i32;
    let mut out = Vec::with_capacity(count_usize);
    for k in 0..count_usize {
        let start = k as i32 * step;
        let end = if k + 1 == count_usize {
            len_i32
        } else {
            (start + span_len).min(len_i32)
        };
        out.push((start, end));
    }
    Some(out)
}

/// Subdivides a multi-tile plan (`scale == 1.0`) along its unsplit axis when it has fewer tiles
/// than `target_count` (for example, a `5120×2160` dual-monitor capture cut into 2 columns × 1 row
/// when 4 workers are available), keeping tiles balanced and in row-major reading order.
pub(crate) fn subdivide_for_parallelism(
    size: Size,
    tiles: Vec<Tile>,
    target_count: usize,
    overlap: u32,
    min_piece: u32,
) -> Vec<Tile> {
    if tiles.len() <= 1 || tiles.len() >= target_count || tiles.iter().any(|t| t.scale != 1.0) {
        return tiles;
    }
    let factor = target_count / tiles.len();
    let single_row = tiles
        .iter()
        .all(|t| t.source.top == 0 && t.source.bottom == size.h as i32);
    if single_row {
        let rows_count = factor.min((size.h / min_piece) as usize);
        if rows_count < 2 {
            return tiles;
        }
        let max_row = (u64::from(size.h) + (rows_count as u64 - 1) * u64::from(overlap))
            .div_ceil(rows_count as u64) as u32;
        let Some(rows) = spans(size.h, max_row, overlap) else {
            return tiles;
        };
        let mut grid = Vec::with_capacity(rows.len() * tiles.len());
        for &(top, bottom) in &rows {
            for col in &tiles {
                grid.push(Tile {
                    source: Rect {
                        left: col.source.left,
                        top,
                        right: col.source.right,
                        bottom,
                    },
                    scale: 1.0,
                });
            }
        }
        return grid;
    }
    tiles
}

/// How close to a tile's edge, in the picture's pixels, a word counts as touching it.
const EDGE: f32 = 2.0;

/// The words of all tiles, moved to the picture's pixels, in the tiles' order.
///
/// Where tiles overlap, each word is kept once:
/// - a word that lies in the overlap and touches the tile's edge there is dropped, as the
///   neighbouring tile sees it whole, unless that one drops it too ([`uncut_by_any`])
/// - a word that an earlier tile already gave (the same text, the rectangles overlapping
///   by more than half of the smaller one) is dropped
///
/// A line that continues in the tile beside it (their heights overlapping by more than
/// half of the smaller one) becomes one line, its words left to right. Lines left without
/// words are dropped.
pub(crate) fn merge_tiles(mut parts: Vec<(Tile, Recognised)>) -> Recognised {
    if parts.len() == 1
        && let Some((tile, found)) = parts.pop()
    {
        let identity = tile.source.left == 0 && tile.source.top == 0 && tile.scale == 1.0;
        let lines = found
            .lines
            .into_iter()
            .filter(|l| !l.words.is_empty())
            .map(|line| {
                if identity {
                    line
                } else {
                    Line {
                        words: line
                            .words
                            .into_iter()
                            .map(|w| to_picture(w, &tile))
                            .collect(),
                    }
                }
            })
            .collect();
        return Recognised { lines };
    }
    let sources: Vec<Rect> = parts.iter().map(|(t, _)| t.source).collect();
    let uncut = uncut_by_any(&parts, &sources);
    let mut lines: Vec<Joined> = Vec::new();
    // Only words that overlap at least one later tile can ever duplicate a word from a later
    // tile, so `kept` holds the overlap strips instead of every word of every tile.
    let mut kept: Vec<Word> = Vec::new();
    for (me, (tile, found)) in parts.into_iter().enumerate() {
        let earlier = &sources[..me];
        let later = &sources[me + 1..];
        let edges = InnerEdges::for_tile(&tile.source, &sources);
        let has_side_by_side = earlier.iter().any(|a| side_by_side(a, &tile.source));
        let mut fresh = Vec::with_capacity(found.lines.len());
        for line in found.lines {
            let words: Vec<Word> = line
                .words
                .into_iter()
                .map(|w| to_picture(w, &tile))
                .filter(|w| {
                    !edges.cuts(&w.rect, &tile.source).contains(&true)
                        || uncut.contains(&(me, w.rect))
                })
                .filter(|w| {
                    !overlaps_any(&w.rect, earlier) || !kept.iter().any(|k| same_word(k, w))
                })
                .collect();
            if !words.is_empty() {
                fresh.push(words);
            }
        }
        // Words of the same tile are never duplicates of each other.
        if !later.is_empty() {
            kept.extend(
                fresh
                    .iter()
                    .flatten()
                    .filter(|w| overlaps_any(&w.rect, later))
                    .cloned(),
            );
        }
        for words in fresh {
            join_or_add(&mut lines, words, me, &sources, has_side_by_side);
        }
    }
    Recognised {
        lines: lines.into_iter().map(|j| Line { words: j.words }).collect(),
    }
}

/// True when `r` overlaps any tile rectangle in `tiles`.
fn overlaps_any(r: &RectF, tiles: &[Rect]) -> bool {
    tiles.iter().any(|t| {
        r.left < t.right as f32
            && r.right > t.left as f32
            && r.top < t.bottom as f32
            && r.bottom > t.top as f32
    })
}

/// A line of the result, with the tiles its words came from and its cached vertical span.
struct Joined {
    words: Vec<Word>,
    tiles: Vec<usize>,
    top: f32,
    bottom: f32,
}

/// Adds the line `words` from tile `me`, joined to a line of the tile beside it when they
/// are one line.
fn join_or_add(
    lines: &mut Vec<Joined>,
    words: Vec<Word>,
    me: usize,
    sources: &[Rect],
    has_side_by_side: bool,
) {
    let (top, bottom) = span(&words);
    let beside = |t: &usize| matches!((sources.get(*t), sources.get(me)), (Some(a), Some(b)) if side_by_side(a, b));
    let target = lines.iter_mut().take_while(|_| has_side_by_side).find(|l| {
        !l.tiles.contains(&me)
            && l.tiles.iter().any(beside)
            && bottom.min(l.bottom) - top.max(l.top) > (bottom - top).min(l.bottom - l.top) / 2.0
    });
    match target {
        Some(l) => {
            for w in words {
                if !l.words.iter().any(|k| same_word(k, &w)) {
                    l.top = l.top.min(w.rect.top);
                    l.bottom = l.bottom.max(w.rect.bottom);
                    l.words.push(w);
                }
            }
            l.words.sort_by(|a, b| a.rect.left.total_cmp(&b.rect.left));
            l.tiles.push(me);
        }
        None => lines.push(Joined {
            words,
            tiles: vec![me],
            top,
            bottom,
        }),
    }
}

/// The top and bottom of a line of words.
fn span(words: &[Word]) -> (f32, f32) {
    words.iter().fold((f32::MAX, f32::MIN), |(t, b), w| {
        (t.min(w.rect.top), b.max(w.rect.bottom))
    })
}

/// True when `a` and `b` are different tiles of one row that meet or overlap.
fn side_by_side(a: &Rect, b: &Rect) -> bool {
    a.top == b.top
        && a.bottom == b.bottom
        && a.left != b.left
        && a.left <= b.right
        && b.left <= a.right
}

/// Precomputed overlapping neighbours of one tile, for fast inner-edge cut tests.
struct InnerEdges {
    right: Vec<Rect>,
    left: Vec<Rect>,
    below: Vec<Rect>,
    above: Vec<Rect>,
}

impl InnerEdges {
    fn for_tile(me: &Rect, sources: &[Rect]) -> Self {
        let mut out = Self {
            right: Vec::new(),
            left: Vec::new(),
            below: Vec::new(),
            above: Vec::new(),
        };
        for &n in sources {
            if n == *me {
                continue;
            }
            if n.left > me.left && n.left < me.right && n.right > me.right {
                out.right.push(n);
            }
            if n.right < me.right && n.right > me.left && n.left < me.left {
                out.left.push(n);
            }
            if n.top > me.top && n.top < me.bottom && n.bottom > me.bottom {
                out.below.push(n);
            }
            if n.bottom < me.bottom && n.bottom > me.top && n.top < me.top {
                out.above.push(n);
            }
        }
        out
    }

    /// The edges of the tile `me` (right, left, bottom, top) that `r` touches from within the
    /// overlap with the tile across: it may be cut there, and that tile sees it whole unless
    /// it fills the overlap ([`uncut_by_any`]). An edge's opposite is its index `^ 1`.
    fn cuts(&self, r: &RectF, me: &Rect) -> [bool; 4] {
        let f = |v: i32| v as f32;
        let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        let row = |n: &Rect| cy >= f(n.top) && cy < f(n.bottom);
        let column = |n: &Rect| cx >= f(n.left) && cx < f(n.right);
        [
            r.right >= f(me.right) - EDGE
                && self.right.iter().any(|n| row(n) && r.left >= f(n.left)),
            r.left <= f(me.left) + EDGE
                && self.left.iter().any(|n| row(n) && r.right <= f(n.right)),
            r.bottom >= f(me.bottom) - EDGE
                && self.below.iter().any(|n| column(n) && r.top >= f(n.top)),
            r.top <= f(me.top) + EDGE
                && self
                    .above
                    .iter()
                    .any(|n| column(n) && r.bottom <= f(n.bottom)),
        ]
    }
}

/// A reading that touches an edge of its tile.
struct Cut {
    tile: usize,
    rect: RectF,
    edges: [bool; 4],
    letters: usize,
    /// How many words its line has in this tile.
    line: usize,
}

/// The readings to keep although they touch their tile's edge, by tile and place. A word as
/// wide or tall as the overlap touches the edge in both tiles, so each would leave it to the
/// other. One is kept if, across every edge it touches, another tile's reading that it covers
/// touches the opposite edge, and no word clear of the edges holds part of its place. Of
/// several, the one with the most letters, then the one with more of its line around it.
fn uncut_by_any(parts: &[(Tile, Recognised)], sources: &[Rect]) -> Vec<(usize, RectF)> {
    let mut cut = Vec::new();
    let mut clear = Vec::new();
    for (me, (tile, found)) in parts.iter().enumerate() {
        let touching = InnerEdges::for_tile(&tile.source, sources);
        let words = (found.lines.iter()).flat_map(|l| l.words.iter().map(|w| (w, l.words.len())));
        for (w, line) in words {
            let rect = place(&w.rect, tile);
            let edges = touching.cuts(&rect, &tile.source);
            if edges.contains(&true) {
                cut.push(Cut {
                    tile: me,
                    rect,
                    edges,
                    letters: w.text.chars().count(),
                    line,
                });
            } else {
                clear.push(rect);
            }
        }
    }
    let answered = |c: &Cut, edge: usize| {
        cut.iter().any(|o| {
            o.tile != c.tile
                && o.edges[edge ^ 1]
                && same_place(&o.rect, &c.rect)
                && covers(&c.rect, &o.rect)
        })
    };
    let mut keep: Vec<&Cut> = cut
        .iter()
        .filter(|c| (0..4).all(|edge| !c.edges[edge] || answered(c, edge)))
        .filter(|c| !clear.iter().any(|r| collides(r, &c.rect)))
        .collect();
    keep.sort_by_key(|c| std::cmp::Reverse((c.letters, c.line)));
    let mut out: Vec<(usize, RectF)> = Vec::new();
    for c in keep {
        if !out.iter().any(|(_, r)| same_place(r, &c.rect)) {
            out.push((c.tile, c.rect));
        }
    }
    out
}

/// How far apart two readings can place the same side of a word, in the picture's pixels.
const SLACK: f32 = 2.0 * EDGE;

/// True when `a` and `b` overlap by more than two words side by side can.
fn collides(a: &RectF, b: &RectF) -> bool {
    same_place(a, b)
        || (a.right.min(b.right) - a.left.max(b.left) > SLACK
            && a.bottom.min(b.bottom) - a.top.max(b.top) > SLACK)
}

/// True when `b` lies in `a`, give or take [`SLACK`].
fn covers(a: &RectF, b: &RectF) -> bool {
    a.left <= b.left + SLACK
        && a.top <= b.top + SLACK
        && a.right >= b.right - SLACK
        && a.bottom >= b.bottom - SLACK
}

/// `w`, found in `tile`, with its rectangle in the picture's pixels.
pub(crate) fn to_picture(mut w: Word, tile: &Tile) -> Word {
    w.rect = place(&w.rect, tile);
    w.height = w.height.map(|h| h / tile.scale);
    w
}

/// `r`, in `tile`'s own pixels, in the picture's.
fn place(r: &RectF, tile: &Tile) -> RectF {
    let (dx, dy) = (tile.source.left as f32, tile.source.top as f32);
    let s = tile.scale;
    RectF {
        left: dx + r.left / s,
        top: dy + r.top / s,
        right: dx + r.right / s,
        bottom: dy + r.bottom / s,
    }
}

/// True when `a` and `b` are one word seen twice.
fn same_word(a: &Word, b: &Word) -> bool {
    a.text == b.text && same_place(&a.rect, &b.rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, left: f32, top: f32, right: f32, bottom: f32) -> Word {
        Word {
            text: text.to_string(),
            height: None,
            rect: RectF {
                left,
                top,
                right,
                bottom,
            },
        }
    }

    fn lines(rows: impl IntoIterator<Item = Vec<Word>>) -> Recognised {
        Recognised {
            lines: rows.into_iter().map(|words| Line { words }).collect(),
        }
    }

    fn tile(left: i32, top: i32, right: i32, bottom: i32, scale: f32) -> Tile {
        Tile {
            source: Rect {
                left,
                top,
                right,
                bottom,
            },
            scale,
        }
    }

    #[test]
    fn a_single_tile_scales_only_when_needed() {
        for (w, h) in [(1920, 1080), (30, 12)] {
            let tiles = plan_tiles(Size { w, h }, 40, 10000, 64).unwrap();
            assert_eq!(tiles.len(), 1, "{w}x{h}");
            assert_eq!(
                tiles[0].source,
                tile(0, 0, w as i32, h as i32, 1.).source,
                "{w}x{h}"
            );
            if h < 40 {
                assert!(tiles[0].scale >= 40. / 12., "{w}x{h}: {}", tiles[0].scale);
            } else {
                assert_eq!(tiles[0].scale, 1., "{w}x{h}");
            }
        }
    }

    #[test]
    fn tile_planning_rejects_both_size_extremes() {
        for (w, h, error) in [
            (3, 50, OcrError::TooSmall),
            (100_000, 100_000, OcrError::TooLarge),
        ] {
            assert_eq!(
                plan_tiles(Size { w, h }, 40, 10000, 64),
                Err(error),
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn tall_picture_is_split_with_overlap() {
        let tiles = plan_tiles(Size { w: 1000, h: 25000 }, 40, 10000, 64).unwrap();
        assert_eq!(tiles.len(), 3);
        assert_eq!(tiles[0].source.top, 0);
        assert_eq!(tiles[2].source.bottom, 25000);
        for t in &tiles {
            assert_eq!((t.source.left, t.source.right), (0, 1000));
            assert!(t.source.height() <= 10000);
            assert_eq!(t.scale, 1.0);
        }
        for pair in tiles.windows(2) {
            assert_eq!(pair[0].source.bottom - pair[1].source.top, 64);
        }
        // Balanced spans: every piece is within 1 px of the same height.
        let heights: Vec<u32> = tiles.iter().map(|t| t.source.height()).collect();
        assert!(
            heights.iter().max().copied().unwrap() - heights.iter().min().copied().unwrap() <= 1
        );
    }

    #[test]
    fn wide_multitile_subdivides_into_balanced_2x2_grid() {
        let size = Size { w: 5120, h: 2160 };
        let base = plan_tiles(size, 40, 4064, 64).unwrap();
        assert_eq!(base.len(), 2);
        assert_eq!(base[0].source.width(), 2592);
        assert_eq!(base[1].source.width(), 2592);
        let grid = subdivide_for_parallelism(size, base, 4, 64, 300);
        assert_eq!(grid.len(), 4);
        for t in &grid {
            assert_eq!(t.source.width(), 2592);
            assert_eq!(t.source.height(), 1112);
        }
        assert_eq!(grid[0].source.bottom - grid[2].source.top, 64);
    }

    #[test]
    fn word_in_an_overlap_is_kept_once() {
        let top = tile(0, 0, 1000, 10000, 1.0);
        let bottom = tile(0, 9936, 1000, 19936, 1.0);
        // Both tiles see "Hello", which lies in the overlap. "Other" is a different word in
        // the same place, so it stays.
        let parts = vec![
            (
                top,
                lines([vec![
                    word("Hello", 10.0, 9950.0, 80.0, 9980.0),
                    word("there", 90.0, 9950.0, 150.0, 9980.0),
                ]]),
            ),
            (
                bottom,
                lines([vec![
                    word("Hello", 10.0, 14.0, 80.0, 44.0),
                    word("Other", 11.0, 15.0, 81.0, 45.0),
                ]]),
            ),
        ];
        let merged = merge_tiles(parts);
        assert_eq!(texts(&merged).concat(), ["Hello", "there", "Other"]);
    }

    /// A word as wide or as tall as the overlap reaches both edges of it, so each tile took
    /// its own reading for cut. Two tiles share 2528 to 2592, beside or below each other.
    #[test]
    fn a_word_that_fills_the_overlap_is_kept_once_and_fragments_stay_out() {
        for (first, second, want) in [
            ("Hello 2529 2591", "Hello 2529 2591", "Hello"),
            ("Hello 2531 2592", "Hello 2528 2589", "Hello"),
            (
                "Say 2400 2460,Hell 2529 2592",
                "Hello 2529 2592,you 2600 2650",
                "Say Hello you",
            ),
            ("Hello 2529 2592", "ello 2530 2592", "Hello"),
            // A fragment of a word the other tile has whole, however little they overlap.
            ("l 2588 2592", "lamp 2590 2626", "lamp"),
            ("taxi 2494 2530", "i 2528 2532", "taxi"),
            (
                "taxi 2494 2589,l 2588 2592",
                "axi 2528 2591,lamp 2590 2626",
                "taxi lamp",
            ),
            // One tile split the word: a part of it is there already.
            ("He 2529 2550,llo 2553 2592", "Hello 2529 2592", "He"),
            ("lanter 2529 2592", "lant 2529 2570,erns 2572 2620", "erns"),
            (
                "the 2500 2545,the 2550 2591",
                "he 2528 2545,the 2550 2591",
                "the the",
            ),
        ] {
            for down in [false, true] {
                let read = |row: &str, from: f32| {
                    let words = row.split(',').map(|w| {
                        let w: Vec<_> = w.split(' ').collect();
                        let at = |i: usize| w[i].parse::<f32>().unwrap() - from;
                        match down {
                            false => word(w[0], at(1), 10., at(2), 40.),
                            true => word(w[0], 10., at(1), 40., at(2)),
                        }
                    });
                    lines(match down {
                        false => vec![words.collect()],
                        true => words.map(|w| vec![w]).collect(),
                    })
                };
                let tiles = match down {
                    false => [tile(0, 0, 2592, 99, 1.), tile(2528, 0, 5120, 99, 1.)],
                    true => [tile(0, 0, 99, 2592, 1.), tile(0, 2528, 99, 5120, 1.)],
                };
                let parts = vec![(tiles[0], read(first, 0.)), (tiles[1], read(second, 2528.))];
                assert_eq!(
                    texts(&merge_tiles(parts)).concat().join(" "),
                    want,
                    "{down}"
                );
            }
        }
    }

    /// It stays in the line read with it, so the lines keep their order.
    #[test]
    fn a_word_that_fills_the_overlap_stays_among_its_neighbours() {
        let parts = vec![
            (
                tile(0, 0, 2592, 99, 1.),
                lines(vec![vec![word("Total", 2529., 50., 2591., 80.)]]),
            ),
            (
                tile(2528, 0, 5120, 99, 1.),
                lines(vec![
                    vec![word("Items", 200., 10., 260., 40.)],
                    vec![
                        word("Total", 1., 50., 63., 80.),
                        word("$500", 70., 50., 130., 80.),
                    ],
                ]),
            ),
        ];
        let want = vec![vec!["Items"], vec!["Total", "$500"]];
        assert_eq!(texts(&merge_tiles(parts)), want);
    }

    #[test]
    fn rects_are_mapped_back_to_the_picture() {
        #[track_caller]
        fn mapped(tile: Tile, word: Word) -> (f32, f32, f32, f32) {
            let merged = merge_tiles(vec![(tile, lines([vec![word]]))]);
            let r = merged.lines[0].words[0].rect;
            (r.left, r.top, r.right, r.bottom)
        }
        let offset = tile(0, 9936, 1000, 19936, 1.0);
        assert_eq!(
            mapped(offset, word("x", 5.0, 5.0, 15.0, 25.0)),
            (5.0, 9941.0, 15.0, 9961.0)
        );
        let scaled = tile(0, 0, 30, 12, 4.0);
        assert_eq!(
            mapped(scaled, word("x", 40.0, 8.0, 80.0, 40.0)),
            (10.0, 2.0, 20.0, 10.0)
        );
        let tile = tile(0, 0, 200, 100, 2.0);
        let mut w = word("tilted", 20.0, 40.0, 220.0, 100.0);
        assert_eq!(to_picture(w.clone(), &tile).height, None);
        w.height = Some(30.0);
        assert_eq!(to_picture(w, &tile).height, Some(15.0));
    }

    fn texts(r: &Recognised) -> Vec<Vec<&str>> {
        r.lines
            .iter()
            .map(|l| l.words.iter().map(|w| w.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn word_cut_at_a_vertical_border_appears_once_whole() {
        let left = tile(0, 0, 10000, 100, 1.0);
        let right = tile(9936, 0, 19936, 100, 1.0);
        // "lantern" runs from x 9950 to 10030: the left tile sees only "lant", up to its
        // edge; the right tile sees it whole, at 14 in its own pixels.
        let parts = vec![
            (
                left,
                lines([vec![word("lant", 9950.0, 10.0, 10000.0, 40.0)]]),
            ),
            (
                right,
                lines([vec![word("lantern", 14.0, 10.0, 94.0, 40.0)]]),
            ),
        ];
        let merged = merge_tiles(parts);
        assert_eq!(texts(&merged), [["lantern"]]);
        let r = merged.lines[0].words[0].rect;
        assert_eq!((r.left, r.right), (9950.0, 10030.0));
    }

    #[test]
    fn line_split_across_two_tiles_is_one_line_in_reading_order() {
        let left = tile(0, 0, 10000, 200, 1.0);
        let right = tile(9936, 0, 19936, 200, 1.0);
        let parts = vec![
            (
                left,
                lines([vec![
                    word("Seven", 9700.0, 10.0, 9790.0, 40.0),
                    word("blue", 9800.0, 10.0, 9870.0, 40.0),
                ]]),
            ),
            (
                right,
                lines([
                    // Given right to left, and a little lower: still the same line.
                    vec![
                        word("drift", 300.0, 14.0, 380.0, 44.0),
                        word("lanterns", 100.0, 12.0, 250.0, 42.0),
                    ],
                    // Another line further down stays apart.
                    vec![word("past", 100.0, 120.0, 170.0, 150.0)],
                ]),
            ),
        ];
        let merged = merge_tiles(parts);
        assert_eq!(
            texts(&merged),
            [vec!["Seven", "blue", "lanterns", "drift"], vec!["past"]]
        );
    }

    #[test]
    fn single_tile_drops_empty_lines_and_keeps_identity_rects() {
        let t = tile(0, 0, 100, 50, 1.0);
        let found = lines([
            Vec::new(),
            vec![word("hello", 5.0, 10.0, 45.0, 25.0)],
            Vec::new(),
        ]);
        let merged = merge_tiles(vec![(t, found)]);
        assert_eq!(texts(&merged), [["hello"]]);
        let r = merged.lines[0].words[0].rect;
        assert_eq!((r.left, r.top, r.right, r.bottom), (5.0, 10.0, 45.0, 25.0));
    }

    #[test]
    fn four_tile_grid_dedups_overlaps_and_joins_rows() {
        let tl = tile(0, 0, 1000, 1000, 1.0);
        let tr = tile(936, 0, 1936, 1000, 1.0);
        let bl = tile(0, 936, 1000, 1936, 1.0);
        let br = tile(936, 936, 1936, 1936, 1.0);
        let parts = vec![
            (
                tl,
                lines([
                    vec![
                        word("top-left", 10.0, 20.0, 90.0, 50.0),
                        word("mid", 950.0, 20.0, 990.0, 50.0),
                    ],
                    vec![word("corner", 950.0, 950.0, 990.0, 980.0)],
                ]),
            ),
            (
                tr,
                lines([
                    vec![
                        word("mid", 14.0, 20.0, 54.0, 50.0),
                        word("top-right", 100.0, 20.0, 200.0, 50.0),
                    ],
                    vec![word("corner", 14.0, 950.0, 54.0, 980.0)],
                ]),
            ),
            (
                bl,
                lines([
                    vec![word("corner", 950.0, 14.0, 990.0, 44.0)],
                    vec![word("bot-left", 10.0, 200.0, 90.0, 230.0)],
                ]),
            ),
            (
                br,
                lines([
                    vec![word("corner", 14.0, 14.0, 54.0, 44.0)],
                    vec![word("bot-right", 100.0, 200.0, 200.0, 230.0)],
                ]),
            ),
        ];
        let merged = merge_tiles(parts);
        assert_eq!(
            texts(&merged),
            [
                vec!["top-left", "mid", "top-right"],
                vec!["corner"],
                vec!["bot-left", "bot-right"],
            ]
        );
    }
}
