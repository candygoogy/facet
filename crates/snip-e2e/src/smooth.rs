//! The analysis behind `cargo xtask smooth`: pure functions over the frames Desktop
//! Duplication reported and the pointer positions the harness injected.
//!
//! - [`tone`] and [`strip_runs`] find the selection in one row of the screen: the overlay
//!   dims the test pattern outside the selection, so a pixel is [`Tone::Bright`] (the
//!   pattern itself, or the white outline), [`Tone::Dim`] or [`Tone::Dark`] (the outline's
//!   dark under-line over the dim). The runs of bright pixels are the selection's span.
//!   [`confirmed`] keeps a row's edge only where a row beside it agrees.
//! - [`late_frames`] counts the gaps between displayed frames longer than 1.5 refresh
//!   intervals inside the windows where the picture should change every refresh; where the
//!   pointer moves less often than once per refresh, longer by the refreshes the input
//!   itself leaves without news ([`input_refreshes`]).
//! - [`refresh_grid`] counts, over the same windows, the refreshes no frame filled (missed
//!   refreshes): a stricter reading than a late gap, which stamp jitter alone can make.
//!   [`frame_context`] describes the frames around a late gap or a missed refresh.
//! - [`bursts`] finds those windows for animations: runs of frames that changed something.
//! - [`latency`] matches each displayed edge position to the injected pointer position
//!   that first reached it; [`calibrate`] finds the constant offset between the two while
//!   the pointer holds still.
//! - [`transition_latency`] does the same for Window mode, where the highlight jumps from
//!   one window to the next.
//! - [`log_time`] reads the time stamp of a line of snip's log, [`drag_log`] what its
//!   `overlay drag` line says about a drag: its own frame timing and the refreshes the
//!   swap chains' frame statistics saw ([`DxgiRefreshes`]).
//! - [`frame_trace`] reads snip's opt-in per-frame trace of the overlay's frames while a
//!   button is held on it (`SNIP_FRAME_TRACE`); [`snip_on_time`] tells from it whether each of snip's presents
//!   across a late gap was shown at the refresh its own spacing allows, none further apart
//!   than the input allows, so the late frame is the recorder's alone
//!   ([`Pacing::excuse_confirmed_on_time`]).
//!
//! Times are milliseconds on one clock (the harness uses QueryPerformanceCounter, which
//! Desktop Duplication's present times also use).

/// How a screen pixel compares with the test pattern pixel under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// The pattern as it is (inside the selection), the white outline, or the pattern under
    /// the outline's thin dark edge inside the selection.
    Bright,
    /// The pattern dimmed (outside the selection).
    Dim,
    /// Darker than the dim: the outline's dark under-line over the dimmed pattern.
    Dark,
}

/// Pixels darker than this, relative to the pattern, are what [`dim_ratio`] measures.
const BRIGHT_RATIO: f32 = 0.8;
/// A pixel counts as undimmed above this share of the way from the dim to the pattern.
/// The outline's dark edge over the undimmed pattern (0.65 of it) stays above, the dim
/// (0.4 at 60 %, 0.5 at 50 %) below.
const BRIGHT_SHARE: f32 = 0.2;
/// A dimmed pixel darker than this share of the dim counts as the dark under-line.
const DARK_SHARE: f32 = 0.82;
/// Every channel at least this high: the white outline.
const WHITE: u8 = 0xE0;
/// The dim the overlay settles to (60 % black leaves 0.4 of the pattern), used when a strip
/// has too few dim pixels to measure it.
const DEFAULT_DIM_RATIO: f32 = 0.4;

/// The tone of `actual` against the pattern's `expected` pixel, judged on `channel` (BGRA
/// index) where the pattern is bright: 1 (green, which follows y) along a row, 0 (blue,
/// which follows x) along a column. `dim_ratio` is what the dim leaves of the pattern.
pub fn tone(actual: [u8; 4], expected: [u8; 4], channel: usize, dim_ratio: f32) -> Tone {
    if actual[..3].iter().all(|&c| c >= WHITE) {
        return Tone::Bright;
    }
    let ch = channel.min(2);
    let r = f32::from(actual[ch]) / f32::from(expected[ch].max(1));
    if r >= dim_ratio + (1.0 - dim_ratio) * BRIGHT_SHARE {
        Tone::Bright
    } else if r < dim_ratio * DARK_SHARE {
        Tone::Dark
    } else {
        Tone::Dim
    }
}

/// What dim the strip shows: the median ratio, on `channel`, of the pixels darker than
/// [`BRIGHT_RATIO`]. [`DEFAULT_DIM_RATIO`] when fewer than 16 are.
pub fn dim_ratio(actual: &[[u8; 4]], expected: &[[u8; 4]], channel: usize) -> f32 {
    let ch = channel.min(2);
    let mut r: Vec<f32> = actual
        .iter()
        .zip(expected)
        .filter(|(a, _)| !a[..3].iter().all(|&c| c >= WHITE))
        .map(|(a, e)| f32::from(a[ch]) / f32::from(e[ch].max(1)))
        .filter(|r| *r < BRIGHT_RATIO)
        .collect();
    if r.len() < 16 {
        return DEFAULT_DIM_RATIO;
    }
    r.sort_by(f32::total_cmp);
    r[r.len() / 2]
}

/// What a run in a strip is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The inside of a rectangle (or a highlighted window): bright pixels.
    Inside,
    /// A line drawn over the dim (a freeform shape being drawn): bright or dark pixels.
    Line,
    /// Pixels that differ from the pattern by more than [`CHANGED_BY`] on the channel: a
    /// pixelated rectangle over the undimmed pattern inside a selection, ink over it (the
    /// overlay's, or the editor's over its picture of the pattern).
    Changed,
}

/// How far, on the channel, a pixel of [`Mark::Changed`] differs from the pattern.
pub const CHANGED_BY: u8 = 3;

/// How to find runs in a strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeSpec {
    /// What the runs are made of.
    pub mark: Mark,
    /// The BGRA channel that is bright in the pattern along the strip (see [`tone`]).
    pub channel: usize,
    /// Runs separated by at most this many other pixels are one run.
    pub merge_gap: usize,
    /// Shorter runs are dropped.
    pub min_len: usize,
}

/// The runs of marked pixels in `marks`, as `[start, end)`, joined across gaps of at most
/// `merge_gap` and at least `min_len` long.
pub fn runs(marks: &[bool], merge_gap: usize, min_len: usize) -> Vec<(u32, u32)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < marks.len() {
        if !marks[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < marks.len() && marks[i] {
            i += 1;
        }
        match out.last_mut() {
            Some(last) if start - last.1 <= merge_gap => last.1 = i,
            _ => out.push((start, i)),
        }
    }
    out.into_iter()
        .filter(|(s, e)| e - s >= min_len.max(1))
        .map(|(s, e)| (s as u32, e as u32))
        .collect()
}

/// The runs of a strip of screen pixels `actual` over the pattern pixels `expected` (the
/// same length), offsets into the strip.
pub fn strip_runs(actual: &[[u8; 4]], expected: &[[u8; 4]], spec: &EdgeSpec) -> Vec<(u32, u32)> {
    let dim = dim_ratio(actual, expected, spec.channel);
    let ch = spec.channel.min(2);
    let marks: Vec<bool> = actual
        .iter()
        .zip(expected)
        .map(|(a, e)| match spec.mark {
            Mark::Inside => tone(*a, *e, spec.channel, dim) == Tone::Bright,
            Mark::Line => tone(*a, *e, spec.channel, dim) != Tone::Dim,
            Mark::Changed => a[ch].abs_diff(e[ch]) > CHANGED_BY,
        })
        .collect();
    runs(&marks, spec.merge_gap, spec.min_len)
}

/// The longest run (the first of equally long ones).
pub fn longest(runs: &[(u32, u32)]) -> Option<(u32, u32)> {
    runs.iter()
        .copied()
        .fold(None, |best: Option<(u32, u32)>, r| match best {
            Some(b) if b.1 - b.0 >= r.1 - r.0 => Some(b),
            _ => Some(r),
        })
}

/// The longest run of the probe row (`main`), if every row read beside it (`beside`, each
/// row's runs) has a longest run ending within `tol` pixels of the same place; `None`
/// otherwise, or without a run.
///
/// A single row can lie on a horizontal stretch of the outline: the Text extractor's dashed
/// 1-pixel line just outside the selection's bottom edge, whose dashes, merged with the left
/// edge's pixel, make a short run far left of the real right edge (2026-11-28: one frame per
/// slow extractor drag read 31 px short, a 72 ms latency sample). A row a few pixels away
/// never lies on the same line, so the rows disagree there and the frame is left out; a
/// stale picture (a real stall) shows the same edge in both and still counts.
pub fn confirmed(main: &[(u32, u32)], beside: &[Vec<(u32, u32)>], tol: u32) -> Option<(u32, u32)> {
    let edge = longest(main)?;
    beside
        .iter()
        .all(|b| longest(b).is_some_and(|r| r.1.abs_diff(edge.1) <= tol))
        .then_some(edge)
}

/// What [`late_frames`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pacing {
    /// The gaps between frames that were counted, in ms, in order.
    pub gaps: Vec<f64>,
    /// Late gaps among the first two counted (a scenario's start).
    pub late_start: usize,
    /// Late gaps after those.
    pub late_after: usize,
    /// Gaps closed by a frame that merged several presents, each counted as that many
    /// gaps (see [`late_frames`]).
    pub split: usize,
    /// The frames that close a late gap (indices into the times), once each, in order.
    pub late_at: Vec<usize>,
    /// Counted gaps judged against the pointer's moves because it moved less often than
    /// once per refresh around them (see [`input_refreshes`]).
    pub input_paced: usize,
    /// The frame closing each late gap counted in `late_after`, once per gap.
    pub late_after_at: Vec<usize>,
    /// Late gaps after the first two left out by [`Pacing::excuse_jitter`].
    pub excused: usize,
    /// Late gaps after the first two left out by [`Pacing::excuse_confirmed_on_time`].
    pub on_time: usize,
    /// The frames closing them, once each, in order.
    pub on_time_at: Vec<usize>,
    /// Late gaps after the first two left out by [`Pacing::excuse_input_stall`].
    pub stalled: usize,
    /// The frames closing them, once each, in order.
    pub stalled_at: Vec<usize>,
    /// Late gaps after the first two left out by [`Pacing::excuse_untraced_stall`].
    pub stalled_untraced: usize,
    /// The frames closing them, once each, in order.
    pub stalled_untraced_at: Vec<usize>,
    /// Late gaps after the first two left out by [`Pacing::excuse_nothing_due`].
    pub idle: usize,
    /// The frames closing them, once each, in order.
    pub idle_at: Vec<usize>,
}

impl Pacing {
    /// All late gaps.
    pub fn late(&self) -> usize {
        self.late_start + self.late_after
    }

    /// The pass mark's part on frames: no late frame, except at most one in the first two.
    pub fn passes(&self) -> bool {
        self.late_after == 0 && self.late_start <= 1
    }

    /// Leaves out the late gaps after the first two that `grid` shows as the recorder's
    /// stamp jitter alone ([`Grid::jitter_only`]): every refresh around them showed a new
    /// frame, only a stamp came late; or as no news ([`Grid::nothing_new`]): the frame that
    /// closed the gap changed nothing. Returns how many were left out.
    pub fn excuse_jitter(&mut self, grid: &Grid) -> usize {
        let before = self.late_after_at.len();
        self.late_after_at
            .retain(|&i| !grid.jitter_only(i) && !grid.nothing_new(i));
        let n = before - self.late_after_at.len();
        self.late_after -= n;
        self.excused += n;
        n
    }

    /// Leaves out the late gaps after the first two whose whole span snip's own frame trace
    /// shows on time ([`snip_on_time`] over `chains`, the gap from frame `i - 1` to frame
    /// `i` of `times`): each of snip's presents across it was shown at the refresh its own
    /// present time allows, none further apart than the input allows ([`input_refreshes`]
    /// over `moves`, in the window of `windows` the gap starts in, as [`late_frames`] judges
    /// it), so the late frame is the recorder's alone. Where the trace does not vouch for a
    /// gap (no traced frame near it: not a drag of the selection; or statistics it cannot
    /// trust), the gap stays counted. Returns how many were left out.
    pub fn excuse_confirmed_on_time(
        &mut self,
        times: &[f64],
        windows: &[(f64, f64)],
        moves: &[f64],
        chains: &[Vec<TracedFrame>],
        refresh: f64,
    ) -> usize {
        let before = self.late_after_at.len();
        let on_time = |i: usize| {
            if i == 0 || i >= times.len() {
                return false;
            }
            let (a, b) = (times[i - 1], times[i]);
            let Some(&window) = windows.iter().find(|&&(s, e)| a >= s && a < e) else {
                return false;
            };
            let k = input_refreshes(moves, window, a, b, refresh);
            snip_on_time(chains, (a, b), refresh, k)
        };
        let mut kept = Vec::with_capacity(before);
        for &i in &self.late_after_at {
            if on_time(i) {
                if self.on_time_at.last() != Some(&i) {
                    self.on_time_at.push(i);
                }
            } else {
                kept.push(i);
            }
        }
        self.late_after_at = kept;
        let n = before - self.late_after_at.len();
        self.late_after -= n;
        self.on_time += n;
        n
    }

    /// Leaves out the late gaps after the first two that fell in a stall of the PC itself
    /// while snip kept its pace: one of the harness's `SendInput` calls took over 1 ms
    /// (`stalls`, each call's start and return in ms) from a refresh before the gap to its
    /// end, and snip's frame trace shows it presenting across the gap no further apart than
    /// the input allows ([`snip_kept_pace`]). On the PC these were measured on, such calls
    /// came in bursts every few seconds, and the compositor skipped a refresh with them:
    /// snip had presented its frame on time, the compositor never showed it on its own.
    /// Without a trace near the gap, or where snip's presents themselves fell behind, the
    /// gap stays counted. Returns how many were left out.
    pub fn excuse_input_stall(
        &mut self,
        times: &[f64],
        windows: &[(f64, f64)],
        moves: &[f64],
        stalls: &[(f64, f64)],
        chains: &[Vec<TracedFrame>],
        refresh: f64,
    ) -> usize {
        let before = self.late_after_at.len();
        let stalled = |i: usize| {
            if i == 0 || i >= times.len() {
                return false;
            }
            let (a, b) = (times[i - 1], times[i]);
            if !stalls.iter().any(|&(s, e)| e >= a - refresh && s <= b) {
                return false;
            }
            let Some(&window) = windows.iter().find(|&&(s, e)| a >= s && a < e) else {
                return false;
            };
            let k = input_refreshes(moves, window, a, b, refresh);
            snip_kept_pace(chains, (a, b), refresh, k)
        };
        let mut kept = Vec::with_capacity(before);
        for &i in &self.late_after_at {
            if stalled(i) {
                if self.stalled_at.last() != Some(&i) {
                    self.stalled_at.push(i);
                }
            } else {
                kept.push(i);
            }
        }
        self.late_after_at = kept;
        let n = before - self.late_after_at.len();
        self.late_after -= n;
        self.stalled += n;
        n
    }

    /// Leaves out the late gaps after the first two that fell in a stall of the PC itself in
    /// a scenario snip's frame trace does not cover (a pin's moves, which the compositor
    /// makes; the editor), where [`Pacing::excuse_input_stall`] has no trace to read: one of
    /// the harness's `SendInput` calls took over 1 ms (`stalls`, each call's start and
    /// return in ms) from a refresh before the gap to its end ([`stall_span`]), and the gap
    /// is no longer than that stall plus a refresh. A gap with no stall, or a longer one,
    /// stays counted. Returns how many were left out.
    pub fn excuse_untraced_stall(
        &mut self,
        times: &[f64],
        stalls: &[(f64, f64)],
        refresh: f64,
    ) -> usize {
        let in_stall = |i: usize| {
            if i == 0 || i >= times.len() {
                return false;
            }
            let (a, b) = (times[i - 1], times[i]);
            stall_span(stalls, (a, b), refresh).is_some_and(|(s, e)| b - a <= e - s + refresh)
        };
        let n = move_out(
            &mut self.late_after_at,
            in_stall,
            &mut self.stalled_untraced_at,
        );
        self.late_after -= n;
        self.stalled_untraced += n;
        n
    }

    /// Leaves out the late gaps after the first two in which snip had nothing to show
    /// ([`nothing_due`] over `chains`, the gap from frame `i - 1` to frame `i` of `times`,
    /// with the pointer's `crossings` of a window's edge, ms): its frame trace shows no
    /// present between the last one before the gap and the one that ends it, and that one
    /// came right as the pointer crossed. A highlight's glide that has landed presents
    /// nothing until the pointer leaves the window. Returns how many were left out.
    pub fn excuse_nothing_due(
        &mut self,
        times: &[f64],
        crossings: &[f64],
        chains: &[Vec<TracedFrame>],
        refresh: f64,
    ) -> usize {
        let idle = |i: usize| {
            i > 0
                && i < times.len()
                && nothing_due(chains, (times[i - 1], times[i]), crossings, refresh)
        };
        let n = move_out(&mut self.late_after_at, idle, &mut self.idle_at);
        self.late_after -= n;
        self.idle += n;
        n
    }
}

/// Moves the frames of `late` that `out` picks into `into` (once each, in order), and
/// returns how many entries of `late` went.
fn move_out(late: &mut Vec<usize>, out: impl Fn(usize) -> bool, into: &mut Vec<usize>) -> usize {
    let before = late.len();
    late.retain(|&i| {
        if !out(i) {
            return true;
        }
        if into.last() != Some(&i) {
            into.push(i);
        }
        false
    });
    before - late.len()
}

/// The stall of the PC around the gap from `a` to `b` (ms), if any: from the start of the
/// first of `stalls` (the harness's `SendInput` calls over 1 ms, each call's start and
/// return) that returned at or after a refresh before `a` and began by `b`, to the return
/// of the last such one. The calls come in bursts, each a few ms long.
pub fn stall_span(stalls: &[(f64, f64)], (a, b): (f64, f64), refresh: f64) -> Option<(f64, f64)> {
    stalls
        .iter()
        .filter(|&&(s, e)| e >= a - refresh && s <= b)
        .fold(None, |span, &(s, e)| match span {
            None => Some((s, e)),
            Some((s0, e0)) => Some((f64::min(s0, s), f64::max(e0, e))),
        })
}

/// How close to the pointer's crossing of a window's edge, ms, snip's present that ends a
/// quiet spell must come for [`nothing_due`].
pub const CROSSING_NEAR_MS: f64 = 2.0;

