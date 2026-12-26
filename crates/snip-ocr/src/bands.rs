//! Horizontal bands of a large picture, which several threads recognise at once, and their
//! words put back together in reading order.

use snip_geometry::{Rect, RectF, Size};
use snip_text::{Line, Recognised};

use crate::tiles::{Tile, to_picture};

/// The fewest pixels a picture has before it is cut into bands. Measured on dense text
/// (`bands::band_threshold` in `tests/all/recognise.rs`, 2026-11-26, provisional): 1280×720
/// took 76 ms whole and 49 ms in 2 bands, 1600×900 127 ms and 55 ms in 4; below this the
/// gain is a few milliseconds and not worth the borders.
const BAND_PIXELS: u64 = 600_000;

/// The shortest band, in pixels, so a band holds several lines of text.
const SHORTEST_BAND: u32 = 300;

/// The most bands one picture is cut into.
const MOST_BANDS: usize = 4;

/// How far past the middle of an overlap each band keeps words, in pixels, so a word that
/// the two bands place a pixel apart is not lost. A word both keep is matched by place.
const SLACK: f32 = 4.0;

/// How many horizontal bands a picture of `size` is cut into when `parallelism` threads
/// can run at once: one below [`BAND_PIXELS`], else half of `parallelism` (the other half
/// stays free for QR reading and the rest of the app), at most [`MOST_BANDS`], and no more
/// than leaves each band [`SHORTEST_BAND`] pixels tall.
pub(crate) fn band_count(size: Size, parallelism: usize) -> usize {
    if u64::from(size.w) * u64::from(size.h) < BAND_PIXELS {
        return 1;
    }
    let tall_enough = (size.h / SHORTEST_BAND) as usize;
    (parallelism / 2).min(MOST_BANDS).min(tall_enough).max(1)
}

/// `count` horizontal bands that cover a picture of `size`, top to bottom, each the
/// picture's full width, neighbours overlapping by `overlap` pixels, all of one height
/// except perhaps the last, which ends at the picture's bottom. One tile of the whole
/// picture when `count` is under 2 or a band would be under twice `overlap`.
pub(crate) fn plan_bands(size: Size, count: usize, overlap: u32) -> Vec<Tile> {
    let rows = |top: u32, bottom: u32| Tile {
        source: Rect {
            left: 0,
            top: i32::try_from(top).unwrap_or(i32::MAX),
            right: i32::try_from(size.w).unwrap_or(i32::MAX),
            bottom: i32::try_from(bottom).unwrap_or(i32::MAX),
        },
        scale: 1.0,
    };
    let n = u32::try_from(count).unwrap_or(1);
    if n < 2 {
        return vec![rows(0, size.h)];
    }
    let height = (u64::from(size.h) + u64::from(n - 1) * u64::from(overlap)).div_ceil(u64::from(n));
    let Ok(height) = u32::try_from(height) else {
        return vec![rows(0, size.h)];
    };
    if height < 2 * overlap || height >= size.h {
        return vec![rows(0, size.h)];
    }
    let step = height - overlap;
    (0..n)
        .map(|k| {
            let top = k * step;
            let bottom = if k + 1 == n {
                size.h
            } else {
                (top + height).min(size.h)
            };
            rows(top, bottom)
        })
        .collect()
}

