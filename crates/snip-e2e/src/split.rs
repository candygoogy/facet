//! The analysis behind `cargo xtask smooth --split` (backlog row 6): pure functions over
//! lines of composited frames and the means of a few strips.
//!
//! **Split check.** The overlay's dim is the compositor's bands, committed right after the
//! marks layer presents the selection's outline; a commit and a present can land in
//! different compositor frames. On a line of pixels across a moving edge of the selection
//! ([`read_line`]) each pixel is told from the test pattern under it ([`classify`]): dimmed,
//! lit (the pattern, also under the outline's dark edge or the cutout shadow), or the white
//! outline. As designed the dim ends exactly where the outline's white line begins (the
//! line lies inside the hole, its dark edge one halo wide on both sides): on a row through a
//! dash, the last dimmed pixel is the outer dark edge just before the white; through a gap
//! of the dashes, the first lit pixel is the inner dark edge over the pattern, where the
//! white would begin. [`edge_gap`] puts the rows across one edge together: the dim's edge
//! minus the outline's, inward. 0 as designed; more: the dim covers part of the inside
//! (the bands behind the outline, or ahead of it on a shrinking edge); less: the pattern
//! shows undimmed outside the outline. A band edge within the outline's white line shows
//! only on rows through a gap; one within the outer dark edge (one halo) does not show.
//!
//! **Entrance check.** The capture bar slides and fades in over the dim, which the
//! compositor fades in by itself; the bar's acrylic is painted at full dim from its first
//! frame. [`entrance`] reads, frame by frame, the bar's region and a reference beside it
//! (the same rows, outside the bar's shadow), each as a share of the pattern there.

/// What one pixel of a line shows, against the pattern pixel under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Px {
    /// The pattern dimmed (also under the outline's dark edge or the cutout shadow).
    Dim,
    /// The pattern undimmed, or under the outline's dark edge or the cutout shadow alone.
    Lit,
    /// The outline's white line.
    White,
    /// Cannot tell: the pattern itself is near white there.
    Unknown,
}

/// Every channel at least this high: the white outline.
const WHITE: u8 = 0xE0;
/// A pattern pixel with every channel at least this high could be taken for the outline.
const PATTERN_WHITE: u8 = 0xD0;
/// Lit above this share of the pattern on the line's channel, dimmed below. The dim leaves
/// at most 0.54 of the pattern (the dark theme's 48 % at the vignette's centre, with its
/// colour's few levels; less towards the edges, and in the light theme); the outline's
/// dark edge (35 % black) or the cutout shadow at its darkest (36 % of the dim's colour)
/// over the undimmed pattern leave at least 0.65 of it.
const LIT_RATIO: f32 = 0.6;

/// What `actual` shows over the pattern's `expected` pixel, judged on `channel` (BGRA index:
/// 1, green, which follows y and is constant along a row; 0, blue, along a column). Lines
/// are chosen where the pattern's channel is bright (180 to 240), so the ratio is sharp.
pub(crate) fn classify(actual: [u8; 4], expected: [u8; 4], channel: usize) -> Px {
    if actual[..3].iter().all(|&c| c >= WHITE) {
        return if expected[..3].iter().all(|&c| c >= PATTERN_WHITE) {
            Px::Unknown
        } else {
            Px::White
        };
    }
    let r = f32::from(actual[channel]) / f32::from(expected[channel].max(1));
    if r >= LIT_RATIO { Px::Lit } else { Px::Dim }
}

/// One edge of the hole as a line crosses it, in pixels from the line's outer end (the end
/// outside the hole: the start for the near edge, the end for the far one).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgeRead {
    /// Where the outline's white line begins: its first pixel from outside. `None` on a
    /// row through a gap of its dashes.
    pub outline: Option<u32>,
    /// Where the dim ends: the pixel after the last dimmed one before the first lit one.
    /// `None` without a lit pixel, or without a dimmed one before it.
    pub dim: Option<u32>,
}

/// Reads one edge on `seg`, ordered from outside the hole inwards.
fn read_edge(seg: &[Px]) -> EdgeRead {
    let dim = seg.iter().position(|p| *p == Px::Lit).and_then(|first| {
        seg[..first]
            .iter()
            .rposition(|p| *p == Px::Dim)
            .map(|i| i as u32 + 1)
    });
    // The white run nearest the hole: inside it there is only the pattern.
    let outline = seg.iter().rposition(|p| *p == Px::White).map(|end| {
        let start = seg[..end]
            .iter()
            .rposition(|p| *p != Px::White)
            .map_or(0, |i| i + 1);
        start as u32
    });
    EdgeRead { outline, dim }
}