/// Whether snip's frame trace shows that it had nothing to show across the late gap from
/// `a` to `b` (ms, the recorder's frame times): on a swap chain with a traced frame within
/// [`TRACE_NEAR`] refreshes of the gap, the first present after `a` (the one ending the
/// gap) follows the chain's last present at or before `a` with none in between, came within
/// [`CROSSING_NEAR_MS`] of one of `crossings` (the pointer crossing a window's edge, ms)
/// that is later than that last present, and lies at most 1.5 refreshes before `b` (shown
/// at the refresh after it). So no present was due while the picture stood still, and the
/// one that ended it answered the pointer at once. Every chain that presented in the gap
/// must show this, and at least one must; false without a trace near the gap.
pub fn nothing_due(
    chains: &[Vec<TracedFrame>],
    (a, b): (f64, f64),
    crossings: &[f64],
    refresh: f64,
) -> bool {
    if !(refresh.is_finite() && refresh > 0.0 && b > a) {
        return false;
    }
    let (near_from, near_to) = (a - TRACE_NEAR * refresh, b + TRACE_NEAR * refresh);
    let mut idle = false;
    for chain in chains {
        if !chain.iter().any(|f| f.at >= near_from && f.at <= near_to) {
            continue;
        }
        let mut at: Vec<(f64, bool)> = chain
            .iter()
            .filter_map(|f| f.handed().map(|t| (t, f.highlight)))
            .collect();
        at.sort_by(|x, y| x.0.total_cmp(&y.0));
        let next = at.partition_point(|&(t, _)| t <= a);
        let Some(&(close, highlight)) = at.get(next).filter(|&&(t, _)| t <= b) else {
            // This chain presented nothing in the gap.
            continue;
        };
        // Only the crossing's own highlight change can end a quiet spell; an old flight tick
        // or unrelated commit (`!highlight`) leaves the gap ambiguous and counted.
        if !highlight {
            return false;
        }
        let Some(&(last, _)) = next.checked_sub(1).and_then(|k| at.get(k)) else {
            return false;
        };
        let answered = crossings
            .iter()
            .any(|&c| c > last && (close - c).abs() <= CROSSING_NEAR_MS);
        if !answered || b - close > 1.5 * refresh {
            return false;
        }
        idle = true;
    }
    idle
}

/// Whether snip's presents kept their pace across the gap from `a` to `b` (ms): on every
/// swap chain with a traced frame within [`TRACE_NEAR`] refreshes of the gap (at least
/// one), there is a present from [`TRACE_MARGIN`] refresh before `a` or earlier, one at `b`
/// or later, and no two presents in between lie more than `steps + 0.5` refreshes apart
/// (`steps` from [`input_refreshes`]). It reads the present times alone, not whether each
/// was shown: that is the compositor's part.
pub fn snip_kept_pace(
    chains: &[Vec<TracedFrame>],
    (a, b): (f64, f64),
    refresh: f64,
    steps: u32,
) -> bool {
    if !(refresh.is_finite() && refresh > 0.0 && b > a) {
        return false;
    }
    let (near_from, near_to) = (a - TRACE_NEAR * refresh, b + TRACE_NEAR * refresh);
    let (from, limit) = (
        a - TRACE_MARGIN * refresh,
        (f64::from(steps.max(1)) + 0.5) * refresh,
    );
    let mut concerned = false;
    for chain in chains {
        if !chain.iter().any(|f| f.at >= near_from && f.at <= near_to) {
            continue;
        }
        concerned = true;
        let mut at: Vec<f64> = chain.iter().filter_map(TracedFrame::handed).collect();
        at.sort_by(f64::total_cmp);
        let (Some(start), Some(end)) = (
            at.iter().rposition(|&t| t <= from),
            at.iter().position(|&t| t >= b),
        ) else {
            return false;
        };
        if end <= start || at[start..=end].windows(2).any(|w| w[1] - w[0] > limit) {
            return false;
        }
    }
    concerned
}

/// How far back from a gap's first frame [`input_refreshes`] looks for the moves that gap
/// waited on, in refreshes: the picture shows a move some refreshes after it came (the
/// latency judge allows 2), so the moves behind a gap came before it.
const INPUT_LOOKBACK: f64 = 3.0;

/// How many refreshes the input itself may leave between two picture changes, for the gap
/// from frame time `a` to `b` inside `window` (`[start, end]`): the longest wait between two
/// consecutive pointer moves `moves` (ms, sorted) of the window, the later one from
/// [`INPUT_LOOKBACK`] refreshes before `a` up to `b`, in refreshes rounded up; at least 1.
///
/// Moves `d` ms apart, each shown a steady delay after it came, change the picture
/// `ceil(d / refresh)` or `floor(d / refresh)` refreshes apart: with a move every 8 ms on a
/// 240 Hz display (a 125 Hz mouse) every other refresh has nothing new to show, and a gap of
/// two refreshes is the input's pace, not a late frame. With a move at least once per
/// refresh (1 kHz, 8 kHz), or without moves (`moves` empty: animations), it is 1, the
/// display's own pace.
pub fn input_refreshes(moves: &[f64], window: (f64, f64), a: f64, b: f64, refresh: f64) -> u32 {
    if moves.len() < 2 || !refresh.is_finite() || refresh <= 0.0 {
        return 1;
    }
    let (s, e) = window;
    // Pairs (moves[k - 1], moves[k]) with both in the window and moves[k] in (from, b].
    let from = (a - INPUT_LOOKBACK * refresh).max(s);
    let first = moves.partition_point(|m| *m <= from).max(1);
    let last = moves.partition_point(|m| *m <= b.min(e));
    let longest = (first..last)
        .filter(|&k| moves[k - 1] >= s)
        .map(|k| moves[k] - moves[k - 1])
        .fold(0.0, f64::max);
    ((longest / refresh).ceil() as u32).max(1)
}

/// The gaps between consecutive displayed frames `times` (sorted) whose earlier frame lies
/// in one of `windows` (`[start, end)`), and how many are late: longer than the input allows
/// plus half a refresh, `(k + 0.5) * refresh_ms` with `k` from [`input_refreshes`] over
/// `moves` (the pointer's moves, ms, sorted; empty for animations). With a move at least
/// once per refresh `k` is 1, so the limit is 1.5 `refresh_ms` as it always was; a 125 Hz
/// mouse on a 240 Hz display gives `k` = 2, a limit of 2.5 refreshes.
///
/// `merged[i]` is how many presents frame `i` stood for (Desktop Duplication's
/// `AccumulatedFrames`; missing or 0 counts as 1). A frame that merged N presents closes a
/// gap in which Windows composed and showed N frames, only one of which the recorder could
/// fetch: the gap counts as N gaps of a Nth of it each, so the pass mark measures the
/// program on screen and not the recorder.
pub fn late_frames(
    times: &[f64],
    merged: &[u32],
    windows: &[(f64, f64)],
    moves: &[f64],
    refresh_ms: f64,
) -> Pacing {
    let mut p = Pacing::default();
    for (i, w) in times.windows(2).enumerate() {
        let (a, b) = (w[0], w[1]);
        let Some(&window) = windows.iter().find(|&&(s, e)| a >= s && a < e) else {
            continue;
        };
        let k = input_refreshes(moves, window, a, b, refresh_ms);
        let limit = (f64::from(k) + 0.5) * refresh_ms;
        let n = merged.get(i + 1).copied().unwrap_or(1).max(1);
        if n > 1 {
            p.split += 1;
        }
        if k > 1 {
            p.input_paced += n as usize;
        }
        let gap = (b - a) / f64::from(n);
        if gap > limit {
            p.late_at.push(i + 1);
        }
        for _ in 0..n {
            if gap > limit {
                if p.gaps.len() < 2 {
                    p.late_start += 1;
                } else {
                    p.late_after += 1;
                    p.late_after_at.push(i + 1);
                }
            }
            p.gaps.push(gap);
        }
    }
    p
}

/// The bursts of change: from the first frame that `changed` to the last before a quiet
/// spell of more than `quiet_ms` without a changed frame, as `[first, last)` windows for
/// [`late_frames`]. A burst of one frame has no gap and is left out.
pub fn bursts(times: &[f64], changed: &[bool], quiet_ms: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut current: Option<(f64, f64)> = None;
    for (&t, _) in times.iter().zip(changed).filter(|(_, c)| **c) {
        current = match current {
            Some((s, e)) if t - e <= quiet_ms => Some((s, t)),
            Some(done) => {
                out.push(done);
                Some((t, t))
            }
            None => Some((t, t)),
        };
    }
    out.extend(current);
    out.retain(|(s, e)| e > s);
    out
}

/// What [`refresh_grid`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Grid {
    /// The refresh interval the grid used, in ms.
    pub period: f64,
    /// Refreshes the windows spanned, from the first frame's slot to the last's.
    pub slots: usize,
    /// Slots no frame filled while the picture kept changing.
    pub missed: usize,
    /// The frames that came after missed slots, and how many they came after.
    pub missed_at: Vec<(usize, usize)>,
    /// The frames moved to a neighbouring slot because two stamps rounded into one.
    pub jitter_at: Vec<usize>,
    /// The frames in the slots right after the frame before them: no refresh between the
    /// two went without a frame, however far apart their stamps are.
    pub in_turn_at: Vec<usize>,
    /// The frames after empty slots that changed nothing: no news was late.
    pub nothing_new_at: Vec<usize>,
}

impl Grid {
    /// Whether frame `i` came late by the recorder's stamp alone: it or the frame before it
    /// was moved a slot for stamp jitter, or it lies in the slot right after the frame
    /// before; and no refresh before it went without a frame.
    pub fn jitter_only(&self, i: usize) -> bool {
        let missed = self.missed_at.iter().any(|m| m.0 == i && m.1 > 0);
        let jitter = self.jitter_at.contains(&i)
            || i > 0 && self.jitter_at.contains(&(i - 1))
            || self.in_turn_at.contains(&i);
        jitter && !missed
    }

    /// Whether frame `i` comes after refreshes without a frame but showed nothing new
    /// itself: nothing was late to the eye (the grid counts no missed refresh there).
    pub fn nothing_new(&self, i: usize) -> bool {
        self.nothing_new_at.contains(&i)
    }
}

/// How many of the latest frames' offsets from the grid set its phase.
const PHASE_FRAMES: usize = 8;

/// Missed refreshes: the slots of the refresh grid no frame filled.
///
/// Within each of `windows` (the same frames as [`late_frames`] counts: those from `start`
/// to `end`, and the one after them), each frame goes to the slot nearest its time on a grid
/// of `period` ms (calibrate it from the measured median gap: the monitor's real rate, as
/// the stamps count it). The grid's phase follows the median offset of the last
/// [`PHASE_FRAMES`] frames, so a drift of the stamps against `period` is followed while one
/// late or early stamp is not.
///
/// A frame that merged N presents (`merged`, as for [`late_frames`]) fills N slots ending at
/// its own. Two frames that round into one slot are stamp jitter, not two refreshes: the
/// earlier moves to the slot before if that is empty, otherwise the later to the slot
/// after. An empty slot counts as missed only if the frame after it `changed` the picture
/// (missing entries count as changed): a gap without news missed nothing. Nor does a gap
/// the input made long: of a gap [`input_refreshes`] (over `moves`, as for [`late_frames`])
/// allows `k` refreshes, `k - 1` empty slots had no new move to show; only the empty slots
/// beyond those count. With a move at least once per refresh that is every empty slot.
pub fn refresh_grid(
    times: &[f64],
    merged: &[u32],
    changed: &[bool],
    windows: &[(f64, f64)],
    moves: &[f64],
    period: f64,
) -> Grid {
    let mut g = Grid {
        period,
        ..Grid::default()
    };
    if !period.is_finite() || period <= 0.0 {
        return g;
    }
    for &(s, e) in windows {
        let first = times.partition_point(|t| *t < s);
        let end = times.partition_point(|t| *t < e);
        // The frame that closes the window's last gap belongs to it too.
        let stop = (end + 1).min(times.len());
        if end > first && stop - first >= 2 {
            let input = Input {
                moves,
                window: (s, e),
            };
            grid_window(&mut g, times, merged, changed, &input, first..stop, period);
        }
    }
    g
}

/// The pointer's moves and the window they are judged in, for [`grid_window`].
struct Input<'a> {
    moves: &'a [f64],
    window: (f64, f64),
}

fn grid_window(
    g: &mut Grid,
    times: &[f64],
    merged: &[u32],
    changed: &[bool],
    input: &Input<'_>,
    frames: std::ops::Range<usize>,
    p: f64,
) {
    let n_of = |i: usize| i64::from(merged.get(i).copied().unwrap_or(1).max(1));
    let idx: Vec<usize> = frames.collect();
    let mut slot: Vec<i64> = Vec::with_capacity(idx.len());
    // Each frame's offset from its slot; NaN where it shares a slot (no say in the phase).
    let mut offset: Vec<f64> = Vec::with_capacity(idx.len());
    for (j, &i) in idx.iter().enumerate() {
        let t = times[i];
        if j == 0 {
            slot.push(0);
            offset.push(t);
            continue;
        }
        let phase = median(
            offset
                .iter()
                .rev()
                .copied()
                .filter(|o| o.is_finite())
                .take(PHASE_FRAMES),
        );
        let mut k = ((t - phase) / p).round() as i64;
        let prev = slot[j - 1];
        let mut own = true;
        if k <= prev {
            // Frame j-1 fills prev-n+1..=prev; one slot back it needs prev-n free.
            let floor = if j >= 2 { slot[j - 2] } else { i64::MIN };
            if prev - n_of(idx[j - 1]) > floor {
                slot[j - 1] = prev - 1;
                offset[j - 1] = times[idx[j - 1]] - (prev - 1) as f64 * p;
                g.jitter_at.push(idx[j - 1]);
                k = prev;
            } else {
                g.jitter_at.push(i);
                k = prev + 1;
                own = false;
            }
        }
        slot.push(k);
        offset.push(if own { t - k as f64 * p } else { f64::NAN });
    }
    for j in 1..idx.len() {
        let i = idx[j];
        let (a, b) = (times[idx[j - 1]], times[i]);
        let waits = i64::from(input_refreshes(input.moves, input.window, a, b, p)) - 1;
        let between = slot[j] - n_of(i) - slot[j - 1];
        if between <= 0 {
            g.in_turn_at.push(i);
        }
        let empty = between - waits;
        if empty > 0 {
            if changed.get(i).copied().unwrap_or(true) {
                g.missed += empty as usize;
                g.missed_at.push((i, empty as usize));
            } else {
                g.nothing_new_at.push(i);
            }
        }
    }
    if let (Some(a), Some(b)) = (slot.first(), slot.last()) {
        g.slots += (b - a + 1) as usize;
    }
}

/// The median of some values (the mean of the middle two of an even count); 0 when empty.
fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut v: Vec<f64> = values.collect();
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// The frames around frame `i`, to tell why the gap it closes looks the way it does: the
/// gaps before it, closed by it and after it (ms), the presents merged into each of the
/// frames closing those gaps, whether each changed the picture, and (with `edges`) the edge
/// position of the frames from `i - 2` to `i + 1`. Missing values show as `-`.
pub fn frame_context(
    times: &[f64],
    merged: &[u32],
    changed: &[bool],
    edges: Option<&[Option<i32>]>,
    i: usize,
) -> String {
    let at = |k: isize| usize::try_from(k).ok().filter(|k| *k < times.len());
    let i = i as isize;
    let gap = |k: isize| match (at(k - 1), at(k)) {
        (Some(a), Some(b)) => format!("{:.1}", times[b] - times[a]),
        _ => "-".to_owned(),
    };
    let around = [i - 1, i, i + 1];
    let gaps: Vec<String> = around.iter().map(|&k| gap(k)).collect();
    let merges: Vec<String> = around
        .iter()
        .map(|&k| {
            at(k).map_or("-".to_owned(), |k| {
                merged.get(k).copied().unwrap_or(1).max(1).to_string()
            })
        })
        .collect();
    let changes: String = around
        .iter()
        .map(
            |&k| match at(k).map(|k| changed.get(k).copied().unwrap_or(true)) {
                Some(true) => "y",
                Some(false) => "n",
                None => "-",
            },
        )
        .collect::<Vec<_>>()
        .join("/");
    let mut s = format!(
        "gaps {}, merged {}, changed {changes}",
        gaps.join(" / "),
        merges.join("/")
    );
    if let Some(edges) = edges {
        let e: Vec<String> = (i - 2..=i + 1)
            .map(|k| {
                at(k)
                    .and_then(|k| edges.get(k).copied().flatten())
                    .map_or("-".to_owned(), |x| x.to_string())
            })
            .collect();
        s.push_str(", edge ");
        s.push_str(&e.join("→"));
    }
    s
}

/// The median and spread of a list of values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stats {
    /// The median.
    pub p50: f64,
    /// The 95th percentile, nearest rank.
    pub p95: f64,
    /// The largest.
    pub max: f64,
    /// How many.
    pub n: usize,
}

/// The statistics of `values` (non-finite ones dropped); `None` when empty.
pub fn stats(values: &[f64]) -> Option<Stats> {
    let (p50, p95) = crate::median_p95(values)?;
    let finite = values.iter().copied().filter(|v| v.is_finite());
    Some(Stats {
        p50,
        p95,
        max: finite.clone().fold(f64::NEG_INFINITY, f64::max),
        n: finite.count(),
    })
}

/// The constant offset between the edge a frame shows and the pointer position that made
/// it: the edge of the last frame `shown` (time, position) by the end of `hold` (a spell
/// from `hold.0` to `hold.1` where the pointer stood still at `at`), minus `at`. A still
/// picture brings no new frames, so that frame may come early in the hold, but not before
/// it. `None` without one.
pub fn calibrate(shown: &[(f64, i32)], hold: (f64, f64), at: i32) -> Option<i32> {
    let &(t, p) = shown.iter().rev().find(|(t, _)| *t <= hold.1)?;
    (t >= hold.0).then_some(p - at)
}

/// What [`latency`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Latency {
    /// For each frame shown during the motion, its present time minus the time the
    /// pointer first reached the position it shows, in ms.
    pub values: Vec<f64>,
    /// For each of `values`, the frame's present time and the position it shows.
    pub at: Vec<(f64, i32)>,
    /// Frames that showed a position beyond any injected one (a calibration error).
    pub beyond: usize,
}

/// Input-to-display latency of a motion along one axis.
///
/// `injected` are the pointer positions in the order sent, with their times, moving in
/// `direction` (+1 or -1) without turning back. `shown` are the displayed frames: present
/// time and the position the frame shows, already corrected by the [`calibrate`] offset;
/// `None` where the frame shows no edge. A frame counts from the first injected move on,
/// once it shows a position past the start, up to the first frame that shows the final
/// position, and nothing after it: whatever the release changes (the Text extractor's glow
/// in place of the outline, the toolbar) never counts, as that frame comes while the
/// pointer still stands still before the release (the harness's calibration hold).
pub fn latency(injected: &[(f64, i32)], shown: &[(f64, Option<i32>)], direction: i32) -> Latency {
    let mut out = Latency::default();
    let (Some(&(t_first, start)), Some(&(_, end))) = (injected.first(), injected.last()) else {
        return out;
    };
    let d = direction.signum();
    for &(t, pos) in shown {
        let Some(pos) = pos else { continue };
        if t < t_first || d * (pos - start) <= 0 {
            continue;
        }
        match injected.iter().position(|&(_, p)| d * (p - pos) >= 0) {
            Some(i) => {
                out.values.push(t - injected[i].0);
                out.at.push((t, pos));
            }
            None => {
                out.beyond += 1;
                continue;
            }
        }
        if d * (pos - end) >= 0 {
            break;
        }
    }
    out
}

/// A run of frames, one after the other among those [`latency`] measured, each over a limit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlowStretch {
    /// The first frame's present time.
    pub from: f64,
    /// The last frame's present time.
    pub to: f64,
    /// How many frames.
    pub frames: usize,
    /// The highest latency among them.
    pub worst: f64,
    /// That frame's present time and the position it showed.
    pub worst_at: (f64, i32),
}

