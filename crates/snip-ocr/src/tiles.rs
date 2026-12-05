//! Cutting a picture into pieces the recogniser takes, and putting the words back together.

use snip_geometry::{Rect, RectF, Size};
use snip_text::{Line, Recognised, Word};

use crate::OcrError;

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
pub fn plan_tiles(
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
/// overlapping by `overlap`. `None` when the pieces would be more than [`MOST_TILES`] or
/// the overlap leaves no room to advance.
fn spans(len: u32, limit: u32, overlap: u32) -> Option<Vec<(i32, i32)>> {
    let len = i32::try_from(len).ok()?;
    let limit = i32::try_from(limit).ok()?;
    if len <= limit {
        return Some(vec![(0, len)]);
    }
    let step = limit - i32::try_from(overlap).ok()?;
    if step <= 0 {
        return None;
    }
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        let end = (start + limit).min(len);
        out.push((start, end));
        if end == len {
            return Some(out);
        }
        if out.len() > MOST_TILES {
            return None;
        }
        start += step;
    }
}

/// How close to a tile's edge, in the picture's pixels, a word counts as touching it.
const EDGE: f32 = 2.0;

/// The words of all tiles, moved to the picture's pixels, in the tiles' order.
///
/// Where tiles overlap, each word is kept once:
/// - a word that lies in the overlap and touches the tile's edge there is dropped, as the
///   neighbouring tile sees it whole
/// - a word that an earlier tile already gave (the same text, the rectangles overlapping
///   by more than half of the smaller one) is dropped
///
/// A line that continues in the tile beside it (their heights overlapping by more than
/// half of the smaller one) becomes one line, its words left to right. Lines left without
/// words are dropped.
pub fn merge_tiles(parts: Vec<(Tile, Recognised)>) -> Recognised {
    let sources: Vec<Rect> = parts.iter().map(|(t, _)| t.source).collect();
    let mut lines: Vec<Joined> = Vec::new();
    let mut kept: Vec<Word> = Vec::new();
    for (me, (tile, found)) in parts.into_iter().enumerate() {
        let mut fresh = Vec::new();
        for line in found.lines {
            let words: Vec<Word> = line
                .words
                .into_iter()
                .map(|w| to_picture(w, &tile))
                .filter(|w| !cut_at_inner_edge(w, &tile.source, &sources))
                .filter(|w| !kept.iter().any(|k| same_word(k, w)))
                .collect();
            if !words.is_empty() {
                fresh.push(words);
            }
        }
        // Words of the same tile are never duplicates of each other.
        kept.extend(fresh.iter().flatten().cloned());
        for words in fresh {
            join_or_add(&mut lines, words, me, &sources);
        }
    }
    Recognised {
        lines: lines.into_iter().map(|j| Line { words: j.words }).collect(),
    }
}

/// A line of the result, with the tiles its words came from.
struct Joined {
    words: Vec<Word>,
    tiles: Vec<usize>,
}