/// Reads both edges of the hole a line crosses: `actual` pixels over the pattern's
/// `expected` (the same length), judged on `channel` ([`classify`]). The near edge is read
/// from the line's start to `inside`, a pixel known to lie inside the hole, the far edge
/// from the line's end back to it; without `inside`, the middle of the longest run of
/// pixels that are not dimmed (which a split wider than the hole's inside can mislead).
/// Each in pixels from its own outer end ([`EdgeRead`]).
pub(crate) fn read_line(
    actual: &[[u8; 4]],
    expected: &[[u8; 4]],
    channel: usize,
    inside: Option<usize>,
) -> [EdgeRead; 2] {
    let px: Vec<Px> = actual
        .iter()
        .zip(expected)
        .map(|(a, e)| classify(*a, *e, channel))
        .collect();
    if let Some(mid) = inside.filter(|&i| i < px.len()) {
        return split_at(&px, mid);
    }
    let (mut best, mut run_start) = ((0usize, 0usize), None);
    for (i, p) in px.iter().chain([&Px::Dim]).enumerate() {
        match (*p == Px::Dim, run_start) {
            (false, None) => run_start = Some(i),
            (true, Some(s)) => {
                if i - s > best.1 - best.0 {
                    best = (s, i);
                }
                run_start = None;
            }
            _ => {}
        }
    }
    if best.1 == best.0 {
        return [EdgeRead::default(); 2];
    }
    split_at(&px, (best.0 + best.1) / 2)
}

/// Both edges, read either side of `mid`.
fn split_at(px: &[Px], mid: usize) -> [EdgeRead; 2] {
    let mut far: Vec<Px> = px[mid..].to_vec();
    far.reverse();
    [read_edge(&px[..mid]), read_edge(&far)]
}

/// How far the dim's edge lies inward of the outline's on one edge in one frame, from the
/// reads of several rows across it (spaced to meet both dashes and gaps): the outline from
/// the rows through a dash (they must agree within a pixel), the dim's edge from each row;
/// the gap of largest size, + where the dim reaches inside the outline, - where the pattern
/// shows undimmed outside it. `None` when no row shows the outline, or none the dim's edge.
pub fn edge_gap(reads: &[EdgeRead]) -> Option<i32> {
    let mut outlines: Vec<u32> = reads.iter().filter_map(|r| r.outline).collect();
    outlines.sort_unstable();
    let (lo, hi) = (*outlines.first()?, *outlines.last()?);
    if hi - lo > 1 {
        return None;
    }
    let outline = outlines[outlines.len() / 2] as i32;
    reads
        .iter()
        .filter_map(|r| r.dim)
        .map(|d| d as i32 - outline)
        .max_by_key(|g| (g.abs(), *g))
}

/// What the split check found over some frames.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    /// Frames whose edge could be read.
    pub read: u32,
    /// Frames that could not.
    pub unread: u32,
    /// Read frames with the dim's edge apart from the outline's.
    pub split: u32,
    /// The largest gap ([`edge_gap`]), if any frame was read.
    pub worst: Option<i32>,
}

impl Tally {
    /// Counts one frame's gap ([`edge_gap`]).
    pub fn add(&mut self, gap: Option<i32>) {
        let Some(g) = gap else {
            self.unread += 1;
            return;
        };
        self.read += 1;
        if g != 0 {
            self.split += 1;
        }
        if self.worst.is_none_or(|w| (g.abs(), g) > (w.abs(), w)) {
            self.worst = Some(g);
        }
    }
}

/// A change of the means smaller than this (a share of the pattern) is no change: a whole
/// level over the strip is about 0.005 of it.
pub(crate) const ENTRANCE_TOL: f64 = 0.003;
/// A step back of the bar's region smaller than this is no flash: the bar's icons and the
/// edge of its shadow move through the region as it slides in and lands past its place
/// (by design, a few thousandths up to about 0.02).
pub(crate) const BAR_STEP_TOL: f64 = 0.02;