/// The stretches of `l`'s frames whose latency is over `limit`. A lone frame tells of one
/// misread or late frame; a long stretch whose latency climbs a refresh interval per frame
/// tells of frames that went on coming while the position they showed stood still.
pub fn slow_stretches(l: &Latency, limit: f64) -> Vec<SlowStretch> {
    let mut out: Vec<SlowStretch> = Vec::new();
    let mut open = false;
    for (&v, &(t, pos)) in l.values.iter().zip(&l.at) {
        if v <= limit {
            open = false;
            continue;
        }
        match out.last_mut() {
            Some(s) if open => {
                s.to = t;
                s.frames += 1;
                if v > s.worst {
                    s.worst = v;
                    s.worst_at = (t, pos);
                }
            }
            _ => out.push(SlowStretch {
                from: t,
                to: t,
                frames: 1,
                worst: v,
                worst_at: (t, pos),
            }),
        }
        open = true;
    }
    out
}

/// How one overlay opened, as snip's `capture: overlay shown` line tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayShown {
    /// `Focused` or `Unfocused` (snip's `Activation`).
    pub activation: String,
    /// What `SHQueryUserNotificationState` reported (`QUNS_BUSY`, ...), when logged.
    pub quns: Option<String>,
    /// Whether the foreground window covered its monitor, when logged.
    pub covers_monitor: Option<bool>,
}

/// The `activation` field of a line of snip's log (`overlay priority`, `overlay: shown,
/// step by step`, `capture: overlay shown`): `Focused` or `Unfocused`.
pub fn activation(line: &str) -> Option<&str> {
    log_field(line, "activation")
}

/// What a `capture: overlay shown` line says; `None` for any other line.
pub fn overlay_shown(line: &str) -> Option<OverlayShown> {
    if !line.contains("capture: overlay shown") {
        return None;
    }
    Some(OverlayShown {
        activation: activation(line)?.to_owned(),
        quns: log_field(line, "quns").map(|v| v.trim_matches('"').to_owned()),
        covers_monitor: log_field(line, "covers_monitor").and_then(|v| v.parse().ok()),
    })
}

/// The report's cell for the overlays a scenario opened: their activations in order, each
/// once; `-` for none.
pub fn activation_cell(seen: &[OverlayShown]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for s in seen {
        if !names.contains(&s.activation.as_str()) {
            names.push(&s.activation);
        }
    }
    if names.is_empty() {
        "-".to_owned()
    } else {
        names.join(", ")
    }
}

/// Why the overlays a scenario opened are not all `expected`, with what snip read of the
/// foreground; `None` when they are (or none was seen).
pub fn activation_problem(seen: &[OverlayShown], expected: &str) -> Option<String> {
    let wrong: Vec<&OverlayShown> = seen.iter().filter(|s| s.activation != expected).collect();
    let first = wrong.first()?;
    let count = if seen.len() > 1 {
        format!("{} of {} overlays", wrong.len(), seen.len())
    } else {
        "the overlay".to_owned()
    };
    let mut why = Vec::new();
    if let Some(q) = &first.quns {
        why.push(format!("quns {q}"));
    }
    match first.covers_monitor {
        Some(true) => why.push("the foreground window covered its monitor".to_owned()),
        Some(false) => why.push("the foreground window did not cover its monitor".to_owned()),
        None => {}
    }
    let why = if why.is_empty() {
        String::new()
    } else {
        format!(" ({})", why.join(", "))
    };
    Some(format!(
        "{count} opened {}, not {expected}{why}",
        first.activation
    ))
}

/// What [`transition_latency`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transitions {
    /// For each state change of the pointer, the time until a frame showed the new state.
    pub values: Vec<f64>,
    /// Changes no frame showed before a later state appeared (or at all).
    pub missed: usize,
    /// For each of `values`: when the state changed and the time of the frame that showed it
    /// (ms; filled by [`transition_response_latency`] only).
    pub shown: Vec<(f64, f64)>,
}

/// Latency of a highlight that jumps between states (the window under the pointer in
/// Window mode). `expected` lists when the pointer entered each state, in order; `shown`
/// the frames' present times and the state each shows (`None`: unrecognised). A change
/// counts as shown by the first frame at or after it that shows its state, unless a frame
/// showed a later change's state, after that change, first.
pub fn transition_latency(
    expected: &[(f64, usize)],
    shown: &[(f64, Option<usize>)],
) -> Transitions {
    let mut out = Transitions::default();
    for (j, &(t, state)) in expected.iter().enumerate() {
        let later = &expected[j + 1..];
        let mut found = None;
        for &(ft, fs) in shown.iter().filter(|(ft, _)| *ft >= t) {
            let Some(s) = fs else { continue };
            if s == state {
                found = Some(ft);
                break;
            }
            if later.iter().any(|&(lt, ls)| ls == s && lt <= ft) {
                break;
            }
        }
        match found {
            Some(ft) => out.values.push(ft - t),
            None => out.missed += 1,
        }
    }
    out
}

/// Latency of a Window-mode highlight whose bright span `(left, right)` either jumps at once
/// (with animations off) or glides on a spring towards the hovered window's span.
///
/// `targets` holds each state's target horizontal span (state `0` is the whole monitor strip;
/// states `1..` are the extra windows). `initial` is the state before `expected[0]`. A change
/// at `t` from `prev` to `state` counts as shown at the first frame at or after `t` where the
/// highlight either sits on `targets[state]` (within `tol`, or at least 95 % of the strip for
/// state `0`) or has moved by more than `tol` closer to `targets[state]` from its furthest
/// pre-response span without moving closer to `targets[prev]`, unless a later change responds
/// first.
pub fn transition_response_latency(
    expected: &[(f64, usize)],
    targets: &[(i32, i32)],
    shown: &[(f64, Option<(i32, i32)>)],
    initial: usize,
    tol: i32,
) -> Transitions {
    let span_dist = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs() + (a.1 - b.1).abs();
    let at_state = |span: (i32, i32), state: usize| -> bool {
        let Some(&target) = targets.get(state) else {
            return false;
        };
        if state == 0 {
            let full = target.1 - target.0;
            full > 0 && f64::from(span.1 - span.0) >= 0.95 * f64::from(full)
        } else {
            (span.0 - target.0).abs() <= tol && (span.1 - target.1).abs() <= tol
        }
    };

    let mut out = Transitions::default();
    for (j, &(t, state)) in expected.iter().enumerate() {
        let prev_state = if j == 0 { initial } else { expected[j - 1].1 };
        let Some(&target) = targets.get(state) else {
            out.missed += 1;
            continue;
        };
        let Some(&prev_target) = targets.get(prev_state) else {
            out.missed += 1;
            continue;
        };
        // Where the highlight stood just before the pointer entered `state`.
        let mut anchor = shown
            .iter()
            .rev()
            .find_map(|&(ft, s)| (ft < t).then_some(s).flatten())
            .unwrap_or(prev_target);
        let mut last_span = anchor;
        let later = &expected[j + 1..];
        let mut found = None;
        for &(ft, fs) in shown.iter().filter(|(ft, _)| *ft >= t) {
            let Some(span) = fs else { continue };
            let prev_dist_before = span_dist(last_span, prev_target);
            let prev_dist_now = span_dist(span, prev_target);
            let target_dist_anchor = span_dist(anchor, target);
            let target_dist_now = span_dist(span, target);

            let arrived = at_state(span, state);
            let moved_towards_target =
                target_dist_anchor - target_dist_now > tol && prev_dist_now >= prev_dist_before;
            if arrived || moved_towards_target {
                found = Some(ft);
                break;
            }
            // A frame after a later change that sits on (or clearly moves towards) that later
            // change's target means this change was skipped before the next took over.
            let superseded = later.iter().enumerate().any(|(k, &(lt, ls))| {
                if lt > ft || ls == state {
                    return false;
                }
                if at_state(span, ls) {
                    return true;
                }
                let Some(&later_target) = targets.get(ls) else {
                    return false;
                };
                let later_prev = if k == 0 { state } else { later[k - 1].1 };
                let Some(&later_prev_target) = targets.get(later_prev) else {
                    return false;
                };
                span_dist(last_span, later_target) - span_dist(span, later_target) > tol
                    && span_dist(span, later_prev_target) >= span_dist(last_span, later_prev_target)
            });
            if superseded {
                break;
            }
            if target_dist_now > target_dist_anchor {
                anchor = span;
            }
            last_span = span;
        }
        match found {
            Some(ft) => {
                out.values.push(ft - t);
                out.shown.push((t, ft));
            }
            None => out.missed += 1,
        }
    }
    out
}

/// Days from 1970-01-01 to the given civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The time stamp that starts a line of snip's log (`2026-11-22T10:15:30.123456Z ...`, UTC,
/// as `tracing-subscriber` writes it), in seconds since 1970; `None` for other lines.
pub fn log_time(line: &str) -> Option<f64> {
    let stamp = line.split_whitespace().next()?;
    let stamp = stamp.strip_suffix('Z')?;
    let (date, time) = stamp.split_once('T')?;
    let mut d = date.split('-').map(|s| s.parse::<i64>().ok());
    let (y, mo, da) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = match time.split_once('.') {
        Some((a, b)) => (a, b),
        None => (time, "0"),
    };
    let mut t = hms.split(':').map(|s| s.parse::<i64>().ok());
    let (h, mi, s) = (t.next()??, t.next()??, t.next()??);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&da) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let frac: f64 = format!("0.{frac}").parse().ok()?;
    let secs = days_from_civil(y, mo, da) * 86_400 + h * 3600 + mi * 60 + s;
    Some(secs as f64 + frac)
}

/// What snip's `overlay drag` log line says about one drag of the selection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragLog {
    /// The frames snip presented, over every monitor.
    pub frames: u32,
    /// The longest time between two of them.
    pub longest_gap_ms: f64,
    /// Of that longest gap, the time between the two frames' frame signals, when known:
    /// snip's own view of the compositor's pace.
    pub worst_gap_signal_ms: Option<f64>,
    /// The swap chains' frame statistics; `None` from a snip that does not log them.
    pub dxgi: Option<DxgiRefreshes>,
}

/// The refreshes of a drag as the swap chains' frame statistics counted them (snip's
/// `dxgi_*` fields; every monitor added up).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DxgiRefreshes {
    /// The refreshes counted.
    pub refreshes: u32,
    /// How many of them showed a new frame.
    pub new_frames: u32,
    /// How many showed none.
    pub missed: u32,
    /// The most refreshes one frame stayed on screen (1: none missed; 0: nothing counted).
    pub worst_gap: u32,
    /// Stretches left out because the pointer held still.
    pub pauses: u32,
    /// Samples without statistics.
    pub unavailable: u32,
    /// Samples whose counts went back.
    pub resets: u32,
}

/// The value of field `key` (`key=value`) in a line of snip's log.
fn log_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace()
        .find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
}

/// What a line of snip's log says about a drag; `None` for any other line.
pub fn drag_log(line: &str) -> Option<DragLog> {
    if !line.contains("overlay drag") {
        return None;
    }
    let num = |key: &str| log_field(line, key)?.parse::<u32>().ok();
    let dxgi = (|| {
        Some(DxgiRefreshes {
            refreshes: num("dxgi_refreshes")?,
            new_frames: num("dxgi_new_frames")?,
            missed: num("dxgi_missed")?,
            worst_gap: num("dxgi_worst_gap")?,
            pauses: num("dxgi_pauses")?,
            unavailable: num("dxgi_unavailable")?,
            resets: num("dxgi_resets")?,
        })
    })();
    Some(DragLog {
        frames: num("frames")?,
        longest_gap_ms: log_field(line, "longest_gap_ms")?.parse().ok()?,
        worst_gap_signal_ms: log_field(line, "worst_gap_signal_ms").and_then(|v| v.parse().ok()),
        dxgi,
    })
}

/// What the button held during a traced frame did: the trace's `kind` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceKind {
    /// A drag of the selection: a new one, a resize, a move. Every frame of a file without
    /// the column (snip traced only these then).
    Select,
    /// A quick markup tool's stroke or drag, its toolbar or a flyout.
    Markup,
    /// Any other press on the overlay: the capture bar, a QR chip.
    Other,
    /// No button held: a hover blend, a move of the colour picker, the highlight, an
    /// animation (traced since 2026-12-11).
    Free,
}

impl TraceKind {
    /// The kind a `kind` field names; `None` for a word this reader does not know.
    pub fn parse(word: &str) -> Option<TraceKind> {
        match word {
            "select" => Some(TraceKind::Select),
            "markup" => Some(TraceKind::Markup),
            "other" => Some(TraceKind::Other),
            "free" => Some(TraceKind::Free),
            _ => None,
        }
    }
}

/// One frame of snip's frame trace (`SNIP_FRAME_TRACE`; the columns are snip-core's
/// `frame_trace`), the columns the cross-check reads. Times are raw QueryPerformanceCounter
/// ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceRow {
    /// The overlay window (one per monitor): its own swap chain.
    pub window: usize,
    /// What the button held did.
    pub kind: TraceKind,
    /// When the frame's paint began.
    pub paint_start_qpc: i64,
    /// When the marks layer's present returned, if known.
    pub present_done_qpc: Option<i64>,
    /// The swap chain's number of the frame's present, as `present_count` numbers them.
    pub present_id: Option<u32>,
    /// The swap chain's statistics sampled after the frame, when it had them.
    pub sample: Option<TraceSample>,
    /// When the layers' commit returned, if the frame committed.
    pub commit_done_qpc: Option<i64>,
    /// The frame brought a highlight other than the one shown (`highlight` 1).
    pub highlight: bool,
    /// The frame presented nothing: its commit of the compositor's layers alone carried it
    /// (`layers_only` 1). Such frames share no present with the swap chain's.
    pub layers_only: bool,
}

/// A swap chain's frame statistics as the trace sampled them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TraceSample {
    /// The last present shown, numbered as the swap chain numbers its presents.
    pub present_count: u32,
    /// The refresh it was shown at, a running count as `sync_refresh_count`.
    pub present_refresh_count: u32,
    /// The last refresh sampled.
    pub sync_refresh_count: u32,
    /// When that refresh was (ticks).
    pub sync_qpc: i64,
}

/// One overlay session of the trace: its rows, in the order snip wrote them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceSession {
    /// Ticks a second of the session's clock.
    pub qpc_freq: i64,
    /// The session's traced frames, every window's.
    pub rows: Vec<TraceRow>,
}

/// Which overlay submission stream carries the visual change a scenario measures, so PC
/// stall checks ([`snip_kept_pace`]) require evidence from the affected animation's own
/// frames rather than pooling unrelated commits and swap-chain presents by window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationStream {
    /// The `marks` swap chain (`!layers_only`): selection drags, bar/menu hovers, picker.
    Marks,
    /// Quick-markup underlay commits (`layers_only && kind == TraceKind::Markup`): pen,
    /// line, and blur strokes.
    MarkupUnderlay,
    /// Compositor-driven hover highlight layer commits (`kind == TraceKind::Free` with a
    /// layer commit): zone-line and dim-bands flights in zones/window sweeps.
    HoverLayers,
}

/// A traced frame on the analysis' clock (ms), for [`snip_on_time`], [`snip_kept_pace`],
/// [`nothing_due`] and [`trace_context`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TracedFrame {
    /// When the frame was handed to the compositor (its present's return, or its commit's
    /// return for a `layers_only` frame; when its paint began, if neither is known).
    pub at: f64,
    /// Its present's number and when that present returned, when both are known.
    pub present: Option<(u32, f64)>,
    /// When its compositor commit returned for a layer-stream frame (underlay ink,
    /// zone-line flight); `None` for swap-chain frames.
    pub commit: Option<f64>,
    /// Whether this frame brought a new highlight target (`TraceRow::highlight`).
    pub highlight: bool,
    /// Its swap chain's statistics, with the refresh's time in ms.
    pub shown: Option<TracedShown>,
}

impl TracedFrame {
    /// When this frame was handed to the compositor: its swap-chain present's return, or
    /// its commit's return for a `layers_only` frame. `None` when neither returned.
    pub fn handed(&self) -> Option<f64> {
        self.present.map(|p| p.1).or(self.commit)
    }
}

/// [`TraceSample`] with its time in ms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TracedShown {
    /// As [`TraceSample::present_count`].
    pub present_count: u32,
    /// As [`TraceSample::present_refresh_count`].
    pub present_refresh_count: u32,
    /// As [`TraceSample::sync_refresh_count`].
    pub sync_refresh_count: u32,
    /// [`TraceSample::sync_qpc`] in ms.
    pub sync_at: f64,
}

/// One of snip's traced frames as [`crossing_shown_by_trace`] reads it, times in ms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FacetFrame {
    /// Its overlay window.
    pub window: usize,
    /// When its paint (or, for a frame of the layers alone, its commit) began.
    pub start: f64,
    /// When it was handed to the compositor: the later of its present's and its commit's
    /// return (its start when neither is known).
    pub done: f64,
    /// It brought a new highlight.
    pub highlight: bool,
}

impl TraceSession {
    /// Every traced frame of the session, frames of the layers alone included, in the order
    /// snip wrote them, times converted to ms by `ms`.
    pub fn facet_frames(&self, ms: impl Fn(i64) -> f64) -> Vec<FacetFrame> {
        self.rows
            .iter()
            .map(|r| {
                let start = ms(r.paint_start_qpc);
                let done = [r.present_done_qpc, r.commit_done_qpc]
                    .into_iter()
                    .flatten()
                    .map(&ms)
                    .fold(start, f64::max);
                FacetFrame {
                    window: r.window,
                    start,
                    done,
                    highlight: r.highlight,
                }
            })
            .collect()
    }

    /// The session's frames for one [`AnimationStream`] per overlay window (in window order),
    /// times converted to ms by `ms`. Layer-stream frames (`MarkupUnderlay`, `HoverLayers`)
    /// carry only their commit return (`commit`) and no swap-chain `present` or `shown`, so
    /// they vouch only for that animation's pace in [`snip_kept_pace`] (and quiet spells in
    /// [`nothing_due`] for `HoverLayers`) without ever vouching in [`snip_on_time`] or
    /// bridging another animation's missed frames.
    pub fn stream_frames(
        &self,
        stream: AnimationStream,
        ms: impl Fn(i64) -> f64,
    ) -> Vec<Vec<TracedFrame>> {
        let mut out: Vec<Vec<TracedFrame>> = Vec::new();
        for r in &self.rows {
            let frame = match stream {
                AnimationStream::Marks => {
                    if r.layers_only {
                        continue;
                    }
                    TracedFrame {
                        at: ms(r.present_done_qpc.unwrap_or(r.paint_start_qpc)),
                        present: r.present_id.zip(r.present_done_qpc.map(&ms)),
                        commit: None,
                        highlight: r.highlight,
                        shown: r.sample.map(|s| TracedShown {
                            present_count: s.present_count,
                            present_refresh_count: s.present_refresh_count,
                            sync_refresh_count: s.sync_refresh_count,
                            sync_at: ms(s.sync_qpc),
                        }),
                    }
                }
                AnimationStream::MarkupUnderlay => {
                    if !(r.layers_only && r.kind == TraceKind::Markup) {
                        continue;
                    }
                    TracedFrame {
                        at: ms(r.commit_done_qpc.unwrap_or(r.paint_start_qpc)),
                        present: None,
                        commit: r.commit_done_qpc.map(&ms),
                        highlight: r.highlight,
                        shown: None,
                    }
                }
                AnimationStream::HoverLayers => {
                    if !(r.kind == TraceKind::Free
                        && (r.layers_only || r.commit_done_qpc.is_some()))
                    {
                        continue;
                    }
                    TracedFrame {
                        at: ms(r.commit_done_qpc.unwrap_or(r.paint_start_qpc)),
                        present: None,
                        commit: r.commit_done_qpc.map(&ms),
                        highlight: r.highlight,
                        shown: None,
                    }
                }
            };
            if out.len() <= r.window {
                out.resize_with(r.window + 1, Vec::new);
            }
            out[r.window].push(frame);
        }
        out.retain(|c| !c.is_empty());
        out
    }