/// The words of all bands, from [`plan_bands`] in its order, moved to the picture's pixels.
///
/// Where two bands overlap, the upper keeps the lines whose centre lies above the middle of
/// the overlap and the lower those below it, each [`SLACK`] pixels past it. Whole lines, as
/// the words of one line have centres a few pixels apart (capitals, descenders), and a line
/// on the middle would otherwise be split between the bands. A line cut at a band's edge
/// lies more than half the overlap from the middle, so the other band has it whole. A word
/// both keep is dropped from the lower band when it covers more than half of the upper
/// band's word, whatever each read it as.
///
/// The recogniser gives each band's lines column by column. Its runs of lines (each below
/// the last and beside it) that reach a border carry on in the run that starts just below
/// it in the next band, so a column stays together; anything else in a band follows what
/// came before it in that band.
pub(crate) fn merge_bands(parts: Vec<(Tile, Recognised)>) -> Recognised {
    let sources: Vec<Rect> = parts.iter().map(|(t, _)| t.source).collect();
    let middle = |upper: usize| match (sources.get(upper), sources.get(upper + 1)) {
        (Some(a), Some(b)) => Some((a.bottom + b.top) as f32 / 2.0),
        _ => None,
    };
    let mut order = Order::default();
    let mut above = Vec::new();
    let mut bottom = f32::NEG_INFINITY;
    for (k, (tile, found)) in parts.into_iter().enumerate() {
        let from = k
            .checked_sub(1)
            .and_then(middle)
            .map_or(f32::MIN, |m| m - SLACK);
        let to = middle(k).map_or(f32::MAX, |m| m + SLACK);
        let lines: Vec<Line> = found
            .lines
            .into_iter()
            .filter(|l| !l.words.is_empty())
            .map(|line| Line {
                words: line
                    .words
                    .into_iter()
                    .map(|w| to_picture(w, &tile))
                    .collect(),
            })
            .filter(|l| (from..to).contains(&centre_y(&extent(l))))
            .map(|line| Line {
                words: line
                    .words
                    .into_iter()
                    .filter(|w| {
                        w.rect.top >= bottom || !above.iter().any(|a| same_place(a, &w.rect))
                    })
                    .collect(),
            })
            .filter(|l| !l.words.is_empty())
            .collect();
        // The next band may keep again only what lies in its overlap with this one.
        // Use the actual word bottoms, since a tall word can extend past the tile.
        if let Some(next) = sources.get(k + 1) {
            above.clear();
            bottom = f32::NEG_INFINITY;
            for w in lines.iter().flat_map(|l| &l.words) {
                if w.rect.bottom > next.top as f32 {
                    above.push(w.rect);
                    bottom = bottom.max(w.rect.bottom);
                }
            }
        }
        order.add_band(k, runs(lines));
    }
    Recognised {
        lines: order.into_lines(),
    }
}

/// The runs of all bands so far, in reading order.
#[derive(Default)]
struct Order {
    /// Each run with its band, by number.
    runs: Vec<(usize, Vec<Line>)>,
    /// Run numbers in reading order.
    sequence: Vec<usize>,
    /// The runs already carried on in the next band.
    carried: Vec<bool>,
}

impl Order {
    /// Places the runs of band `k`, in the recogniser's order.
    fn add_band(&mut self, k: usize, runs: Vec<Vec<Line>>) {
        let mut last: Option<usize> = None;
        for run in runs {
            let id = self.runs.len();
            let continues = k
                .checked_sub(1)
                .and_then(|upper| self.continued_run(upper, &run));
            let at = match continues.or(last) {
                Some(before) => self.position(before) + 1,
                None => self.sequence.len(),
            };
            if let Some(p) = continues
                && let Some(c) = self.carried.get_mut(p)
            {
                *c = true;
            }
            self.sequence.insert(at, id);
            self.runs.push((k, run));
            self.carried.push(false);
            last = Some(id);
        }
    }

    /// The run of band `upper`, of two lines or more and not yet carried on, whose last
    /// line `run`'s first line follows.
    fn continued_run(&self, upper: usize, run: &[Line]) -> Option<usize> {
        let first = extent(run.first()?);
        self.runs
            .iter()
            .enumerate()
            .position(|(id, (band, lines))| {
                *band == upper
                    && lines.len() >= 2
                    && !self.carried.get(id).copied().unwrap_or(true)
                    && lines.last().is_some_and(|l| follows(&extent(l), &first))
            })
    }

    /// Where run `id` stands in the sequence.
    fn position(&self, id: usize) -> usize {
        self.sequence
            .iter()
            .position(|&s| s == id)
            .unwrap_or(self.sequence.len())
    }

    /// All lines, in reading order.
    fn into_lines(self) -> Vec<Line> {
        let mut runs: Vec<Option<Vec<Line>>> =
            self.runs.into_iter().map(|(_, r)| Some(r)).collect();
        self.sequence
            .iter()
            .filter_map(|&id| runs.get_mut(id).and_then(Option::take))
            .flatten()
            .collect()
    }
}

/// `lines`, in the recogniser's order, cut into runs: each line of a run lies just below
/// the one before it and beside it.
fn runs(lines: Vec<Line>) -> Vec<Vec<Line>> {
    let mut out: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        let next = extent(&line);
        match out.last_mut() {
            Some(run) if run.last().is_some_and(|l| follows(&extent(l), &next)) => {
                run.push(line);
            }
            _ => out.push(vec![line]),
        }
    }
    out
}