/// What one entrance showed ([`entrance`]): indices into its frames.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entrance {
    /// The first frame where the bar's region changed.
    pub bar_first: Option<usize>,
    /// The first frame where the reference changed: the dim's first visible step.
    pub ref_first: Option<usize>,
    /// Frames with the bar up over a reference still undimmed: the bar shows over the
    /// pattern as it was, before any dim.
    pub over_undimmed: Vec<usize>,
    /// Frames where the bar's region stepped back, away from where it ends, by more than
    /// [`BAR_STEP_TOL`].
    pub bar_back: Vec<usize>,
    /// Frames where the reference brightened: the dim's fade stepped back.
    pub ref_back: Vec<usize>,
}

impl Entrance {
    /// Whether nothing was flagged.
    pub fn clean(&self) -> bool {
        self.over_undimmed.is_empty() && self.bar_back.is_empty() && self.ref_back.is_empty()
    }
}

/// Reads one entrance from the bar's region `bar` and the reference beside it `refr`, each
/// frame's mean as a share of the pattern's (1.0: the pattern as it is, which the screen
/// shows before the overlay), over the first `frames` frames from the first that changed.
/// The bar's region must move from 1.0 towards its last value without stepping back
/// ([`BAR_STEP_TOL`]), the reference only down (the dim rising), and the bar must not show
/// while the reference is still at 1.0.
pub fn entrance(bar: &[f64], refr: &[f64], frames: usize) -> Entrance {
    let changed = |v: f64| (v - 1.0).abs() > ENTRANCE_TOL;
    let n = bar.len().min(refr.len());
    let bar_first = bar[..n].iter().position(|v| changed(*v));
    let ref_first = refr[..n].iter().position(|v| changed(*v));
    let mut e = Entrance {
        bar_first,
        ref_first,
        ..Entrance::default()
    };
    let Some(start) = bar_first.into_iter().chain(ref_first).min() else {
        return e;
    };
    let toward = bar[n - 1] - 1.0;
    let toward = if toward.abs() > ENTRANCE_TOL {
        toward.signum()
    } else {
        0.0
    };
    for k in start..n.min(start + frames) {
        let (bar_before, ref_before) = if k == 0 {
            (1.0, 1.0)
        } else {
            (bar[k - 1], refr[k - 1])
        };
        if changed(bar[k]) && !changed(refr[k]) {
            e.over_undimmed.push(k);
        }
        if (bar[k] - bar_before) * toward < -BAR_STEP_TOL {
            e.bar_back.push(k);
        }
        if refr[k] - ref_before > ENTRANCE_TOL {
            e.ref_back.push(k);
        }
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row of the screen over a pattern bright (200) on green: `cells` gives each pixel
    /// as the overlay composes it.
    fn row(cells: &[(usize, char)]) -> (Vec<[u8; 4]>, Vec<[u8; 4]>) {
        let expected = [90, 200, 30, 255];
        let shade = |share: f32| {
            let s = |c: u8| (f32::from(c) * share).round() as u8;
            [s(90), s(200), s(30), 255]
        };
        let mut actual = Vec::new();
        for &(n, c) in cells {
            let px = match c {
                // Dimmed (0.52), dimmed under the dark edge or the shadow (0.34), white,
                // the pattern under the dark edge (0.65), the pattern.
                'd' => shade(0.52),
                'k' => shade(0.34),
                'w' => [255, 255, 255, 255],
                'h' => shade(0.65),
                _ => expected,
            };
            actual.extend(std::iter::repeat_n(px, n));
        }
        let expected = vec![expected; actual.len()];
        (actual, expected)
    }

    #[test]
    fn a_line_reads_the_outline_and_the_dim_s_edge_on_both_sides() {
        // As designed, through a dash: dim, shadow, outer dark edge, white (3), inner dark
        // edge, the pattern; the far side mirrored. Both edges read 30 from their own ends.
        let (a, e) = row(&[
            (20, 'd'),
            (8, 'k'),
            (2, 'k'),
            (3, 'w'),
            (2, 'h'),
            (60, 'p'),
            (2, 'h'),
            (3, 'w'),
            (2, 'k'),
            (8, 'k'),
            (20, 'd'),
        ]);
        let at = |o, d| EdgeRead {
            outline: Some(o),
            dim: Some(d),
        };
        assert_eq!(read_line(&a, &e, 1, None), [at(30, 30), at(30, 30)]);
        // Through a gap of the dashes: the dark edge across, no white.
        let (a, e) = row(&[(30, 'k'), (5, 'h'), (60, 'p'), (5, 'h'), (30, 'k')]);
        let gap = EdgeRead {
            outline: None,
            dim: Some(30),
        };
        assert_eq!(read_line(&a, &e, 1, None), [gap, gap]);
        // The bands a frame behind on the near side: the dim goes on 12 px inside the
        // white; a frame ahead on the far side: 9 px of shadowed pattern outside its dark
        // edge.
        let (a, e) = row(&[
            (28, 'k'),
            (2, 'k'),
            (3, 'w'),
            (12, 'd'),
            (60, 'p'),
            (2, 'h'),
            (3, 'w'),
            (2, 'k'),
            (9, 'h'),
            (20, 'd'),
        ]);
        assert_eq!(read_line(&a, &e, 1, None), [at(30, 45), at(31, 20)]);
        // A jump the bands made a frame ahead: the hole's inside (20 px) is shorter than
        // the pattern left undimmed outside the far outline (60 px). From a pixel known to
        // lie inside, both edges still read.
        let (a, e) = row(&[
            (28, 'k'),
            (2, 'k'),
            (3, 'w'),
            (2, 'h'),
            (20, 'p'),
            (2, 'h'),
            (3, 'w'),
            (2, 'k'),
            (60, 'h'),
            (20, 'd'),
        ]);
        assert_eq!(read_line(&a, &e, 1, Some(40)), [at(30, 30), at(82, 20)]);
    }

    #[test]
    fn rows_across_an_edge_give_its_gap_and_a_tally_counts_split_frames() {
        let r = |outline, dim| EdgeRead { outline, dim };
        // Two rows through dashes, one through a gap whose dim ends 4 px inside.
        let behind = [
            r(Some(30), Some(30)),
            r(None, Some(34)),
            r(Some(30), Some(30)),
        ];
        assert_eq!(edge_gap(&behind), Some(4));
        // As designed on every row.
        assert_eq!(
            edge_gap(&[r(Some(30), Some(30)), r(None, Some(30))]),
            Some(0)
        );
        // Undimmed outside: negative, and the larger size wins.
        assert_eq!(
            edge_gap(&[r(Some(30), Some(20)), r(None, Some(33))]),
            Some(-10)
        );
        // No outline on any row, or outlines that disagree: unread.
        assert_eq!(edge_gap(&[r(None, Some(30))]), None);
        assert_eq!(
            edge_gap(&[r(Some(30), Some(30)), r(Some(40), Some(40))]),
            None
        );
        let mut t = Tally::default();
        for g in [Some(0), None, Some(4), Some(-10), Some(0)] {
            t.add(g);
        }
        assert_eq!(
            t,
            Tally {
                read: 4,
                unread: 1,
                split: 2,
                worst: Some(-10),
            }
        );
    }

    #[test]
    fn an_entrance_flags_the_bar_over_undimmed_pattern_and_steps_back() {
        // As designed: the dim's first step comes with the bar's first frame, the dim moves
        // one way only, the bar's region too but for a wobble of 0.01 as it lands.
        let bar = [1.0, 0.70, 0.54, 0.55, 0.50];
        let refr = [1.0, 0.97, 0.90, 0.80, 0.75];
        let e = entrance(&bar, &refr, 15);
        assert!(e.clean(), "{e:?}");
        assert_eq!((e.bar_first, e.ref_first), (Some(1), Some(1)));
        // The bar up a frame before any dim, its region brightening again at frame 3, the
        // dim stepping back at frame 4.
        let bar = [0.70, 0.60, 0.65, 0.50, 0.50];
        let refr = [1.0, 0.95, 0.90, 0.80, 0.85];
        let e = entrance(&bar, &refr, 15);
        assert_eq!(
            (e.over_undimmed, e.bar_back, e.ref_back),
            (vec![0], vec![2], vec![4])
        );
        // Only the first `frames` frames from the first change count.
        let e = entrance(&[1.0, 0.7, 0.6, 0.65, 0.5], &[1.0; 5], 2);
        assert_eq!((e.over_undimmed, e.bar_back), (vec![1, 2], vec![]));
    }
}