    /// The session's frames per swap chain (one per window, in window order), times
    /// converted to ms by `ms`. Every kind of a window's frames goes in its chain: they
    /// share its marks layer's swap chain and the numbering of its presents. Frames of the
    /// compositor's layers alone ([`TraceRow::layers_only`]) do not: they present nothing.
    pub fn chains(&self, ms: impl Fn(i64) -> f64) -> Vec<Vec<TracedFrame>> {
        self.stream_frames(AnimationStream::Marks, ms)
    }
}

/// The sessions of a frame trace file's text. The column line names the columns; without
/// it (or without a column the cross-check reads) nothing is read. Without a `kind` column
/// (an older file) every row is [`TraceKind::Select`]. A line that does not parse is left
/// out, and so is one of a kind this reader does not know (a window that is not the
/// overlay's must not vouch for it); so are rows before the first `# session` line.
pub fn frame_trace(text: &str) -> Vec<TraceSession> {
    let mut lines = text.lines();
    let Some(header) = lines.next() else {
        return Vec::new();
    };
    let names: Vec<&str> = header.trim().split(',').collect();
    let col = |name: &str| names.iter().position(|n| *n == name);
    let (
        Some(window),
        Some(paint),
        Some(present),
        Some(id),
        Some(count),
        Some(refresh),
        Some(sync_count),
        Some(sync_qpc),
    ) = (
        col("window"),
        col("paint_start_qpc"),
        col("present_done_qpc"),
        col("present_id"),
        col("present_count"),
        col("present_refresh_count"),
        col("sync_refresh_count"),
        col("sync_qpc"),
    )
    else {
        return Vec::new();
    };
    let kind = col("kind");
    // Columns of newer files, empty (unknown, 0) in older ones.
    let commit = col("commit_done_qpc");
    let highlight = col("highlight");
    let layers_only = col("layers_only");
    let flag = |f: &[&str], c: Option<usize>| c.is_some_and(|c| f[c] == "1");
    let mut out: Vec<TraceSession> = Vec::new();
    for line in lines {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('#') {
            if let Some(f) = log_field(rest, "qpc_freq").and_then(|v| v.parse().ok()) {
                out.push(TraceSession {
                    qpc_freq: f,
                    rows: Vec::new(),
                });
            }
            continue;
        }
        let Some(session) = out.last_mut() else {
            continue;
        };
        let f: Vec<&str> = line.split(',').collect();
        if f.len() != names.len() {
            continue;
        }
        let (Ok(w), Ok(p)) = (f[window].parse(), f[paint].parse()) else {
            continue;
        };
        let Some(kind) = kind.map_or(Some(TraceKind::Select), |k| TraceKind::parse(f[k])) else {
            continue;
        };
        let sample = (|| {
            Some(TraceSample {
                present_count: f[count].parse().ok()?,
                present_refresh_count: f[refresh].parse().ok()?,
                sync_refresh_count: f[sync_count].parse().ok()?,
                sync_qpc: f[sync_qpc].parse().ok()?,
            })
        })();
        session.rows.push(TraceRow {
            window: w,
            kind,
            paint_start_qpc: p,
            present_done_qpc: f[present].parse().ok(),
            present_id: f[id].parse().ok(),
            sample,
            commit_done_qpc: commit.and_then(|c| f[c].parse().ok()),
            highlight: flag(&f, highlight),
            layers_only: flag(&f, layers_only),
        });
    }
    out
}

/// How long before a later frame of snip's, ms, its frame for a crossing must have been
/// handed to the compositor for [`crossing_shown_by_trace`] to count it taken by the
/// compositor's frame that later one went out on: snip wakes for that frame a little after
/// the compositor's own clock. On a 240 Hz screen (`fix-sweep3`, 208 crossings) a frame
/// handed over 0.15 ms or more before snip's next frame began was always shown with it,
/// one 0.02 to 0.04 ms before never: the compositor's frame after took it.
pub const CROSSING_HANDED_MARGIN_MS: f64 = 0.5;
/// How far before the pointer's crossing, ms, snip's frame for it may begin: the crossing
/// is timed when the move's `SendInput` call returned, and snip may take the move sooner.
const CROSSING_EARLY_MS: f64 = 1.0;
/// The least time between two of the compositor's presents, in refreshes, for
/// [`crossing_shown_by_trace`]: one a refresh, less the recorder's stamp jitter.
const PRESENT_SPACING: f64 = 0.9;

/// When the window sweep's highlight change at `crossing` (ms) was shown, judged from snip's
/// frame trace, where the recorder's frame that first shows it (`frame`, ms, after the one
/// at `prev`) merged `merged` presents: Windows showed that many frames between the two and
/// the recorder fetched only the last, so the change may have been on screen a refresh or
/// more before the recorder's stamp. `None` (the recorder's time stands) unless all of:
///
/// - `merged` is at least 2, and the span from `prev` to `frame` is `merged` refreshes
///   (`refresh`, ms) long, rounded: a present at every refresh of it, which the analysis
///   places evenly over the span, as it splits a late gap closed by a merged frame;
/// - snip's trace (`facet`, its frames in order) has the frame that brought the new
///   highlight, begun from 1 ms before `crossing` and before `frame`, and a later frame of
///   the same window, the first begun at least [`CROSSING_HANDED_MARGIN_MS`] after the first
///   was handed to the compositor (its present or commit returned): the compositor's frame
///   that later one went out on took the crossing's (where snip's very next frame began
///   sooner, the crossing's may have missed the compositor's frame it went out on, so the
///   one after counts);
/// - one of the span's presents before `frame` comes at or after that later frame's start.
///
/// Then the change counts as shown at the first such present. It is never earlier than snip
/// handed the frame over, nor than the compositor's next frame after that: a frame snip
/// handed over late moves it just as late, so it hides no late frame of snip's.
///
/// Where the span is longer than its presents (the screen stood still before the crossing:
/// the first crossing of a sweep, whose first recorded frame is the one that shows it, with
/// `prev` the recording's start, since the recorder takes every waiting frame then), the
/// change is judged instead when snip's trace shows no frame of snip's handed over within
/// the span before the crossing's: then every one of the `merged` presents came at or after
/// the compositor's frame that took the crossing's (the later frame's start, as above), and,
/// a present coming at least [`PRESENT_SPACING`] refreshes after the one before, the first
/// came no later than `merged - 1` such steps before `frame`. It counts as shown then (the
/// latest it can have been), and only when that is not before the later frame's start.
pub fn crossing_shown_by_trace(
    crossing: f64,
    (prev, frame, merged): (f64, f64, u32),
    facet: &[FacetFrame],
    refresh: f64,
) -> Option<f64> {
    let span = frame - prev;
    if merged < 2 || !(refresh > 0.0 && span > 0.0) {
        return None;
    }
    let covered = (span / refresh).round() as u32 == merged;
    let (i, h) = facet
        .iter()
        .enumerate()
        .find(|(_, f)| f.highlight && f.start >= crossing - CROSSING_EARLY_MS)?;
    if h.start >= frame {
        return None;
    }
    let next = facet[i + 1..]
        .iter()
        .find(|f| f.window == h.window && f.start >= h.done + CROSSING_HANDED_MARGIN_MS)?;
    if covered {
        let step = span / f64::from(merged);
        return (1..merged)
            .map(|k| prev + step * f64::from(k))
            .find(|&at| at >= next.start);
    }
    let still = !facet[..i].iter().any(|f| f.done > prev);
    let first = frame - f64::from(merged - 1) * PRESENT_SPACING * refresh;
    (still && first >= next.start).then_some(first)
}

/// How far around a late gap, in refreshes, a swap chain's traced frames make it one the
/// gap concerns, and its refresh samples are checked for count jumps.
const TRACE_NEAR: f64 = 8.0;
/// How far past each end of a late gap, in refreshes, snip's presents must be accounted
/// for: the recorder's stamps and the swap chains' refresh times may lie up to a refresh
/// apart.
const TRACE_MARGIN: f64 = 1.0;
/// How far the trace's own refresh interval may stray from the analysis' and be trusted.
const TRACE_PERIOD_TOL: f64 = 0.1;

/// Whether snip's frame trace vouches that the late gap from `a` to `b` (ms, the recorder's
/// frame times) is the recorder's alone: snip's presents across it were each shown at the
/// refresh their own spacing allows, and came no further apart than the input allows,
/// `steps` refreshes ([`input_refreshes`]; 1 with a move at least once per refresh).
///
/// `chains` holds one swap chain's traced frames each, in order. A chain concerns the gap
/// when one of its frames lies within [`TRACE_NEAR`] refreshes (`refresh`, ms) of it. True
/// only if some chain concerns it and every chain that does is on time across the span:
/// the refreshes from [`TRACE_MARGIN`] refresh before `a` to as far after `b`. Its presents,
/// in the order the swap chain numbers them, from the last one shown before the span to the
/// first shown at or after its end, must each be traced (no number missing) and known to
/// have been shown (a present reported as never shown is not); and each after the first,
/// with `d` the time between its present and the one before, in refreshes rounded (at
/// least 1), has `d` at most `steps` and was shown exactly `d` refreshes after the one
/// before. So each refresh of the span showed a new present or one the spacing explains
/// (nothing new had come yet), and no present was shown later than its own present time
/// allows. Not when unsure, so false also where a chain's statistics cannot be trusted:
///
/// - its refresh interval, measured between its samples (the median of consecutive
///   samples' time over refreshes), strays more than 10 % from `refresh`;
/// - its samples near the gap do not reach from `a` to `b`, or two of them disagree on the
///   refreshes between them by half a refresh or more (a refresh count that jumped);
/// - its samples give a present two different refreshes.
pub fn snip_on_time(
    chains: &[Vec<TracedFrame>],
    (a, b): (f64, f64),
    refresh: f64,
    steps: u32,
) -> bool {
    if !(refresh.is_finite() && refresh > 0.0 && b > a) {
        return false;
    }
    let (from, to) = (a - TRACE_NEAR * refresh, b + TRACE_NEAR * refresh);
    let mut concerned = false;
    for chain in chains {
        if !chain.iter().any(|f| f.at >= from && f.at <= to) {
            continue;
        }
        concerned = true;
        if !chain_on_time(chain, (a, b), refresh, i64::from(steps.max(1))) {
            return false;
        }
    }
    concerned
}

/// [`snip_on_time`] for one swap chain that concerns the gap.
fn chain_on_time(chain: &[TracedFrame], (a, b): (f64, f64), refresh: f64, steps: i64) -> bool {
    let mut syncs: Vec<(i64, f64)> = chain
        .iter()
        .filter_map(|f| f.shown)
        .map(|s| (i64::from(s.sync_refresh_count), s.sync_at))
        .collect();
    syncs.sort_by(|x, y| x.1.total_cmp(&y.1));
    // The same refresh sampled twice says nothing new.
    syncs.dedup_by(|y, x| y.0 == x.0 && (y.1 - x.1).abs() < 0.25 * refresh);
    let period = median(
        syncs
            .windows(2)
            .filter(|w| w[1].0 > w[0].0)
            .map(|w| (w[1].1 - w[0].1) / (w[1].0 - w[0].0) as f64),
    );
    if !(period > 0.0 && (period / refresh - 1.0).abs() <= TRACE_PERIOD_TOL) {
        return false;
    }
    let (from, to) = (a - TRACE_NEAR * refresh, b + TRACE_NEAR * refresh);
    let near: Vec<(i64, f64)> = syncs
        .iter()
        .copied()
        .filter(|s| s.1 >= from && s.1 <= to)
        .collect();
    let (Some(first), Some(last)) = (near.first(), near.last()) else {
        return false;
    };
    if first.1 > a || last.1 < b {
        return false;
    }
    let jumped = near.windows(2).any(|w| {
        let between = (w[1].1 - w[0].1) / period;
        (between - (w[1].0 - w[0].0) as f64).abs() >= 0.5
    });
    if jumped {
        return false;
    }
    // Refresh counts from times, by the sample nearest the gap's start.
    let Some(&(c0, t0)) = near
        .iter()
        .min_by(|x, y| (x.1 - a).abs().total_cmp(&(y.1 - a).abs()))
    else {
        return false;
    };
    let lo = c0 + ((a - TRACE_MARGIN * period - t0) / period).ceil() as i64;
    let hi = c0 + ((b + TRACE_MARGIN * period - t0) / period).floor() as i64;
    if hi < lo {
        return false;
    }
    let shown_at = shown_refreshes(chain);
    // The traced presents in the swap chain's order: number, when it returned, and the
    // refresh it was shown at if known.
    let mut presents: Vec<(u32, f64, Option<i64>)> = chain
        .iter()
        .filter_map(|f| f.present)
        .map(|(id, at)| (id, at, shown_at.get(&id).copied().flatten()))
        .collect();
    presents.sort_by_key(|p| p.0);
    presents.dedup_by_key(|p| p.0);
    // From the last present shown before the span to the first shown at or after its end.
    let Some(start) = presents.iter().rposition(|p| p.2.is_some_and(|r| r < lo)) else {
        return false;
    };
    let Some(end) = presents[start + 1..]
        .iter()
        .position(|p| p.2.is_some_and(|r| r >= hi))
        .map(|k| start + 1 + k)
    else {
        return false;
    };
    presents[start..=end].windows(2).all(|w| {
        let ((id0, at0, r0), (id1, at1, r1)) = (w[0], w[1]);
        let (Some(r0), Some(r1)) = (r0, r1) else {
            return false;
        };
        let d = (((at1 - at0) / period).round() as i64).max(1);
        id1.wrapping_sub(id0) == 1 && d <= steps && r1 - r0 == d
    })
}

/// The refresh each present of `chain` was shown at, by its number, as its samples say;
/// `None` where two samples disagree.
fn shown_refreshes(chain: &[TracedFrame]) -> std::collections::HashMap<u32, Option<i64>> {
    let mut shown_at = std::collections::HashMap::new();
    for s in chain.iter().filter_map(|f| f.shown) {
        let r = i64::from(s.present_refresh_count);
        let known = shown_at.entry(s.present_count).or_insert(Some(r));
        if *known != Some(r) {
            *known = None;
        }
    }
    shown_at
}

/// How far around a gap [`trace_context`] lists snip's presents, in refreshes: the one
/// before and the one after, not the next.
const CONTEXT_SPAN: f64 = 1.5;