/// Adds the line `words` from tile `me`, joined to a line of the tile beside it when they
/// are one line.
fn join_or_add(lines: &mut Vec<Joined>, words: Vec<Word>, me: usize, sources: &[Rect]) {
    let (top, bottom) = span(&words);
    let beside = |t: &usize| matches!((sources.get(*t), sources.get(me)), (Some(a), Some(b)) if side_by_side(a, b));
    let target = lines.iter_mut().find(|l| {
        let (t, b) = span(&l.words);
        !l.tiles.contains(&me)
            && l.tiles.iter().any(beside)
            && bottom.min(b) - top.max(t) > (bottom - top).min(b - t) / 2.0
    });
    match target {
        Some(l) => {
            for w in words {
                if !l.words.iter().any(|k| same_word(k, &w)) {
                    l.words.push(w);
                }
            }
            l.words.sort_by(|a, b| a.rect.left.total_cmp(&b.rect.left));
            l.tiles.push(me);
        }
        None => lines.push(Joined {
            words,
            tiles: vec![me],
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

/// True when `w`, found in the tile `me`, lies in the overlap with a neighbouring tile and
/// touches `me`'s edge there: it may be cut, and the neighbour sees it whole.
fn cut_at_inner_edge(w: &Word, me: &Rect, sources: &[Rect]) -> bool {
    let r = &w.rect;
    let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
    let f = |v: i32| v as f32;
    sources.iter().filter(|n| *n != me).any(|n| {
        let in_rows = cy >= f(n.top) && cy < f(n.bottom);
        let in_columns = cx >= f(n.left) && cx < f(n.right);
        // The neighbour on the right, left, below and above.
        let right = n.left > me.left && n.left < me.right && n.right > me.right;
        let left = n.right < me.right && n.right > me.left && n.left < me.left;
        let below = n.top > me.top && n.top < me.bottom && n.bottom > me.bottom;
        let above = n.bottom < me.bottom && n.bottom > me.top && n.top < me.top;
        (in_rows && right && r.right >= f(me.right) - EDGE && r.left >= f(n.left))
            || (in_rows && left && r.left <= f(me.left) + EDGE && r.right <= f(n.right))
            || (in_columns && below && r.bottom >= f(me.bottom) - EDGE && r.top >= f(n.top))
            || (in_columns && above && r.top <= f(me.top) + EDGE && r.bottom <= f(n.bottom))
    })
}

/// `w`, found in `tile`, with its rectangle in the picture's pixels.
pub(crate) fn to_picture(mut w: Word, tile: &Tile) -> Word {
    let (dx, dy) = (tile.source.left as f32, tile.source.top as f32);
    let s = tile.scale;
    w.rect = RectF {
        left: dx + w.rect.left / s,
        top: dy + w.rect.top / s,
        right: dx + w.rect.right / s,
        bottom: dy + w.rect.bottom / s,
    };
    w
}

/// True when `a` and `b` are one word seen twice.
fn same_word(a: &Word, b: &Word) -> bool {
    if a.text != b.text {
        return false;
    }
    let w = a.rect.right.min(b.rect.right) - a.rect.left.max(b.rect.left);
    let h = a.rect.bottom.min(b.rect.bottom) - a.rect.top.max(b.rect.top);
    if w <= 0.0 || h <= 0.0 {
        return false;
    }
    let area = |r: &RectF| (r.right - r.left) * (r.bottom - r.top);
    w * h > area(&a.rect).min(area(&b.rect)) / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, left: f32, top: f32, right: f32, bottom: f32) -> Word {
        Word {
            text: text.to_string(),
            rect: RectF {
                left,
                top,
                right,
                bottom,
            },
        }
    }

    fn one_line(words: Vec<Word>) -> Recognised {
        Recognised {
            lines: vec![Line { words }],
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
    fn normal_picture_is_one_tile() {
        let tiles = plan_tiles(Size { w: 1920, h: 1080 }, 40, 10000, 64).unwrap();
        assert_eq!(tiles, vec![tile(0, 0, 1920, 1080, 1.0)]);
    }

    #[test]
    fn tiny_picture_is_scaled_up() {
        let tiles = plan_tiles(Size { w: 30, h: 12 }, 40, 10000, 64).unwrap();
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].source, tile(0, 0, 30, 12, 1.0).source);
        assert!(tiles[0].scale >= 40.0 / 12.0, "{}", tiles[0].scale);
    }

    #[test]
    fn too_small_is_an_error() {
        assert_eq!(
            plan_tiles(Size { w: 3, h: 50 }, 40, 10000, 64),
            Err(OcrError::TooSmall)
        );
    }

    #[test]
    fn too_many_tiles_is_an_error() {
        let huge = Size {
            w: 100_000,
            h: 100_000,
        };
        assert_eq!(plan_tiles(huge, 40, 10000, 64), Err(OcrError::TooLarge));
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
                one_line(vec![
                    word("Hello", 10.0, 9950.0, 80.0, 9980.0),
                    word("there", 90.0, 9950.0, 150.0, 9980.0),
                ]),
            ),
            (
                bottom,
                one_line(vec![
                    word("Hello", 10.0, 14.0, 80.0, 44.0),
                    word("Other", 11.0, 15.0, 81.0, 45.0),
                ]),
            ),
        ];
        let merged = merge_tiles(parts);
        let texts: Vec<&str> = merged
            .lines
            .iter()
            .flat_map(|l| l.words.iter().map(|w| w.text.as_str()))
            .collect();
        assert_eq!(texts, ["Hello", "there", "Other"]);
    }

    #[test]
    fn rects_are_mapped_back_to_the_picture() {
        let t = tile(0, 9936, 1000, 19936, 1.0);
        let merged = merge_tiles(vec![(t, one_line(vec![word("x", 5.0, 5.0, 15.0, 25.0)]))]);
        let r = merged.lines[0].words[0].rect;
        assert_eq!(
            (r.left, r.top, r.right, r.bottom),
            (5.0, 9941.0, 15.0, 9961.0)
        );
    }

    #[test]
    fn scaled_rects_are_mapped_back() {
        let t = tile(0, 0, 30, 12, 4.0);
        let merged = merge_tiles(vec![(t, one_line(vec![word("x", 40.0, 8.0, 80.0, 40.0)]))]);
        let r = merged.lines[0].words[0].rect;
        assert_eq!((r.left, r.top, r.right, r.bottom), (10.0, 2.0, 20.0, 10.0));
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
                one_line(vec![word("lant", 9950.0, 10.0, 10000.0, 40.0)]),
            ),
            (
                right,
                one_line(vec![word("lantern", 14.0, 10.0, 94.0, 40.0)]),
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
                one_line(vec![
                    word("Seven", 9700.0, 10.0, 9790.0, 40.0),
                    word("blue", 9800.0, 10.0, 9870.0, 40.0),
                ]),
            ),
            (
                right,
                Recognised {
                    lines: vec![
                        // Given right to left, and a little lower: still the same line.
                        Line {
                            words: vec![
                                word("drift", 300.0, 14.0, 380.0, 44.0),
                                word("lanterns", 100.0, 12.0, 250.0, 42.0),
                            ],
                        },
                        // Another line further down stays apart.
                        Line {
                            words: vec![word("past", 100.0, 120.0, 170.0, 150.0)],
                        },
                    ],
                },
            ),
        ];
        let merged = merge_tiles(parts);
        assert_eq!(
            texts(&merged),
            [vec!["Seven", "blue", "lanterns", "drift"], vec!["past"]]
        );
    }
}