/// True when the line `b` reads on from the line `a` in one column: lower, sharing some of
/// its width, and no more than two line heights below it.
fn follows(a: &RectF, b: &RectF) -> bool {
    let h = (a.bottom - a.top).max(b.bottom - b.top);
    a.left < b.right && b.left < a.right && centre_y(b) > centre_y(a) && b.top - a.bottom <= 2.0 * h
}

/// The rectangle around a line's words.
fn extent(line: &Line) -> RectF {
    line.words.iter().fold(
        RectF {
            left: f32::MAX,
            top: f32::MAX,
            right: f32::MIN,
            bottom: f32::MIN,
        },
        |r, w| RectF {
            left: r.left.min(w.rect.left),
            top: r.top.min(w.rect.top),
            right: r.right.max(w.rect.right),
            bottom: r.bottom.max(w.rect.bottom),
        },
    )
}

/// The middle of `r` from top to bottom.
fn centre_y(r: &RectF) -> f32 {
    (r.top + r.bottom) / 2.0
}

/// True when `a` and `b` overlap by more than half of the smaller.
fn same_place(a: &RectF, b: &RectF) -> bool {
    let w = a.right.min(b.right) - a.left.max(b.left);
    let h = a.bottom.min(b.bottom) - a.top.max(b.top);
    let area = |r: &RectF| (r.right - r.left) * (r.bottom - r.top);
    w > 0.0 && h > 0.0 && w * h > area(a).min(area(b)) / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_text::Word;

    /// A line of one word, 80 × 20, its top-left at `left`, `top` in its band's pixels.
    fn line(text: &str, left: f32, top: f32) -> Line {
        Line {
            words: vec![Word {
                text: text.to_string(),
                height: None,
                rect: RectF {
                    left,
                    top,
                    right: left + 80.0,
                    bottom: top + 20.0,
                },
            }],
        }
    }

    fn found(lines: Vec<Line>) -> Recognised {
        Recognised { lines }
    }

    fn texts(r: &Recognised) -> Vec<&str> {
        r.lines
            .iter()
            .flat_map(|l| l.words.iter().map(|w| w.text.as_str()))
            .collect()
    }

    fn rows(tiles: &[Tile]) -> Vec<(i32, i32)> {
        tiles
            .iter()
            .map(|t| (t.source.top, t.source.bottom))
            .collect()
    }

    #[test]
    fn a_4k_picture_is_four_overlapping_bands() {
        let size = Size { w: 3840, h: 2160 };
        assert_eq!(band_count(size, 16), 4);
        let bands = plan_bands(size, 4, 64);
        assert_eq!(
            rows(&bands),
            [(0, 588), (524, 1112), (1048, 1636), (1572, 2160)]
        );
        for t in &bands {
            assert_eq!((t.source.left, t.source.right, t.scale), (0, 3840, 1.0));
        }
    }

    #[test]
    fn band_count_follows_the_threads_and_the_height() {
        let size = Size { w: 3840, h: 2160 };
        assert_eq!(band_count(size, 8), 4);
        assert_eq!(band_count(size, 4), 2);
        assert_eq!(band_count(size, 2), 1);
        assert_eq!(band_count(size, 1), 1);
        // 720 px tall: two bands of at least 300 px, however many threads.
        assert_eq!(band_count(Size { w: 1280, h: 720 }, 16), 2);
        // Wide but short: one band.
        assert_eq!(band_count(Size { w: 6000, h: 500 }, 16), 1);
    }

    #[test]
    fn a_small_picture_stays_one_tile() {
        let size = Size { w: 1000, h: 500 };
        assert_eq!(band_count(size, 16), 1);
        assert_eq!(rows(&plan_bands(size, 1, 64)), [(0, 500)]);
        // A count the height cannot take is one tile too.
        assert_eq!(
            rows(&plan_bands(Size { w: 100, h: 100 }, 4, 64)),
            [(0, 100)]
        );
    }

    #[test]
    fn words_on_a_band_border_are_kept_once() {
        // Bands 0..532 and 468..1000; the middle of the overlap is 500.
        let bands = plan_bands(Size { w: 1000, h: 1000 }, 2, 64);
        assert_eq!(rows(&bands), [(0, 532), (468, 1000)]);
        let parts = vec![
            (
                bands[0],
                found(vec![
                    line("first", 10.0, 100.0),
                    // On the middle of the overlap: whole in both bands, kept by both,
                    // read differently by each.
                    line("Settings", 10.0, 490.0),
                    // On the middle too, its words' centres either side of it.
                    two_words(486.0),
                    // Cut at the upper band's bottom edge.
                    line("Sev", 10.0, 512.0),
                ]),
            ),
            (
                bands[1],
                found(vec![
                    // Cut at the lower band's top edge.
                    line("irst", 10.0, 0.0),
                    line("Sett'ngs", 11.0, 23.0),
                    two_words(18.0),
                    line("Seven", 10.0, 44.0),
                ]),
            ),
        ];
        let merged = merge_bands(parts);
        assert_eq!(
            texts(&merged),
            ["first", "Settings", "drift", "past", "Seven"]
        );
        assert_eq!(merged.lines.len(), 4, "one line stays one line");
        let r = merged.lines[3].words[0].rect;
        assert_eq!((r.top, r.bottom), (512.0, 532.0));
    }

    /// "drift past" at x 300 with its top at `top`; "past" sits 10 px lower than "drift".
    fn two_words(top: f32) -> Line {
        let word = |text: &str, left: f32, top: f32| Word {
            text: text.to_string(),
            height: None,
            rect: RectF {
                left,
                top,
                right: left + 60.0,
                bottom: top + 18.0,
            },
        };
        Line {
            words: vec![word("drift", 300.0, top), word("past", 370.0, top + 10.0)],
        }
    }

    #[test]
    fn border_comparisons_follow_word_bounds_and_reset_at_each_band() {
        let bands = plan_bands(Size { w: 1000, h: 1372 }, 3, 64);
        assert_eq!(rows(&bands), [(0, 500), (436, 936), (872, 1372)]);
        let mut tall = line("tall", 10.0, 390.0);
        tall.words[0].rect.bottom = 540.0;
        let parts = vec![
            (bands[0], found(vec![tall, line("short", 100.0, 450.0)])),
            (
                bands[1],
                found(vec![
                    line("duplicate", 10.0, 74.0),
                    line("touching", 10.0, 104.0),
                    line("next", 10.0, 458.0),
                ]),
            ),
            (
                bands[2],
                found(vec![line("duplicate", 10.0, 22.0), line("end", 10.0, 50.0)]),
            ),
        ];
        assert_eq!(
            texts(&merge_bands(parts)),
            ["tall", "short", "touching", "next", "end"]
        );
    }

    #[test]
    fn columns_carry_on_across_a_border() {
        let bands = plan_bands(Size { w: 1000, h: 1000 }, 2, 64);
        // Two columns; the recogniser gives each band's lines column by column.
        let parts = vec![
            (
                bands[0],
                found(vec![
                    line("a1", 10.0, 440.0),
                    line("a2", 10.0, 470.0),
                    line("b1", 500.0, 440.0),
                    line("b2", 500.0, 470.0),
                ]),
            ),
            (
                bands[1],
                found(vec![
                    line("a3", 10.0, 42.0),
                    line("a4", 10.0, 72.0),
                    line("b3", 500.0, 42.0),
                    line("b4", 500.0, 72.0),
                    // Across both columns, below them.
                    line("footer", 10.0, 300.0),
                ]),
            ),
        ];
        assert_eq!(
            texts(&merge_bands(parts)),
            ["a1", "a2", "a3", "a4", "b1", "b2", "b3", "b4", "footer"]
        );
    }

    #[test]
    fn rows_read_across_stay_in_band_order() {
        let bands = plan_bands(Size { w: 1000, h: 1000 }, 2, 64);
        // A table read row by row: each cell is a run of one line.
        let parts = vec![
            (
                bands[0],
                found(vec![
                    line("name1", 10.0, 440.0),
                    line("value1", 500.0, 440.0),
                ]),
            ),
            (
                bands[1],
                found(vec![line("name2", 10.0, 42.0), line("value2", 500.0, 42.0)]),
            ),
        ];
        assert_eq!(
            texts(&merge_bands(parts)),
            ["name1", "value1", "name2", "value2"]
        );
    }
}