/// What snip's frame trace shows around the gap from `a` to `b` (ms), for the report's line
/// on a late frame that counts: on each swap chain with a present from [`CONTEXT_SPAN`]
/// refreshes before `a` to as many after `b`, those presents as `time rN`, when the present returned and
/// the refresh it was shown at, counted from the first one shown (`r?`: no sample says).
/// A present missing, or two a refresh apart shown two apart, tells snip's lateness from
/// the compositor's. `None` when no chain has a present there.
pub fn trace_context(
    chains: &[Vec<TracedFrame>],
    (a, b): (f64, f64),
    refresh: f64,
) -> Option<String> {
    let (from, to) = (a - CONTEXT_SPAN * refresh, b + CONTEXT_SPAN * refresh);
    let mut parts = Vec::new();
    for (k, chain) in chains.iter().enumerate() {
        let shown_at = shown_refreshes(chain);
        let mut presents: Vec<(u32, f64)> = chain
            .iter()
            .filter_map(|f| f.present)
            .filter(|p| p.1 >= from && p.1 <= to)
            .collect();
        presents.sort_by_key(|p| p.0);
        presents.dedup_by_key(|p| p.0);
        if !presents.is_empty() {
            let refreshes: Vec<Option<i64>> = presents
                .iter()
                .map(|p| shown_at.get(&p.0).copied().flatten())
                .collect();
            let base = refreshes.iter().flatten().min().copied();
            let list: Vec<String> = presents
                .iter()
                .zip(&refreshes)
                .map(|(p, r)| match (r, base) {
                    (Some(r), Some(base)) => format!("{:.1} r{}", p.1, r - base),
                    _ => format!("{:.1} r?", p.1),
                })
                .collect();
            parts.push(format!("chain {k}: {}", list.join(", ")));
        }
        let mut commits: Vec<f64> = chain
            .iter()
            .filter_map(|f| f.commit)
            .filter(|&t| t >= from && t <= to)
            .collect();
        commits.sort_by(f64::total_cmp);
        if !commits.is_empty() {
            let list: Vec<String> = commits.iter().map(|t| format!("{t:.1}")).collect();
            parts.push(format!("layers {k}: {}", list.join(", ")));
        }
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// The positions a pointer passes moving at a steady `speed` (pixels per second) from `a`
/// to `b`, `rate` per second (1000: one per millisecond, as most mice report; 8000: a
/// gaming mouse's), `b` last. `a` itself is not included. At a high rate and a low speed
/// neighbours may repeat a position.
pub fn steady_path(a: (i32, i32), b: (i32, i32), speed: f64, rate: f64) -> Vec<(i32, i32)> {
    let (dx, dy) = (f64::from(b.0 - a.0), f64::from(b.1 - a.1));
    let n = (dx.hypot(dy) / speed.max(1.0) * rate.max(1.0))
        .ceil()
        .max(1.0) as u32;
    (1..=n)
        .map(|i| {
            let f = f64::from(i) / f64::from(n);
            (a.0 + (dx * f).round() as i32, a.1 + (dy * f).round() as i32)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_stamp_with_every_refresh_filled_is_not_counted() {
        // Two late gaps after the start: frame 5's is stamp jitter alone (frame 4 was moved
        // a slot, no refresh missed), frame 9's left a refresh empty.
        let mut p = Pacing {
            late_after: 2,
            late_after_at: vec![5, 9],
            ..Pacing::default()
        };
        let grid = Grid {
            missed_at: vec![(9, 1)],
            jitter_at: vec![4],
            ..Grid::default()
        };
        assert!(grid.jitter_only(5) && !grid.jitter_only(9));
        assert_eq!(p.excuse_jitter(&grid), 1);
        assert_eq!(
            (p.late_after, p.excused, p.late_after_at.clone()),
            (1, 1, vec![9])
        );
        assert!(!p.passes());
    }

    #[test]
    fn a_crossing_the_recorder_merged_is_judged_from_the_commit_it_followed() {
        // `cargo xtask smooth`, window sweep fast, 2026-12-13 (`fix-sweep2-runs/p1`): the
        // pointer crossed at 580.22 ms, snip committed the new highlight at 580.33 and its
        // next frame (the compositor's tick) began at 583.20; the recorder's frame at
        // 579.85 still showed the old one, its next, at 588.39, merged 2 presents.
        let f = |start: f64, done: f64, highlight: bool| FacetFrame {
            window: 0,
            start,
            done,
            highlight,
        };
        let r = 4.1667;
        let facet = [
            f(578.99, 579.00, false),
            f(580.30, 580.33, true),
            f(583.20, 583.21, false),
            f(587.31, 587.32, false),
        ];
        let at = crossing_shown_by_trace(580.22, (579.85, 588.39, 2), &facet, r).unwrap();
        assert!((at - 584.12).abs() < 0.01, "{at}");
        // The recorder fetched every present: its time stands.
        assert_eq!(
            crossing_shown_by_trace(580.22, (579.85, 588.39, 1), &facet, r),
            None
        );
        // snip handed its frame over only after its next frame's tick (late): the merged
        // present before the stamp came too early to be its, so the stamp stands.
        let late = [
            f(578.99, 579.00, false),
            f(583.40, 583.45, true),
            f(587.31, 587.32, false),
        ];
        assert_eq!(
            crossing_shown_by_trace(580.22, (579.85, 588.39, 2), &late, r),
            None
        );
        // Handed over too close to the next tick to be sure the compositor's frame took it,
        // and no later frame of snip's to judge from.
        let close = [f(580.30, 582.90, true), f(583.20, 583.21, false)];
        assert_eq!(
            crossing_shown_by_trace(580.22, (579.85, 588.39, 2), &close, r),
            None
        );
        // A long span with snip's frames in it before the crossing's: they may have made
        // the merged presents, so the stamp stands.
        assert_eq!(
            crossing_shown_by_trace(580.22, (500.0, 588.39, 2), &facet, r),
            None
        );
        // The first crossing of a sweep: the screen stood still since the recording began
        // (time 0), so both merged presents came from the compositor's frame at 583.20 on,
        // the first no later than a present's least spacing before the stamp.
        let first = &facet[1..];
        let at = crossing_shown_by_trace(580.22, (0.0, 588.39, 2), first, r).unwrap();
        assert!((at - (588.39 - 0.9 * r)).abs() < 0.01, "{at}");
        // Three merged presents cannot all have come after 583.20 by then: not judged.
        assert_eq!(
            crossing_shown_by_trace(580.22, (0.0, 588.39, 3), first, r),
            None
        );
    }

    #[test]
    fn a_crossing_handed_over_just_before_the_next_tick_is_judged_from_the_frame_after() {
        // `fix-sweep3-runs/p9`, window sweep slow: the pointer crossed at 3019.15 ms, snip
        // handed the new highlight over at 3019.25, 0.03 ms before its next frame's tick
        // (3019.28): too close for that compositor frame, which missed it; the one at
        // 3023.45 took it (recorded 5.4 ms). In `final-short/now-smooth-2` the same, with the
        // recorder merging that present into the next: 9.7 ms, the sweep's first crossing.
        let f = |start: f64, done: f64, highlight: bool| FacetFrame {
            window: 0,
            start,
            done,
            highlight,
        };
        let r = 4.1667;
        let facet = [
            f(3019.23, 3019.25, true),
            f(3019.28, 3019.28, false),
            f(3023.45, 3023.46, false),
            f(3027.57, 3027.57, false),
        ];
        // The screen stood still before: the first of the 2 merged presents came no later
        // than a present's least spacing before the stamp, after 3023.45.
        let stamp = 3028.85;
        let at = crossing_shown_by_trace(3019.15, (0.0, stamp, 2), &facet, r).unwrap();
        assert!((at - (stamp - 0.9 * r)).abs() < 0.01, "{at}");
        // Never before the frame that surely took it: a stamp too early for that is not judged.
        assert_eq!(
            crossing_shown_by_trace(3019.15, (0.0, 3026.0, 2), &facet, r),
            None
        );
        // A present at every refresh: the first at or after 3023.45 counts.
        let at = crossing_shown_by_trace(3019.15, (3020.52, 3028.85, 2), &facet, r).unwrap();
        assert!((at - 3024.685).abs() < 0.01, "{at}");
    }

    #[test]
    fn frames_of_the_layers_alone_are_read_but_vouch_for_no_swap_chain() {
        let text = format!(
            "{TRACE_COLUMNS},kind,marks_begun_qpc,marks_painted_qpc,highlight,layers_only\n\
             # session qpc_freq={TRACE_FREQ}\n\
             0,0,1000,,,0,,1000,1200,,7,6,500,500,990,,free,,,0,0\n\
             0,1,,,,0,,2000,,2050,,6,500,500,990,,free,,,1,1\n"
        );
        let sessions = frame_trace(&text);
        let ms = |q: i64| q as f64 * 1000.0 / TRACE_FREQ as f64;
        let frames = sessions[0].facet_frames(ms);
        assert_eq!(frames.len(), 2);
        assert!(frames[1].highlight && !frames[0].highlight);
        assert!((frames[1].done - 0.205).abs() < 1e-9);
        let chains = sessions[0].chains(ms);
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].len(), 1);
    }

    /// snip's trace column line, as snip-core's `frame_trace` writes it.
    const TRACE_COLUMNS: &str = "window,frame,signal_qpc,guard_next_vblank_qpc,\
        guard_check_qpc,guard_waited,guard_until_qpc,paint_start_qpc,present_done_qpc,\
        commit_done_qpc,present_id,present_count,present_refresh_count,sync_refresh_count,\
        sync_qpc,comp_next_frame_qpc";
    /// A 10 MHz clock and a 240 Hz display: ticks a refresh.
    const TRACE_FREQ: i64 = 10_000_000;
    const TRACE_PERIOD: i64 = 41_667;

    /// How a synthetic trace goes ([`trace_text`]).
    #[derive(Clone, Copy, Default)]
    struct Drag {
        /// Refreshes between two presents: 1 with a move every refresh, 2 for a 125 Hz
        /// mouse on a 240 Hz display (0 counts as 1).
        every: u32,
        /// The frame whose present was shown a refresh later than its spacing allows.
        late: Option<u32>,
        /// The frame whose present is never reported shown.
        never: Option<u32>,
        /// The frame from which on the sampled refresh count is one too high (the count
        /// jumped by two in one refresh).
        jump: Option<u32>,
    }

    /// One session of drag frames on window 0 over 60 refreshes: frame `j` presented 1 ms
    /// after refresh `every * j` (count 5000 + that) and shown at the next. Each frame's
    /// sample, taken right after its present, names the last present shown by then.
    fn trace_text(d: Drag) -> String {
        let every = d.every.max(1);
        let shown = |m: u32| 5000 + every * m + 1 + u32::from(d.late == Some(m));
        let mut t = format!("{TRACE_COLUMNS}\n# session qpc_freq={TRACE_FREQ}\n");
        for j in 0..60 / every {
            let refresh = i64::from(every * j) * TRACE_PERIOD;
            let at = refresh + 10_000;
            let now = 5000 + every * j;
            let (pc, prc) = (0..j)
                .rev()
                .find(|&m| d.never != Some(m) && shown(m) <= now)
                .map_or((99, 5000), |m| (100 + m, shown(m)));
            let sync = now + u32::from(d.jump.is_some_and(|k| j >= k));
            t.push_str(&format!(
                "0,{j},{at},,,0,,{at},{},,{},{pc},{prc},{sync},{refresh},\n",
                at + 200,
                100 + j
            ));
        }
        t
    }

    /// [`trace_text`] as snip writes it now, with the `kind` column last: `kind(j)` for
    /// frame `j`.
    fn with_kind(text: &str, kind: impl Fn(usize) -> &'static str) -> String {
        let mut out = String::new();
        let mut j = 0;
        for line in text.lines() {
            out.push_str(line);
            if line == TRACE_COLUMNS {
                out.push_str(",kind");
            } else if !line.starts_with('#') {
                out.push(',');
                out.push_str(kind(j));
                j += 1;
            }
            out.push('\n');
        }
        out
    }

    fn chains_of(text: &str) -> Vec<Vec<TracedFrame>> {
        frame_trace(text)
            .iter()
            .flat_map(|s| s.chains(|q| q as f64 * 1000.0 / TRACE_FREQ as f64))
            .collect()
    }

    fn trace_chains(d: Drag) -> Vec<Vec<TracedFrame>> {
        chains_of(&trace_text(d))
    }

    /// A refresh of the synthetic traces, in ms.
    fn trace_period() -> f64 {
        TRACE_PERIOD as f64 * 1000.0 / TRACE_FREQ as f64
    }

    #[test]
    fn a_counted_late_frame_lists_snips_presents_around_it_and_the_refresh_each_showed_on() {
        let p = trace_period();
        // Frame 11's present shown a refresh late, as the synthetic trace makes it.
        let chains = trace_chains(Drag {
            late: Some(11),
            ..Drag::default()
        });
        let at = |j: u32| {
            chains[0][j as usize]
                .present
                .map(|x| x.1)
                .unwrap_or_default()
        };
        let line = trace_context(&chains, (at(10), at(11)), p).unwrap_or_default();
        // Frames 9 to 12, one present a refresh: frame 11's was never sampled shown (frame
        // 12's overtook it), and frame 12's came two refreshes after frame 10's.
        assert_eq!(
            line,
            format!(
                "chain 0: {:.1} r0, {:.1} r1, {:.1} r?, {:.1} r3",
                at(9),
                at(10),
                at(11),
                at(12)
            )
        );
        // Nothing traced near the gap: nothing to say.
        assert_eq!(trace_context(&chains, (900.0, 905.0), p), None);
    }

    #[test]
    fn a_late_frame_in_a_stall_of_the_pc_is_not_counted_when_snip_kept_its_pace() {
        let p = trace_period();
        // Presents 1 ms after each refresh; `hole` leaves out the presents in that range.
        let chain = |hole: Option<(u32, u32)>| {
            let frames: Vec<TracedFrame> = (0..60u32)
                .filter(|j| hole.is_none_or(|(s, e)| *j < s || *j > e))
                .map(|j| {
                    let at = f64::from(j) * p + 1.0;
                    TracedFrame {
                        at,
                        present: Some((100 + j, at)),
                        commit: None,
                        highlight: false,
                        shown: None,
                    }
                })
                .collect();
            vec![frames]
        };
        // Frames 0..=20 at 1 ms past each refresh; frame 11 late by a refresh.
        let times: Vec<f64> = (0..=20u32)
            .map(|j| f64::from(j) * p + 1.5 + if j >= 11 { p } else { 0.0 })
            .collect();
        let moves: Vec<f64> = (0..90).map(f64::from).collect();
        let windows = [(0.0, 90.0)];
        let pacing = |stalls: &[(f64, f64)], chains: &[Vec<TracedFrame>]| {
            let mut pc = late_frames(&times, &[], &windows, &moves, p);
            assert_eq!(pc.late_after_at, vec![11]);
            let n = pc.excuse_input_stall(&times, &windows, &moves, stalls, chains, p);
            (n, pc.passes())
        };
        let stall = [(10.0 * p, 10.0 * p + 3.7)];
        // A stall in the gap, snip presenting every refresh: not counted.
        assert_eq!(pacing(&stall, &chain(None)), (1, true));
        // No stall: counted.
        assert_eq!(pacing(&[], &chain(None)), (0, false));
        // A stall, but snip's own presents left two refreshes out: counted.
        assert_eq!(pacing(&stall, &chain(Some((10, 11)))), (0, false));
        // A stall and no trace near the gap: counted.
        assert_eq!(pacing(&stall, &[]), (0, false));
    }

    #[test]
    fn layers_only_commits_vouch_across_a_pc_stall_and_report_in_trace_context() {
        let p = trace_period();
        // A markup drag on Layers::underlay (`layers_only = 1`): commits 1 ms past each
        // refresh, with `hole` omitting commits in that range.
        let build = |hole: Option<(u32, u32)>| {
            let mut text = format!(
                "{TRACE_COLUMNS},kind,marks_begun_qpc,marks_painted_qpc,highlight,layers_only\n\
                 # session qpc_freq={TRACE_FREQ}\n"
            );
            for j in 0..30u32 {
                if hole.is_some_and(|(s, e)| j >= s && j <= e) {
                    continue;
                }
                let start = i64::from(j) * TRACE_PERIOD + 8_000;
                let commit = start + 2_000;
                text.push_str(&format!(
                    "0,{j},,,,0,,{start},,{commit},,5,100,100,0,,markup,,,0,1\n"
                ));
            }
            let sessions = frame_trace(&text);
            let ms = |q: i64| q as f64 * 1000.0 / TRACE_FREQ as f64;
            let chains: Vec<Vec<TracedFrame>> =
                sessions.iter().flat_map(|s| s.chains(ms)).collect();
            let frames: Vec<Vec<TracedFrame>> = sessions
                .iter()
                .flat_map(|s| s.stream_frames(AnimationStream::MarkupUnderlay, ms))
                .collect();
            (chains, frames)
        };
        // Recorded frames 0..=20, frame 11 late by one refresh.
        let times: Vec<f64> = (0..=20u32)
            .map(|j| f64::from(j) * p + 1.5 + if j >= 11 { p } else { 0.0 })
            .collect();
        let moves: Vec<f64> = (0..90).map(f64::from).collect();
        let windows = [(0.0, 90.0)];
        let stall = [(10.0 * p, 10.0 * p + 3.7)];

        let (chains, steady) = build(None);
        // Layers-only frames never populate swap-chain `chains` and never vouch without a stall.
        assert!(chains.is_empty());
        let mut pc = late_frames(&times, &[], &windows, &moves, p);
        assert_eq!(
            pc.excuse_confirmed_on_time(&times, &windows, &moves, &steady, p),
            0
        );
        assert_eq!(
            pc.excuse_input_stall(&times, &windows, &moves, &[], &steady, p),
            0
        );
        // With a PC stall and steady underlay commits: excused.
        assert_eq!(
            pc.excuse_input_stall(&times, &windows, &moves, &stall, &steady, p),
            1
        );
        assert!(pc.passes());

        // With a PC stall and a 2-refresh hole in underlay commits: still counted.
        let (_, gapped) = build(Some((10, 11)));
        let mut pc_gap = late_frames(&times, &[], &windows, &moves, p);
        assert_eq!(
            pc_gap.excuse_input_stall(&times, &windows, &moves, &stall, &gapped, p),
            0
        );
        assert!(!pc_gap.passes());

        // Counted late frame around layers-only commits lists those commits in trace_context.
        let ctx = trace_context(&steady, (times[10], times[11]), p).unwrap_or_default();
        assert!(
            ctx.starts_with("layers 0:"),
            "expected layers-only commits in trace_context, got {ctx:?}"
        );

        // Zones quiet spell ended by a layers-only commit right at a crossing: excused.
        let mut ztext = format!(
            "{TRACE_COLUMNS},kind,marks_begun_qpc,marks_painted_qpc,highlight,layers_only\n\
             # session qpc_freq={TRACE_FREQ}\n"
        );
        // Commits up to frame 10, quiet across frames 11..14, then one commit at the crossing.
        let q = |ms: f64| (ms * TRACE_FREQ as f64 / 1000.0).round() as i64;
        for j in 0..=10u32 {
            let c = q(f64::from(j) * p + 0.5);
            ztext.push_str(&format!(
                "0,{j},,,,0,,{},,{c},,5,100,100,0,,free,,,0,1\n",
                c - 200
            ));
        }
        let cross_ms = 14.0 * p + 0.5;
        let c_cross = q(cross_ms);
        ztext.push_str(&format!(
            "0,11,,,,0,,{},,{c_cross},,5,100,100,0,,free,,,1,1\n",
            c_cross - 200
        ));
        let zframes: Vec<Vec<TracedFrame>> = frame_trace(&ztext)
            .iter()
            .flat_map(|s| {
                s.stream_frames(AnimationStream::HoverLayers, |t| {
                    t as f64 * 1000.0 / TRACE_FREQ as f64
                })
            })
            .collect();
        let ztimes: Vec<f64> = (0..=10u32)
            .map(|j| f64::from(j) * p + 1.5)
            .chain([14.0 * p + 1.5, 15.0 * p + 1.5])
            .collect();
        let mut zpc = late_frames(&ztimes, &[], &[(0.0, 100.0)], &[], p);
        assert_eq!(zpc.excuse_nothing_due(&ztimes, &[cross_ms], &zframes, p), 1);
        assert!(zpc.passes());
    }

    #[test]
    fn quiet_gap_requires_the_crossings_own_highlight_change() {
        let p = trace_period();
        let q = |ms: f64| (ms * TRACE_FREQ as f64 / 1000.0).round() as i64;
        let ms = |t: i64| t as f64 * 1000.0 / TRACE_FREQ as f64;
        let cross_ms = 14.0 * p + 0.5;
        let times: Vec<f64> = (0..=10u32)
            .map(|j| f64::from(j) * p + 1.5)
            .chain([14.0 * p + 1.5, 15.0 * p + 1.5])
            .collect();
        let build = |extra_rows: &str| {
            let mut text = format!(
                "{TRACE_COLUMNS},kind,marks_begun_qpc,marks_painted_qpc,highlight,layers_only\n\
                 # session qpc_freq={TRACE_FREQ}\n"
            );
            for j in 0..=10u32 {
                let c = q(f64::from(j) * p + 0.5);
                text.push_str(&format!(
                    "0,{j},,,,0,,{},,{c},,5,100,100,0,,free,,,0,1\n",
                    c - 200
                ));
            }
            text.push_str(extra_rows);
            frame_trace(&text)
                .iter()
                .flat_map(|s| s.stream_frames(AnimationStream::HoverLayers, ms))
                .collect::<Vec<_>>()
        };

        // Case 1: old flight tick (`highlight = 0`) within 2 ms of crossing, actual retarget
        // (`highlight = 1`) late after the gap -> must stay counted.
        let tick_c = q(cross_ms - 0.5);
        let late_c = q(16.0 * p + 0.5);
        let frames = build(&format!(
            "0,11,,,,0,,{},,{tick_c},,5,100,100,0,,free,,,0,1\n\
             0,12,,,,0,,{},,{late_c},,5,100,100,0,,free,,,1,1\n",
            tick_c - 200,
            late_c - 200
        ));
        let mut pc = late_frames(&times, &[], &[(0.0, 100.0)], &[], p);
        assert_eq!(pc.excuse_nothing_due(&times, &[cross_ms], &frames, p), 0);
        assert!(!pc.passes());

        // Case 2: old flight tick (`highlight = 0`) before a `highlight = 1` retarget inside
        // the same gap -> flight had not landed across the gap, must stay counted.
        let cross_c = q(cross_ms);
        let frames_both = build(&format!(
            "0,11,,,,0,,{},,{tick_c},,5,100,100,0,,free,,,0,1\n\
             0,12,,,,0,,{},,{cross_c},,5,100,100,0,,free,,,1,1\n",
            tick_c - 200,
            cross_c - 200
        ));
        let mut pc_both = late_frames(&times, &[], &[(0.0, 100.0)], &[], p);
        assert_eq!(
            pc_both.excuse_nothing_due(&times, &[cross_ms], &frames_both, p),
            0
        );
        assert!(!pc_both.passes());

        // Case 3: quiet across the gap, ended directly by the crossing's `highlight = 1`
        // commit -> excused.
        let frames_ok = build(&format!(
            "0,11,,,,0,,{},,{cross_c},,5,100,100,0,,free,,,1,1\n",
            cross_c - 200
        ));
        let mut pc_ok = late_frames(&times, &[], &[(0.0, 100.0)], &[], p);
        assert_eq!(
            pc_ok.excuse_nothing_due(&times, &[cross_ms], &frames_ok, p),
            1
        );
        assert!(pc_ok.passes());
    }

    #[test]
    fn unrelated_layer_commit_cannot_bridge_missed_marks_present_in_stall() {
        let p = trace_period();
        let ms = |q: i64| q as f64 * 1000.0 / TRACE_FREQ as f64;
        let times: Vec<f64> = (0..=20u32)
            .map(|j| f64::from(j) * p + 1.5 + if j >= 11 { p } else { 0.0 })
            .collect();
        let moves: Vec<f64> = (0..90).map(f64::from).collect();
        let windows = [(0.0, 90.0)];
        let stall = [(10.0 * p, 10.0 * p + 3.7)];

        // Case 1: Selection drag (`AnimationStream::Marks`) misses refreshes 10 and 11 while
        // unrelated `layers_only` `free` commits happen every refresh -> must stay counted.
        let mut text = format!(
            "{TRACE_COLUMNS},kind,marks_begun_qpc,marks_painted_qpc,highlight,layers_only\n\
             # session qpc_freq={TRACE_FREQ}\n"
        );
        for j in 0..30u32 {
            let start = i64::from(j) * TRACE_PERIOD + 8_000;
            let done = start + 2_000;
            if j != 10 && j != 11 {
                text.push_str(&format!(
                    "0,{j},,,,0,,{start},{done},,{j},5,100,100,0,,select,,,0,0\n"
                ));
            }
            let c_start = start + 500;
            let c_done = c_start + 500;
            text.push_str(&format!(
                "0,{},,,,0,,{c_start},,{c_done},,5,100,100,0,,free,,,0,1\n",
                100 + j
            ));
        }
        let sessions = frame_trace(&text);
        let marks_frames: Vec<Vec<TracedFrame>> = sessions
            .iter()
            .flat_map(|s| s.stream_frames(AnimationStream::Marks, ms))
            .collect();
        let mut pc = late_frames(&times, &[], &windows, &moves, p);
        assert_eq!(
            pc.excuse_input_stall(&times, &windows, &moves, &stall, &marks_frames, p),
            0
        );
        assert!(!pc.passes());

        // Case 2: Markup underlay (`AnimationStream::MarkupUnderlay`) misses refreshes 10 and
        // 11 while unrelated `free` layer commits and `select` presents continue -> counted.
        let mut mtext = format!(
            "{TRACE_COLUMNS},kind,marks_begun_qpc,marks_painted_qpc,highlight,layers_only\n\
             # session qpc_freq={TRACE_FREQ}\n"
        );
        for j in 0..30u32 {
            let start = i64::from(j) * TRACE_PERIOD + 8_000;
            let done = start + 2_000;
            if j != 10 && j != 11 {
                mtext.push_str(&format!(
                    "0,{j},,,,0,,{start},,{done},,5,100,100,0,,markup,,,0,1\n"
                ));
            }
            mtext.push_str(&format!(
                "0,{},,,,0,,{start},,{done},,5,100,100,0,,free,,,0,1\n",
                100 + j
            ));
        }
        let msessions = frame_trace(&mtext);
        let markup_frames: Vec<Vec<TracedFrame>> = msessions
            .iter()
            .flat_map(|s| s.stream_frames(AnimationStream::MarkupUnderlay, ms))
            .collect();
        let mut pc_markup = late_frames(&times, &[], &windows, &moves, p);
        assert_eq!(
            pc_markup.excuse_input_stall(&times, &windows, &moves, &stall, &markup_frames, p),
            0
        );
        assert!(!pc_markup.passes());

        // Case 3: Hover layers (`AnimationStream::HoverLayers`) misses refreshes 10 and 11
        // while unrelated `marks`-only presents (no commit) continue -> must stay counted.
        let mut htext = format!(
            "{TRACE_COLUMNS},kind,marks_begun_qpc,marks_painted_qpc,highlight,layers_only\n\
             # session qpc_freq={TRACE_FREQ}\n"
        );
        for j in 0..30u32 {
            let start = i64::from(j) * TRACE_PERIOD + 8_000;
            let done = start + 2_000;
            if j != 10 && j != 11 {
                htext.push_str(&format!(
                    "0,{j},,,,0,,{start},,{done},,5,100,100,0,,free,,,0,1\n"
                ));
            }
            // Pure marks present with empty commit_done_qpc (e.g. bar hover blend).
            htext.push_str(&format!(
                "0,{},,,,0,,{start},{done},,{j},5,100,100,0,,free,,,0,0\n",
                100 + j
            ));
        }
        let hsessions = frame_trace(&htext);
        let hover_frames: Vec<Vec<TracedFrame>> = hsessions
            .iter()
            .flat_map(|s| s.stream_frames(AnimationStream::HoverLayers, ms))
            .collect();
        let mut pc_hover = late_frames(&times, &[], &windows, &moves, p);
        assert_eq!(
            pc_hover.excuse_input_stall(&times, &windows, &moves, &stall, &hover_frames, p),
            0
        );
        assert!(!pc_hover.passes());
    }

    #[test]
    fn a_late_frame_in_a_pc_stall_without_a_trace_is_not_counted_up_to_the_stall_s_length() {
        let p = trace_period();
        // Frames every refresh, frame 11 a refresh late (a gap of two).
        let times: Vec<f64> = (0..=20u32)
            .map(|j| f64::from(j) * p + 1.5 + if j >= 11 { p } else { 0.0 })
            .collect();
        let judged = |stalls: &[(f64, f64)]| {
            let mut pc = late_frames(&times, &[], &[(0.0, 200.0)], &[], p);
            assert_eq!(pc.late_after_at, vec![11]);
            let n = pc.excuse_untraced_stall(&times, stalls, p);
            (n, pc.passes(), pc.stalled_untraced_at)
        };
        let gap_start = times[10];
        // A burst of two calls (2.9 and 3.0 ms) across the gap: not counted.
        let burst = [
            (gap_start + 0.4, gap_start + 3.3),
            (gap_start + 4.2, gap_start + 7.2),
        ];
        assert_eq!(judged(&burst), (1, true, vec![11]));
        // No stall: counted.
        assert_eq!(judged(&[]), (0, false, vec![]));
        // A stall long before the gap: counted.
        assert_eq!(judged(&[(1.0, 3.0)]), (0, false, vec![]));
        // A stall far shorter than the gap (0.5 ms plus a refresh < two refreshes): counted.
        let short = [(gap_start + 1.0, gap_start + 1.5)];
        assert_eq!(judged(&short), (0, false, vec![]));
    }

    #[test]
    fn a_quiet_spell_snip_ended_as_the_pointer_left_a_window_is_not_counted() {
        let p = trace_period();
        // The recorder: frames every refresh to 40, then none until the exit's at 56 (a gap
        // of four refreshes), then every refresh again.
        let times: Vec<f64> = (0..=10u32)
            .map(|j| f64::from(j) * p)
            .chain((0..5u32).map(|j| 4.0 * p + 10.0 * p + f64::from(j) * p))
            .collect();
        let (a, b) = (times[10], times[11]);
        let close = b - p + 0.5;
        // snip's presents: each a refresh before the frame showing it; none in the quiet.
        let frames = |extra: Option<f64>| {
            let mut at: Vec<f64> = times.iter().map(|t| t - p + 0.5).collect();
            at.extend(extra);
            at.sort_by(f64::total_cmp);
            let chain: Vec<TracedFrame> = (0u32..)
                .zip(at)
                .map(|(j, at)| TracedFrame {
                    at,
                    present: Some((j, at)),
                    commit: None,
                    highlight: (at - close).abs() < 1e-6,
                    shown: None,
                })
                .collect();
            vec![chain]
        };
        let judged = |chains: &[Vec<TracedFrame>], crossings: &[f64]| {
            let mut pc = late_frames(&times, &[], &[(0.0, 200.0)], &[], p);
            assert_eq!(pc.late_after_at, vec![11]);
            let n = pc.excuse_nothing_due(&times, crossings, chains, p);
            (n, pc.passes(), pc.idle_at)
        };
        // The pointer left 1.2 ms before snip's present that ended the quiet: not counted.
        assert_eq!(judged(&frames(None), &[close - 1.2]), (1, true, vec![11]));
        // It left 5 ms before: snip was slow to answer, counted.
        assert_eq!(judged(&frames(None), &[close - 5.0]), (0, false, vec![]));
        // snip presented in the quiet too (a frame was due and not shown): counted.
        let inside = frames(Some(a + 2.0 * p));
        assert_eq!(judged(&inside, &[close - 1.2]), (0, false, vec![]));
        // No trace near the gap: counted.
        assert_eq!(judged(&[], &[close - 1.2]), (0, false, vec![]));
    }

    #[test]
    fn a_late_frame_snip_showed_on_time_is_the_recorders_alone() {
        let p = trace_period();
        // A move every refresh, a late gap of three refreshes from just after refresh 10.
        let gap = (10.0 * p + 0.5, 13.0 * p + 0.5);
        let on_time = trace_chains(Drag::default());
        assert_eq!(on_time.len(), 1);
        assert!(snip_on_time(&on_time, gap, p, 1));
        // Frames 4→5 close that gap; frames 8→9 one long after the trace (not a drag).
        let mut times: Vec<f64> = (0..10).map(f64::from).collect();
        (times[4], times[5], times[8], times[9]) = (gap.0, gap.1, 300.0, 320.0);
        let windows = [(0.0, 1e9)];
        let mut pacing = Pacing {
            late_after: 3,
            late_after_at: vec![5, 5, 9],
            ..Pacing::default()
        };
        assert_eq!(
            pacing.excuse_confirmed_on_time(&times, &windows, &[], &on_time, p),
            2
        );
        assert_eq!(
            (pacing.late_after, pacing.on_time, pacing.on_time_at.clone()),
            (1, 2, vec![5])
        );
        assert_eq!(pacing.late_after_at, vec![9]);
        // A 125 Hz mouse: a move every 8 ms, snip presents every other refresh. A gap of
        // four refreshes is late (over 2.5) but snip showed each present as its spacing
        // allows: the recorder's alone, judged at the input's pace.
        let office = trace_chains(Drag {
            every: 2,
            ..Drag::default()
        });
        let gap = (11.0 * p + 0.5, 15.0 * p + 0.5);
        (times[4], times[5]) = gap;
        let moves: Vec<f64> = (0..40).map(|k| f64::from(k) * 8.0).collect();
        assert_eq!(input_refreshes(&moves, windows[0], gap.0, gap.1, p), 2);
        let mut pacing = Pacing {
            late_after: 1,
            late_after_at: vec![5],
            ..Pacing::default()
        };
        assert_eq!(
            pacing.excuse_confirmed_on_time(&times, &windows, &moves, &office, p),
            1
        );
        // With a move every refresh the same presents are snip's own late frames.
        assert!(!snip_on_time(&office, gap, p, 1));
    }

    #[test]
    fn the_trace_s_kind_column_is_read_by_name_and_a_markup_chain_vouches_as_a_selection_s() {
        let p = trace_period();
        let gap = (10.0 * p + 0.5, 13.0 * p + 0.5);
        let old = trace_text(Drag::default());
        // An older file, without the column: every frame a drag of the selection's.
        let sessions = frame_trace(&old);
        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].rows.iter().all(|r| r.kind == TraceKind::Select));
        // The same frames from a markup stroke vouch as those of a drag of the selection,
        // and so do a window's frames of both kinds together: one swap chain.
        let markup = with_kind(&old, |_| "markup");
        let rows = &frame_trace(&markup)[0].rows;
        assert_eq!(rows.len(), sessions[0].rows.len());
        assert!(rows.iter().all(|r| r.kind == TraceKind::Markup));
        assert_eq!(chains_of(&markup), chains_of(&old));
        assert!(snip_on_time(&chains_of(&markup), gap, p, 1));
        let mixed = with_kind(&old, |j| if j < 12 { "select" } else { "markup" });
        assert_eq!(chains_of(&mixed).len(), 1);
        assert!(snip_on_time(&chains_of(&mixed), gap, p, 1));
        // Frames with no button held (a hover blend, the picker's moves) vouch alike.
        let free = with_kind(&old, |j| if j < 12 { "free" } else { "select" });
        assert_eq!(frame_trace(&free)[0].rows.len(), rows.len());
        assert_eq!(chains_of(&free), chains_of(&old));
        assert!(snip_on_time(&chains_of(&free), gap, p, 1));
        // A kind this reader does not know is left out: its gap is not vouched for.
        let unknown = with_kind(&old, |j| if j == 11 { "card" } else { "select" });
        assert_eq!(frame_trace(&unknown)[0].rows.len(), rows.len() - 1);
        assert!(!snip_on_time(&chains_of(&unknown), gap, p, 1));
    }

    #[test]
    fn a_late_frame_stays_counted_unless_snips_trace_vouches_for_it() {
        let p = trace_period();
        let gap = (10.0 * p + 0.5, 13.0 * p + 0.5);
        let check = |d: Drag| snip_on_time(&trace_chains(d), gap, p, 1);
        // A present never reported shown inside the gap or just past its end...
        assert!(!check(Drag {
            never: Some(11),
            ..Drag::default()
        }));
        assert!(!check(Drag {
            never: Some(13),
            ..Drag::default()
        }));
        // ...but not one well past it.
        assert!(check(Drag {
            never: Some(19),
            ..Drag::default()
        }));
        // A refresh count that jumped near the gap: its statistics are not trusted.
        assert!(!check(Drag {
            jump: Some(12),
            ..Drag::default()
        }));
        // At the 125 Hz pace, a present shown a refresh later than its spacing allows.
        let office = |late| Drag {
            every: 2,
            late,
            ..Drag::default()
        };
        let gap = (11.0 * p + 0.5, 15.0 * p + 0.5);
        assert!(snip_on_time(&trace_chains(office(None)), gap, p, 2));
        assert!(!snip_on_time(&trace_chains(office(Some(6))), gap, p, 2));
        // No trace, a gap the trace does not reach, a display at another rate.
        let gap = (10.0 * p + 0.5, 13.0 * p + 0.5);
        let on_time = trace_chains(Drag::default());
        assert!(!snip_on_time(&[], gap, p, 1));
        assert!(!snip_on_time(&on_time, (400.0, 415.0), p, 1));
        assert!(!snip_on_time(&on_time, gap, 1000.0 / 60.0, 1));
        // A second window near the gap must be on time too: here it has no statistics.
        let mut text = trace_text(Drag::default());
        text.push_str(&format!(
            "# session qpc_freq={TRACE_FREQ}\n1,0,,,,0,,{t},,,,,,,,\nnot,a,row\n",
            t = 11 * TRACE_PERIOD
        ));
        let two: Vec<Vec<TracedFrame>> = frame_trace(&text)
            .iter()
            .flat_map(|s| s.chains(|q| q as f64 * 1000.0 / TRACE_FREQ as f64))
            .collect();
        assert_eq!(two.len(), 2);
        assert!(!snip_on_time(&two, gap, p, 1));
        // Without the column line nothing is read.
        assert!(frame_trace("# session qpc_freq=10\n0,0,,,,0,,1,,,,,,,,\n").is_empty());
    }

    /// A pattern row whose green channel is 200 throughout, as the harness picks them.
    fn expected_row(n: usize) -> Vec<[u8; 4]> {
        (0..n).map(|x| [(x & 255) as u8, 200, 0x10, 255]).collect()
    }

    fn scaled(p: [u8; 4], k: f32) -> [u8; 4] {
        let s = |c: u8| (f32::from(c) * k).round() as u8;
        [s(p[0]), s(p[1]), s(p[2]), 255]
    }

    /// A row of the overlay with a selection from `left` to `right` (exclusive): dim
    /// outside, the pattern inside, the white outline 2 pixels wide inside the edges with
    /// a 1-pixel dark under-line on both sides of it, dashed 6 on 4 off.
    fn overlay_row(n: usize, left: usize, right: usize, dash_phase: usize) -> Vec<[u8; 4]> {
        let e = expected_row(n);
        let mut row: Vec<[u8; 4]> = e.iter().map(|p| scaled(*p, 0.4)).collect();
        row[left..right].copy_from_slice(&e[left..right]);
        let white = (dash_phase % 10) < 6;
        for &(line, outer, inner) in &[
            (left, left.wrapping_sub(1), left + 2),
            (right - 2, right, right - 3),
        ] {
            for x in [line, line + 1] {
                row[x] = if white {
                    [0xff, 0xff, 0xff, 255]
                } else {
                    scaled(e[x], 0.65)
                };
            }
            if outer < n {
                row[outer] = scaled(e[outer], 0.4 * 0.65);
            }
            row[inner] = scaled(e[inner], 0.65);
        }
        row
    }

    const INSIDE: EdgeSpec = EdgeSpec {
        mark: Mark::Inside,
        channel: 1,
        merge_gap: 3,
        min_len: 4,
    };

    #[test]
    fn tones() {
        let e = [10, 200, 16, 255];
        assert_eq!(tone(e, e, 1, 0.4), Tone::Bright);
        assert_eq!(tone([255, 255, 255, 255], e, 1, 0.4), Tone::Bright);
        assert_eq!(tone(scaled(e, 0.4), e, 1, 0.4), Tone::Dim);
        assert_eq!(tone(scaled(e, 0.26), e, 1, 0.4), Tone::Dark);
        assert_eq!(tone(scaled(e, 0.65), e, 1, 0.4), Tone::Bright);
        assert_eq!(tone(scaled(e, 0.5), e, 1, 0.5), Tone::Dim);
    }

    #[test]
    fn a_pixelated_span_is_found_by_what_it_changed() {
        let expected = expected_row(400);
        let mut actual = expected.clone();
        // Blocks over 100..260: each a little off the pattern; one pixel by chance equal.
        for (i, p) in actual.iter_mut().enumerate().take(260).skip(100) {
            if i != 180 {
                p[1] = p[1].wrapping_add(9);
            }
        }
        let spec = EdgeSpec {
            mark: Mark::Changed,
            channel: 1,
            merge_gap: 3,
            min_len: 6,
        };
        assert_eq!(strip_runs(&actual, &expected, &spec), vec![(100, 260)]);
        assert!(strip_runs(&expected, &expected, &spec).is_empty());
    }

    #[test]
    fn runs_merge_small_gaps_and_drop_short_runs() {
        let m: Vec<bool> = "..###.##.....##......####"
            .chars()
            .map(|c| c == '#')
            .collect();
        assert_eq!(runs(&m, 1, 3), vec![(2, 8), (21, 25)]);
        assert_eq!(runs(&m, 0, 1), vec![(2, 5), (6, 8), (13, 15), (21, 25)]);
        assert_eq!(runs(&[], 2, 1), vec![]);
    }

    #[test]
    fn edge_of_a_dashed_selection_is_found_in_every_dash_phase() {
        for phase in 0..10 {
            let row = overlay_row(1200, 100, 700, phase);
            let r = strip_runs(&row, &expected_row(1200), &INSIDE);
            assert_eq!(longest(&r), Some((100, 700)), "phase {phase}: {r:?}");
        }
    }

    #[test]
    fn a_row_with_no_selection_has_no_run() {
        let e = expected_row(800);
        let dimmed: Vec<[u8; 4]> = e.iter().map(|p| scaled(*p, 0.4)).collect();
        assert!(strip_runs(&dimmed, &e, &INSIDE).is_empty());
        // No overlay at all: one run, the whole row.
        assert_eq!(strip_runs(&e, &e, &INSIDE), vec![(0, 800)]);
    }

    #[test]
    fn a_line_over_the_dim_is_found_up_to_its_tip() {
        let e = expected_row(1000);
        let mut row: Vec<[u8; 4]> = e.iter().map(|p| scaled(*p, 0.4)).collect();
        // A dashed white line over a solid dark under-line, from 200 to 640.
        for x in 200..640 {
            row[x] = if (x / 6) % 5 < 3 {
                [0xff; 4]
            } else {
                scaled(e[x], 0.26)
            };
        }
        let spec = EdgeSpec {
            mark: Mark::Line,
            channel: 1,
            merge_gap: 3,
            min_len: 4,
        };
        assert_eq!(longest(&strip_runs(&row, &e, &spec)), Some((200, 640)));
    }

    #[test]
    fn late_frames_from_a_synthetic_list() {
        // 240 Hz: 4.17 ms. Frames every refresh, with a 2-refresh gap after frame 1 (at the
        // start: tolerated) and a 3-refresh gap after frame 10.
        let r = 1000.0 / 240.0;
        let mut t = vec![0.0];
        for i in 1..40 {
            let step = match i {
                2 => 2.0,
                11 => 3.0,
                _ => 1.0,
            };
            t.push(t[i - 1] + step * r);
        }
        let p = late_frames(&t, &[], &[(0.0, 1000.0)], &[], r);
        assert_eq!((p.late_start, p.late_after), (1, 1));
        assert_eq!(p.gaps.len(), 39);
        assert!(!p.passes());
        // Outside the window nothing counts.
        let p = late_frames(&t, &[], &[(t[12], 1000.0)], &[], r);
        assert_eq!(p.late(), 0);
        assert!(p.passes());
        // 100 frames with 2 late ones report 2 %.
        let mut t: Vec<f64> = (0..100).map(|i| f64::from(i) * r).collect();
        for x in t.iter_mut().skip(30) {
            *x += r;
        }
        for x in t.iter_mut().skip(70) {
            *x += r;
        }
        let p = late_frames(&t, &[], &[(0.0, 1e9)], &[], r);
        assert_eq!(p.late(), 2);
        assert!((p.late() as f64 / p.gaps.len() as f64 - 0.02).abs() < 0.001);
        // A gap of exactly 1.5 intervals is not late.
        let p = late_frames(&[0.0, 1.5 * r], &[], &[(0.0, 1.0)], &[], r);
        assert_eq!(p.late(), 0);
    }

    #[test]
    fn a_gap_closed_by_merged_presents_counts_as_that_many_frames() {
        let r = 1000.0 / 240.0;
        // Frames every refresh, but the recorder fetched only every other one after frame
        // 5: each of those reports 2 presents merged, 2 refreshes after the last.
        let mut t: Vec<f64> = (0..6).map(|i| f64::from(i) * r).collect();
        let mut merged = vec![1u32; 6];
        for i in 1..=5 {
            t.push((5.0 + 2.0 * f64::from(i)) * r);
            merged.push(2);
        }
        let p = late_frames(&t, &merged, &[(0.0, 1e9)], &[], r);
        assert_eq!(p.late(), 0, "{p:?}");
        assert_eq!(p.split, 5);
        // 5 gaps of one refresh, then 5 split in two.
        assert_eq!(p.gaps.len(), 15);
        assert!(p.gaps.iter().all(|g| (g - r).abs() < 1e-9));
        // Without the counts, the same frames are 5 late gaps.
        assert_eq!(late_frames(&t, &[], &[(0.0, 1e9)], &[], r).late(), 5);
        // A real stall stays late: 6 refreshes for 2 presents.
        let p = late_frames(&[0.0, r, 7.0 * r], &[1, 1, 2], &[(0.0, 1e9)], &[], r);
        assert_eq!(p.late(), 2);
    }

    /// Frame times on a grid of `period` from 0, one per slot in `slots`.
    fn on_grid(slots: impl IntoIterator<Item = i32>, period: f64) -> Vec<f64> {
        slots.into_iter().map(|k| f64::from(k) * period).collect()
    }

    fn grid(t: &[f64], merged: &[u32], period: f64) -> Grid {
        refresh_grid(t, merged, &[], &[(t[0], 1e9)], &[], period)
    }

    /// The median gap of a series, as the harness calibrates the grid.
    fn median_gap(t: &[f64]) -> f64 {
        median(t.windows(2).map(|w| w[1] - w[0]))
    }

    /// A repeatable stamp error in `[-amp, amp]` ms for frame `i` (splitmix64 of `i`).
    fn noise(i: u64, amp: f64) -> f64 {
        let mut x = i.wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        ((x >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0) * amp
    }

    const R240: f64 = 1000.0 / 240.0;

    #[test]
    fn a_real_skip_is_one_missed_refresh() {
        // Slot 50 is empty: a gap of 8.33 ms.
        let t = on_grid((0..100).filter(|k| *k != 50), R240);
        let g = grid(&t, &[], R240);
        assert_eq!(g.missed, 1, "{g:?}");
        assert_eq!(g.missed_at, vec![(50, 1)]);
        assert_eq!(late_frames(&t, &[], &[(0.0, 1e9)], &[], R240).late(), 1);
        // Unless the frame after it showed nothing new.
        let mut changed = vec![true; t.len()];
        changed[50] = false;
        let g = refresh_grid(&t, &[], &changed, &[(0.0, 1e9)], &[], R240);
        assert_eq!(g.missed, 0);
    }

    #[test]
    fn stamp_jitter_is_late_but_misses_nothing() {
        // One composition stamped late (6.5 ms after the last), the next early (1.9 ms).
        let mut t = on_grid(0..40, R240);
        t[20] = t[19] + 6.5;
        t[21] = t[20] + 1.9;
        for k in 22..40 {
            t[k] = t[21] + f64::from(k as i32 - 21) * R240;
        }
        let p = late_frames(&t, &[], &[(0.0, 1e9)], &[], R240);
        assert_eq!(p.late(), 1);
        assert_eq!(p.late_at, vec![20]);
        let g = grid(&t, &[], R240);
        assert_eq!(g.missed, 0, "{g:?}");
        assert_eq!(g.jitter_at, vec![20]);
        // The other way round: one stamped early, the next late. The early one shares the
        // slot before, which is taken, so the late one moves on.
        let mut t = on_grid(0..40, R240);
        t[20] = t[19] + 1.9;
        for k in 21..40 {
            t[k] = t[20] + 6.43 + f64::from(k as i32 - 21) * R240;
        }
        let g = grid(&t, &[], R240);
        assert_eq!(g.missed, 0, "{g:?}");
        assert_eq!(g.jitter_at, vec![20]);
    }

    #[test]
    fn stamp_jitter_without_a_shared_slot_is_jitter_too() {
        // Seen 2026-11-29 (confirm toast card, 6.4 ms): one stamp about a millisecond early
        // and the next about a millisecond late. No two round into one slot, so none is
        // moved; still every refresh had its frame. A missed refresh leaves a slot.
        let mut t = on_grid(0..40, R240);
        t[20] = t[19] + R240 - 1.2;
        t[21] = t[20] + R240 + 2.3;
        t[22] = t[21] + R240 - 1.1;
        for k in 23..40 {
            t[k] = t[22] + f64::from(k as i32 - 22) * R240;
        }
        let p = late_frames(&t, &[], &[(0.0, 1e9)], &[], R240);
        assert_eq!(p.late_at, vec![21]);
        let g = grid(&t, &[], R240);
        assert_eq!((g.missed, g.jitter_at.len()), (0, 0), "{g:?}");
        assert!(g.jitter_only(21), "{g:?}");
        // A refresh missed: 8.3 ms between two frames, a slot left empty.
        let t: Vec<f64> = on_grid((0..40).map(|k| if k < 20 { k } else { k + 1 }), R240);
        let g = grid(&t, &[], R240);
        assert_eq!(g.missed, 1);
        assert!(!g.jitter_only(20), "{g:?}");
    }

    #[test]
    fn a_late_frame_that_shows_nothing_new_is_not_a_miss() {
        // Seen 2026-11-29 (hover bar slow): 7.3 ms to a frame that changed nothing, as a
        // highlight's fade waited for the next button. The grid misses nothing there; the
        // judge leaves it out too.
        let t: Vec<f64> = on_grid((0..40).map(|k| if k < 20 { k } else { k + 1 }), R240);
        let mut changed = vec![true; t.len()];
        changed[20] = false;
        let mut p = late_frames(&t, &[], &[(0.0, 1e9)], &[], R240);
        assert_eq!(p.late_at, vec![20]);
        let g = refresh_grid(&t, &[], &changed, &[(0.0, 1e9)], &[], R240);
        assert_eq!(g.missed, 0, "{g:?}");
        assert!(g.jitter_only(20) || g.nothing_new(20), "{g:?}");
        // Late frames after the first two only are left out.
        p.late_after_at = p.late_at.clone();
        p.late_after = 1;
        assert_eq!(p.excuse_jitter(&g), 1);
        // A frame that changed something after an empty slot is a miss.
        let g = grid(&t, &[], R240);
        assert!(!g.nothing_new(20), "{g:?}");
    }

    #[test]
    fn merged_presents_fill_their_slots() {
        // Every other refresh fetched, each frame standing for 2 presents: nothing missed.
        let t = on_grid((0..50).map(|k| 2 * k), R240);
        let mut merged = vec![2u32; t.len()];
        merged[0] = 1;
        let g = grid(&t, &merged, R240);
        assert_eq!((g.missed, g.slots), (0, 99), "{g:?}");
        // Without the counts, each fetched frame comes after one missed refresh.
        assert_eq!(grid(&t, &[], R240).missed, 49);
        // Every third refresh for 2 presents: one missed each.
        let t = on_grid((0..20).map(|k| 3 * k), R240);
        let g = grid(&t, &[2; 20], R240);
        assert_eq!(g.missed, 19, "{g:?}");
    }

    #[test]
    fn a_drifting_clock_is_followed() {
        // A 239.8 Hz monitor over 1500 frames: the grid from the median gap misses nothing.
        let r = 1000.0 / 239.8;
        let t = on_grid(0..1500, r);
        let g = grid(&t, &[], median_gap(&t));
        assert_eq!((g.missed, g.slots), (0, 1500), "{g:?}");
        assert!(g.jitter_at.is_empty());
        // Even on the nominal 240 Hz grid the phase follows the drift (5 ms by the end).
        assert_eq!(grid(&t, &[], R240).missed, 0);
        // Stamps 3 % slow, with jitter of up to 1.2 ms each: some gaps are late, no
        // refresh is missed.
        let r = R240 * 1.03;
        let t: Vec<f64> = (0..1500u64).map(|i| i as f64 * r + noise(i, 1.2)).collect();
        let p = late_frames(&t, &[], &[(0.0, 1e9)], &[], median_gap(&t));
        assert!(p.late() > 0, "{p:?}");
        let g = grid(&t, &[], median_gap(&t));
        assert_eq!((g.missed, g.slots), (0, 1500), "{:?}", g.missed_at);
        // The same with three real skips.
        let t: Vec<f64> = (0..1503u64)
            .filter(|i| ![300, 800, 1200].contains(i))
            .map(|i| i as f64 * r + noise(i, 1.2))
            .collect();
        let g = grid(&t, &[], median_gap(&t));
        assert_eq!(g.missed, 3, "{:?}", g.missed_at);
    }

    #[test]
    fn the_grid_counts_only_inside_the_windows() {
        // A skip at slot 10, outside the window that starts at slot 20.
        let t = on_grid((0..60).filter(|k| *k != 10 && *k != 40), R240);
        let w = [(t[19], t[45])];
        let g = refresh_grid(&t, &[], &[], &w, &[], R240);
        assert_eq!(g.missed, 1, "{g:?}");
        assert_eq!(late_frames(&t, &[], &w, &[], R240).late(), 1);
        // A window that ends at the last frame has no gap to count.
        let g = refresh_grid(&t, &[], &[], &[(t[57], 1e9)], &[], R240);
        assert_eq!(g.slots, 0);
        assert_eq!(
            refresh_grid(&t, &[], &[], &[(0.0, 1e9)], &[], 0.0).missed,
            0
        );
    }

    /// Frames for `moves` (ms) each shown at the first refresh (`R240` from `phase`) at least
    /// `delay` ms after it came, one frame per refresh.
    fn shown_at_refreshes(moves: &[f64], delay: f64, phase: f64) -> Vec<f64> {
        let mut t: Vec<f64> = moves
            .iter()
            .map(|m| ((m + delay - phase) / R240).ceil() * R240 + phase)
            .collect();
        t.dedup_by(|b, a| (*b - *a).abs() < 1e-6);
        t
    }

    /// 2026-11-28: a 125 Hz mouse on a 240 Hz display moves every 8 ms, so the picture
    /// changes every other refresh; the display-paced judge called ~795 frames late per drag.
    #[test]
    fn a_125_hz_pointer_is_judged_at_its_own_pace() {
        let moves: Vec<f64> = (0..250).map(|i| 3.0 + 8.0 * f64::from(i)).collect();
        let w = [(moves[0], moves[249])];
        for (delay, phase) in [(5.0, 0.3), (4.1, 2.0), (6.9, 3.9)] {
            let t = shown_at_refreshes(&moves, delay, phase);
            // Mostly two refreshes apart, now and then one, never three.
            assert!(t.windows(2).all(|g| g[1] - g[0] < 2.1 * R240));
            let display = late_frames(&t, &[], &w, &[], R240);
            assert!(display.late() > 200, "{}", display.late());
            assert!(refresh_grid(&t, &[], &[], &w, &[], R240).missed > 200);
            let p = late_frames(&t, &[], &w, &moves, R240);
            assert_eq!(p.late(), 0, "delay {delay}: {:?}", p.late_at);
            assert!(p.input_paced > 200);
            let g = refresh_grid(&t, &[], &[], &w, &moves, R240);
            assert_eq!(g.missed, 0, "delay {delay}: {:?}", g.missed_at);
            // A move shown a refresh late (three refreshes after the last) is still late,
            // and one refresh missed.
            let at = (100..t.len())
                .find(|&i| t[i] - t[i - 1] > 1.5 * R240)
                .unwrap_or(0);
            let mut late = t.clone();
            for x in late.iter_mut().skip(at) {
                *x += R240;
            }
            let p = late_frames(&late, &[], &w, &moves, R240);
            assert_eq!(p.late_at, vec![at]);
            let g = refresh_grid(&late, &[], &[], &w, &moves, R240);
            assert_eq!(g.missed_at, vec![(at, 1)]);
        }
    }

    /// With a move at least once per refresh the input-paced judge is the display-paced
    /// one: the same late gaps and the same missed refreshes, jitter and skips alike.
    #[test]
    fn with_a_move_every_refresh_the_judge_is_unchanged() {
        for rate in [1000.0, 8000.0, 250.0] {
            let step = 1000.0 / rate;
            let moves: Vec<f64> = (0..(1500.0 / step) as u32)
                .map(|i| 1.0 + step * f64::from(i))
                .collect();
            let w = [(moves[0], moves[moves.len() - 1])];
            // Frames each refresh with stamp jitter, a few skips, a few merged presents.
            let t: Vec<f64> = (0..360u64)
                .filter(|i| ![50, 51, 200, 301].contains(i))
                .map(|i| i as f64 * R240 + noise(i, 1.4))
                .collect();
            let merged: Vec<u32> = (0..t.len()).map(|i| 1 + u32::from(i % 37 == 5)).collect();
            let p = late_frames(&t, &merged, &w, &moves, R240);
            assert_eq!(p, late_frames(&t, &merged, &w, &[], R240), "{rate} Hz");
            assert!(p.late() >= 3 && p.input_paced == 0, "{p:?}");
            let g = refresh_grid(&t, &merged, &[], &w, &moves, R240);
            assert_eq!(
                g,
                refresh_grid(&t, &merged, &[], &w, &[], R240),
                "{rate} Hz"
            );
            assert!(g.missed >= 4, "{g:?}");
        }
    }

    #[test]
    fn the_input_pace_comes_from_the_moves_around_the_gap() {
        // 1 kHz, but the injector itself held back 9 ms once (moves at 100 and 109).
        let mut moves: Vec<f64> = (0..=100).map(f64::from).collect();
        moves.extend((109..=300).map(f64::from));
        let w = (0.0, 300.0);
        assert_eq!(input_refreshes(&moves, w, 50.0, 54.0, R240), 1);
        // A gap whose moves came across the hold-up: the input left 3 refreshes.
        assert_eq!(input_refreshes(&moves, w, 105.0, 117.0, R240), 3);
        // Long after it, the display's pace again.
        assert_eq!(input_refreshes(&moves, w, 125.0, 129.0, R240), 1);
        // Moves outside the window (a hold between two segments) say nothing.
        assert_eq!(
            input_refreshes(&moves, (105.0, 300.0), 110.0, 114.0, R240),
            1
        );
        assert_eq!(input_refreshes(&[], w, 105.0, 117.0, R240), 1);
    }

    /// A row of the Text extractor's overlay at 150 % (snip-render's thin outline): dim
    /// outside the selection `[left, right)`, the pattern inside; a 3-pixel dark band from 2
    /// pixels outside the edge to 1 inside; on it, 1 pixel outside the edge, the white
    /// dashed line, 9 on and 6 off. `Across` crosses the selection (the right edge's pixel
    /// white or not), `Bottom` is the bottom line's own row, `Below` a row under it all.
    #[derive(Clone, Copy)]
    enum ExtractorRow {
        Across { right_white: bool },
        Bottom,
        Below,
    }

    fn extractor_row(n: usize, left: usize, right: usize, row: ExtractorRow) -> Vec<[u8; 4]> {
        let e = expected_row(n);
        let mut px: Vec<[u8; 4]> = e.iter().map(|p| scaled(*p, 0.4)).collect();
        let band = |px: &mut Vec<[u8; 4]>, x: usize| px[x] = scaled(e[x], 0.4 * 0.65);
        match row {
            ExtractorRow::Across { right_white } => {
                px[left..right].copy_from_slice(&e[left..right]);
                for x in [left - 2, left - 1, right, right + 1] {
                    band(&mut px, x);
                }
                for x in [left, right - 1] {
                    px[x] = scaled(e[x], 0.65);
                }
                px[left - 1] = [0xff; 4];
                if right_white {
                    px[right] = [0xff; 4];
                }
            }
            ExtractorRow::Bottom => {
                for x in left - 2..right + 2 {
                    band(&mut px, x);
                }
                // The left and right lines' last pixels, and the bottom line's dashes,
                // laid from its right end (`stroke_rect_dashed`'s bottom band).
                px[left - 1] = [0xff; 4];
                px[right] = [0xff; 4];
                let end = right + 1;
                for k in 0..end / 15 {
                    let to = end - 15 * k;
                    if let Some(dash) = px.get_mut(to.saturating_sub(9).max(left - 1)..to) {
                        dash.fill([0xff; 4]);
                    }
                }
            }
            ExtractorRow::Below => {}
        }
        px
    }

    /// `inside_spec` at 150 %.
    const INSIDE_150: EdgeSpec = EdgeSpec {
        mark: Mark::Inside,
        channel: 1,
        merge_gap: 3,
        min_len: 12,
    };

    fn row_runs(row: &[[u8; 4]]) -> Vec<(u32, u32)> {
        strip_runs(row, &expected_row(row.len()), &INSIDE_150)
    }

    /// 2026-11-28, both extractor reports: one frame ~114 ms into each slow drag read the
    /// edge at 71 px with the pointer at 102 px (a 72 ms latency sample beside a p95 of
    /// 7.5 ms). The probe row lay on the bottom line then: its first dash and the left
    /// line's pixel make the longest run.
    #[test]
    fn a_dashed_bottom_line_on_the_probe_row_is_not_read_as_the_edge() {
        use ExtractorRow::{Across, Below, Bottom};
        let (n, left, right) = (400, 60, 101);
        let across = |w| row_runs(&extractor_row(n, left, right, Across { right_white: w }));
        let bottom = row_runs(&extractor_row(n, left, right, Bottom));
        let below = row_runs(&extractor_row(n, left, right, Below));
        // The misread, as one row reads it: 30 px short of the edge.
        assert_eq!(longest(&bottom), Some((59, 72)));
        assert!(below.is_empty());
        // Across the selection, the edge in either dash phase.
        assert_eq!(longest(&across(true)), Some((59, 102)));
        assert_eq!(longest(&across(false)), Some((59, 101)));
        // Confirmed by the row beside it: the dash phases differ by a pixel.
        let tol = 3;
        assert_eq!(
            confirmed(&across(true), &[across(false)], tol),
            Some((59, 102))
        );
        assert_eq!(
            confirmed(&across(false), &[across(true)], tol),
            Some((59, 101))
        );
        // The probe row on the bottom line, the row beside it under the selection: left out.
        assert_eq!(confirmed(&bottom, std::slice::from_ref(&below), tol), None);
        // The row beside it on the bottom line: left out too, not misread.
        assert_eq!(
            confirmed(&across(true), std::slice::from_ref(&bottom), tol),
            None
        );
        // No row beside it: the probe row alone, as before.
        assert_eq!(confirmed(&bottom, &[], tol), Some((59, 72)));
        assert_eq!(confirmed(&below, &[], tol), None);

        // A slow drag (1 px per 2 ms from x = 60, each frame showing the position of 6 ms
        // before it); the frame at 84 ms has the bottom line on its probe row, in a dash
        // phase that makes the long run (2 of the 15 phases do; the others leave no run).
        // From 32 ms on: a narrower selection has no run as long as `min_len`.
        let injected: Vec<(f64, i32)> = (1..=80).map(|j| (2.0 * f64::from(j), 60 + j)).collect();
        let mut raw = Vec::new();
        let mut checked = Vec::new();
        for k in 8..38 {
            let t = 4.0 * f64::from(k);
            let right = 60 + ((t - 6.0) / 2.0) as usize + 1;
            let (main, beside) = if k == 21 {
                (Bottom, Below)
            } else {
                (
                    Across {
                        right_white: k % 3 == 0,
                    },
                    Across {
                        right_white: k % 3 != 0,
                    },
                )
            };
            let main = row_runs(&extractor_row(n, left, right, main));
            let beside = row_runs(&extractor_row(n, left, right, beside));
            // The edge offset the harness calibrates: 1 px (the white line's pixel).
            let edge = |r: Option<(u32, u32)>| r.map(|r| r.1 as i32 - 1);
            raw.push((t, edge(longest(&main))));
            checked.push((t, edge(confirmed(&main, &[beside], tol))));
        }
        let worst = |l: Latency| l.values.iter().copied().fold(0.0, f64::max);
        let before = latency(&injected, &raw, 1);
        assert_eq!(before.values.len(), 30);
        assert!(worst(before) > 60.0);
        // The same frames but that one, all on time.
        let l = latency(&injected, &checked, 1);
        assert_eq!(l.values.len(), 29);
        assert!(worst(l) <= 6.0);
    }

    /// A real stall stays visible: frames that keep coming with a stale picture show the
    /// same edge on both rows, so each is confirmed and its latency climbs.
    #[test]
    fn a_stale_picture_is_confirmed_and_stays_slow() {
        let (n, left) = (400, 60);
        let injected: Vec<(f64, i32)> = (1..=80).map(|j| (2.0 * f64::from(j), 60 + j)).collect();
        let shown: Vec<(f64, Option<i32>)> = (8..30)
            .map(|k| {
                let t = 4.0 * f64::from(k);
                // From 60 ms to 80 ms the picture stands still.
                let at = if (60.0..=80.0).contains(&t) { 54.0 } else { t };
                let right = 60 + ((at - 6.0) / 2.0) as usize + 1;
                let row = |w| {
                    row_runs(&extractor_row(
                        n,
                        left,
                        right,
                        ExtractorRow::Across { right_white: w },
                    ))
                };
                (
                    t,
                    confirmed(&row(k % 2 == 0), &[row(k % 2 == 1)], 3).map(|r| r.1 as i32 - 1),
                )
            })
            .collect();
        assert!(shown.iter().all(|(_, e)| e.is_some()));
        let l = latency(&injected, &shown, 1);
        let s = slow_stretches(&l, 2.0 * R240);
        assert_eq!(s.len(), 1, "{s:?}");
        assert!(s[0].frames >= 4 && s[0].worst > 25.0, "{s:?}");
    }

    #[test]
    fn context_of_a_late_gap() {
        let t = [0.0, 4.1, 10.6, 12.5, 16.7];
        let changed = [true, true, true, false, true];
        let edges = [Some(800), Some(805), None, Some(815), Some(817)];
        assert_eq!(
            frame_context(&t, &[1, 1, 2], &changed, Some(&edges), 2),
            "gaps 4.1 / 6.5 / 1.9, merged 1/2/1, changed y/y/n, edge 800→805→-→815"
        );
        assert_eq!(
            frame_context(&t, &[], &[], None, 4),
            "gaps 1.9 / 4.2 / -, merged 1/1/-, changed y/y/-"
        );
    }

    #[test]
    fn bursts_split_at_quiet_spells() {
        let t = [0.0, 4.0, 8.0, 12.0, 100.0, 104.0, 108.0, 400.0];
        let c = [true, true, false, true, true, true, true, true];
        assert_eq!(bursts(&t, &c, 50.0), vec![(0.0, 12.0), (100.0, 108.0)]);
        assert!(bursts(&t, &[false; 8], 50.0).is_empty());
    }

    #[test]
    fn latency_from_synthetic_series() {
        // The pointer moves 2 px per ms from x = 100; each frame (every 4 ms) shows the
        // position of 6 ms before it, plus the drawing offset of 3 px.
        let injected: Vec<(f64, i32)> = (0..=100).map(|i| (f64::from(i), 100 + 2 * i)).collect();
        let shown_raw: Vec<(f64, i32)> = (0..40)
            .map(|k| {
                let t = 2.0 + 4.0 * f64::from(k);
                let age = (t - 6.0).clamp(0.0, 100.0);
                (t, 100 + 2 * age as i32 + 3)
            })
            .collect();
        // Held still at 300 from 100 ms on.
        let offset = calibrate(&shown_raw, (100.0, 200.0), 300).unwrap_or(99);
        assert_eq!(offset, 3);
        // Only the frames before the end of the hold count, and one must be inside it.
        assert_eq!(calibrate(&shown_raw, (100.0, 101.0), 300), None);
        assert_eq!(
            calibrate(&shown_raw, (40.0, 51.0), 300),
            Some(100 + 2 * 44 + 3 - 300)
        );
        let shown: Vec<(f64, Option<i32>)> = shown_raw
            .iter()
            .map(|(t, p)| (*t, Some(p - offset)))
            .collect();
        let l = latency(&injected, &shown, 1);
        assert_eq!(l.beyond, 0);
        assert!(!l.values.is_empty());
        assert!(
            l.values.iter().all(|v| (v - 6.0).abs() < 1e-9),
            "{:?}",
            l.values
        );
        // The last value is the first frame at the final position.
        assert_eq!(l.values.len(), 25);
        // Moving the other way gives the same.
        let back: Vec<(f64, i32)> = injected.iter().map(|(t, x)| (*t, 1000 - x)).collect();
        let shown_back: Vec<(f64, Option<i32>)> = shown
            .iter()
            .map(|(t, p)| (*t, p.map(|p| 1000 - p)))
            .collect();
        assert_eq!(latency(&back, &shown_back, -1).values, l.values);
        // A frame that shows a position the pointer never reached is counted apart.
        let l = latency(&injected, &[(10.0, Some(400))], 1);
        assert_eq!((l.values.len(), l.beyond), (0, 1));
    }

    /// 2026-11-27: the Text extractor's slow drags showed a latency max of 72 ms beside a p95
    /// of 7.5 ms. The release's glow, which replaces the outline, is not what made it: once
    /// a frame shows the final position (in the hold before the release), no later frame
    /// counts, whatever edge it shows.
    #[test]
    fn frames_after_the_final_position_never_count() {
        // 2 px per ms from 100 to 300, then held; each frame (every 4 ms) 6 ms late.
        let injected: Vec<(f64, i32)> = (1..=100).map(|i| (f64::from(i), 100 + 2 * i)).collect();
        let mut shown: Vec<(f64, Option<i32>)> = (2..=26)
            .map(|k| {
                let t = 4.0 * f64::from(k);
                (t, Some(100 + 2 * (t - 6.0) as i32))
            })
            .collect();
        shown.push((106.0, Some(300)));
        let before = latency(&injected, &shown, 1);
        assert_eq!(before.values.len(), 26);
        assert!(before.values.iter().all(|v| (v - 6.0).abs() < 1e-9));
        assert_eq!(before.at.last(), Some(&(106.0, 300)));
        // After the release: an edge read far short, none, and one past the end.
        shown.extend([(160.0, Some(150)), (164.0, None), (168.0, Some(320))]);
        assert_eq!(latency(&injected, &shown, 1), before);
    }

    #[test]
    fn slow_stretches_tell_a_stall_from_a_misread_frame() {
        // Frames every 4 ms: one misread at 16 ms, then from 40 ms the shown position
        // stands still for four frames (the latency climbs 4 ms a frame).
        let values = [
            5.0, 5.0, 5.0, 5.0, 30.0, 5.0, 5.0, 5.0, 5.0, 5.0, 9.0, 13.0, 17.0, 21.0, 5.0,
        ];
        let at: Vec<(f64, i32)> = (0..values.len())
            .map(|k| (4.0 * k as f64, 100 + k as i32))
            .collect();
        let l = Latency {
            values: values.to_vec(),
            at,
            beyond: 0,
        };
        let s = slow_stretches(&l, 8.0);
        assert_eq!(
            s,
            [
                SlowStretch {
                    from: 16.0,
                    to: 16.0,
                    frames: 1,
                    worst: 30.0,
                    worst_at: (16.0, 104),
                },
                SlowStretch {
                    from: 40.0,
                    to: 52.0,
                    frames: 4,
                    worst: 21.0,
                    worst_at: (52.0, 113),
                },
            ]
        );
        assert!(slow_stretches(&l, 40.0).is_empty());
        assert!(slow_stretches(&Latency::default(), 8.0).is_empty());
    }

    #[test]
    fn overlay_activations_are_read_and_judged() {
        let focused = "2026-11-28T04:12:55.564836Z  INFO capture: overlay shown hook_ms=0.03 \
                       quns=\"QUNS_ACCEPTS_NOTIFICATIONS\" covers_monitor=false \
                       pointer_hidden=false activation=Focused clean_pending=false";
        let unfocused = "2026-11-28T04:12:55.564836Z  INFO capture: overlay shown hook_ms=0.03 \
                         quns=\"QUNS_BUSY\" covers_monitor=true pointer_hidden=false \
                         activation=Unfocused clean_pending=false text_extractor=true";
        let f = overlay_shown(focused).unwrap_or_else(|| unreachable!());
        let u = overlay_shown(unfocused).unwrap_or_else(|| unreachable!());
        assert_eq!(f.activation, "Focused");
        assert_eq!(
            (u.activation.as_str(), u.quns.as_deref(), u.covers_monitor),
            ("Unfocused", Some("QUNS_BUSY"), Some(true))
        );
        // Other lines carry it too, but only this one stands for an overlay shown.
        let steps = "t  INFO overlay: shown, step by step total_ms=7.3 activation=Unfocused";
        assert_eq!(activation(steps), Some("Unfocused"));
        assert_eq!(overlay_shown(steps), None);
        assert_eq!(activation("t  INFO overlay drag frames=3"), None);

        assert_eq!(activation_cell(&[]), "-");
        assert_eq!(activation_cell(&[f.clone(), f.clone()]), "Focused");
        assert_eq!(
            activation_cell(&[f.clone(), u.clone()]),
            "Focused, Unfocused"
        );
        assert_eq!(
            activation_problem(std::slice::from_ref(&f), "Focused"),
            None
        );
        assert_eq!(activation_problem(&[], "Focused"), None);
        assert_eq!(
            activation_problem(std::slice::from_ref(&u), "Focused").as_deref(),
            Some(
                "the overlay opened Unfocused, not Focused (quns QUNS_BUSY, the foreground \
                 window covered its monitor)"
            )
        );
        assert_eq!(
            activation_problem(&[f, u], "Unfocused").as_deref(),
            Some(
                "1 of 2 overlays opened Focused, not Unfocused (quns \
                 QUNS_ACCEPTS_NOTIFICATIONS, the foreground window did not cover its monitor)"
            )
        );
    }

    #[test]
    fn transitions_from_synthetic_series() {
        // States 0 (no window), 1, 0, 2. Frames every 4 ms show each state 5 ms late,
        // except state 0 between 1 and 2, which no frame shows.
        let expected = [(0.0, 0), (20.0, 1), (40.0, 0), (42.0, 2)];
        let shown: Vec<(f64, Option<usize>)> = (0..20)
            .map(|k| {
                let t = 4.0 * f64::from(k);
                let s = if t >= 47.0 {
                    2
                } else if t >= 25.0 {
                    1
                } else {
                    0
                };
                (t, Some(s))
            })
            .collect();
        let tr = transition_latency(&expected, &shown);
        assert_eq!(tr.missed, 1);
        assert_eq!(tr.values, vec![0.0, 8.0, 6.0]);
    }

    #[test]
    fn transition_response_measures_first_glide_frame_and_catches_skips() {
        // Desktop (0) and two windows (1, 2) on a 3840 px strip.
        let targets = [(0, 3840), (400, 1000), (1200, 1800)];
        let tol = 12;

        // Glided slow sweep: pointer enters window 1 at t=100, exits to desktop at t=400.
        // The spring kicks ~24 % on the first frame (+5 ms) and finishes settling 150 ms later.
        let expected = [(100.0, 1), (400.0, 0)];
        let shown = [
            (96.0, Some((0, 3840))),
            (101.0, Some((0, 3840))),
            (105.0, Some((96, 3160))), // first glide frame towards window 1
            (250.0, Some((400, 1002))), // tail still closing in on window 1
            (398.0, Some((400, 1000))),
            (402.0, Some((400, 999))), // residual 1 px tail away from desktop
            (406.0, Some((300, 1680))), // first glide frame back towards desktop
            (555.0, Some((0, 3840))),
        ];
        let tr = transition_response_latency(&expected, &targets, &shown, 0, tol);
        assert_eq!(tr.missed, 0);
        assert_eq!(tr.values, vec![5.0, 6.0]);

        // Fast sweep: spring turns around mid-flight before reaching window 1, still responds
        // promptly to both entering window 1 and returning to desktop.
        let expected_fast = [(100.0, 1), (150.0, 0), (190.0, 2)];
        let shown_fast = [
            (98.0, Some((0, 3840))),
            (105.0, Some((100, 3100))), // kicks inward towards window 1
            (145.0, Some((320, 1500))), // still mid-flight towards window 1
            (156.0, Some((240, 2100))), // turns outward towards desktop
            (188.0, Some((80, 3300))),  // still mid-flight towards desktop
            (196.0, Some((350, 2900))), // kicks inward towards window 2
        ];
        let tr = transition_response_latency(&expected_fast, &targets, &shown_fast, 0, tol);
        assert_eq!(tr.missed, 0);
        assert_eq!(tr.values, vec![5.0, 6.0, 6.0]);

        // Skipped transition: highlight never leaves desktop for window 1, then enters window 2.
        let shown_skip = [
            (98.0, Some((0, 3840))),
            (105.0, Some((0, 3840))),
            (155.0, Some((0, 3840))), // desktop active after t=150 -> window 1 was missed
            (196.0, Some((300, 3200))),
        ];
        let tr = transition_response_latency(&expected_fast, &targets, &shown_skip, 0, tol);
        assert_eq!(tr.missed, 1);
        assert_eq!(tr.values, vec![5.0, 6.0]);
    }

    #[test]
    fn log_time_stamps() {
        let t = log_time("2026-11-22T10:15:30.250000Z  INFO overlay animation frames=82");
        let want = 1_795_342_530.25;
        assert!(t.is_some_and(|t| (t - want).abs() < 1e-6), "{t:?}");
        assert_eq!(log_time("1970-01-01T00:00:00Z x"), Some(0.0));
        assert_eq!(log_time("  overlay animation"), None);
        assert_eq!(log_time("2026-13-01T00:00:00Z"), None);
    }

    #[test]
    fn drag_lines_are_read() {
        let line = "2026-11-27T10:15:30.250000Z  INFO overlay drag frames=412 ms=1712.5                     longest_gap_ms=8.31 paint_ms_p50=0.4 late_latch=false missed=0                     dxgi_refreshes=410 dxgi_new_frames=408 dxgi_missed=2 dxgi_worst_gap=3                     dxgi_pauses=1 dxgi_unavailable=0 dxgi_resets=0 worst_gap_signal_ms=8.3";
        let d = drag_log(line).unwrap_or_else(|| unreachable!());
        assert_eq!(d.frames, 412);
        assert!((d.longest_gap_ms - 8.31).abs() < 1e-9);
        assert_eq!(d.worst_gap_signal_ms, Some(8.3));
        assert_eq!(
            d.dxgi,
            Some(DxgiRefreshes {
                refreshes: 410,
                new_frames: 408,
                missed: 2,
                worst_gap: 3,
                pauses: 1,
                unavailable: 0,
                resets: 0,
            })
        );
        // An older snip's line, without the statistics or a second frame.
        let old = "2026-11-27T10:15:30Z  INFO overlay drag frames=1 ms=0 longest_gap_ms=0                    missed=0";
        let d = drag_log(old).unwrap_or_else(|| unreachable!());
        assert_eq!((d.frames, d.worst_gap_signal_ms, d.dxgi), (1, None, None));
        assert_eq!(
            drag_log("2026-11-27T10:15:30Z  INFO overlay animation frames=3"),
            None
        );
    }

    #[test]
    fn steady_paths_end_at_the_target() {
        let p = steady_path((0, 0), (300, 0), 500.0, 1000.0);
        assert_eq!(p.len(), 600);
        assert_eq!(p.last(), Some(&(300, 0)));
        assert_eq!(p[0], (1, 0));
        assert!(p.windows(2).all(|w| w[1].0 >= w[0].0));
    }

    #[test]
    fn statistics() {
        let s = stats(&[3.0, 1.0, 2.0, f64::NAN]);
        assert_eq!(
            s,
            Some(Stats {
                p50: 2.0,
                p95: 3.0,
                max: 3.0,
                n: 3
            })
        );
        assert_eq!(stats(&[]), None);
    }
}
