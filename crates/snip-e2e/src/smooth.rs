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
//! - [`transition_response_latency`] does the same for Window mode, where the highlight
//!   jumps from one window to the next.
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
pub(crate) fn tone(actual: [u8; 4], expected: [u8; 4], channel: usize, dim_ratio: f32) -> Tone {
    if actual[..3].iter().all(|&c| c >= WHITE) {
        return Tone::Bright;
    }
    let r = f32::from(actual[channel]) / f32::from(expected[channel].max(1));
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
pub(crate) fn dim_ratio(actual: &[[u8; 4]], expected: &[[u8; 4]], channel: usize) -> f32 {
    let mut r: Vec<f32> = actual
        .iter()
        .zip(expected)
        .filter(|(a, _)| !a[..3].iter().all(|&c| c >= WHITE))
        .map(|(a, e)| f32::from(a[channel]) / f32::from(e[channel].max(1)))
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
pub(crate) const CHANGED_BY: u8 = 3;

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
pub(crate) fn strip_runs(
    actual: &[[u8; 4]],
    expected: &[[u8; 4]],
    spec: &EdgeSpec,
) -> Vec<(u32, u32)> {
    let dim = dim_ratio(actual, expected, spec.channel);
    let marks: Vec<bool> = actual
        .iter()
        .zip(expected)
        .map(|(a, e)| match spec.mark {
            Mark::Inside => tone(*a, *e, spec.channel, dim) == Tone::Bright,
            Mark::Line => tone(*a, *e, spec.channel, dim) != Tone::Dim,
            Mark::Changed => a[spec.channel].abs_diff(e[spec.channel]) > CHANGED_BY,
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
/// A probe on the Text extractor's dashed bottom outline can mistake the first
/// dash for the right edge. A nearby row disagrees in that case, whereas a stale
/// picture shows the same edge on both rows and still counts as a stall.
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
    /// The excuse methods require indices in `1..times.len()` and the same `times`
    /// slice that [`late_frames`] used.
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
        let on_time = |i: usize| {
            let (a, b) = (times[i - 1], times[i]);
            let Some(&window) = windows.iter().find(|&&(s, e)| a >= s && a < e) else {
                return false;
            };
            let k = input_refreshes(moves, window, a, b, refresh);
            snip_on_time(chains, (a, b), refresh, k)
        };
        let n = move_out(&mut self.late_after_at, on_time, &mut self.on_time_at);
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
        let stalled = |i: usize| {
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
        let n = move_out(&mut self.late_after_at, stalled, &mut self.stalled_at);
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
    /// ([`nothing_due`] over `hover`, the gap from frame `i - 1` to frame `i` of `times`,
    /// with the pointer's `crossings` of a window or pattern panel edge, ms): its frame
    /// trace shows no hover present or layer commit between the last one before the gap and
    /// the highlight change that ends it, and that change came right as the pointer crossed.
    /// A highlight's glide that has landed submits nothing until the pointer enters another
    /// zone. Returns how many were left out.
    pub fn excuse_nothing_due(
        &mut self,
        times: &[f64],
        crossings: &[f64],
        hover: &[Vec<HoverFrame>],
        refresh: f64,
    ) -> usize {
        let idle = |i: usize| nothing_due(hover, (times[i - 1], times[i]), crossings, refresh);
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
/// `a` to `b` (ms, the recorder's frame times): on a window with a traced hover frame within
/// [`TRACE_NEAR`] refreshes of the gap, the first hover present or layer commit after `a`
/// (the one ending the gap) follows the window's last hover frame at or before `a` with none
/// in between, that last frame carries positive trace evidence (`HoverFrame::idle_at`) that
/// no further CPU frame or compositor-run animation was due after `a` (older traces without
/// `idle_qpc` stay counted), the closing frame brought a new highlight target
/// (`HoverFrame::highlight`), came within [`CROSSING_NEAR_MS`] of the first of `crossings`
/// (the pointer crossing a traced target boundary or fallback panel edge, ms) later than that
/// last frame, so no earlier crossing went unanswered, and lies at most 1.5
/// refreshes before `b` (shown at the refresh after it). Every window that submitted a hover
/// frame in the gap must show this, and at least one must; false without a trace near the gap.
pub(crate) fn nothing_due(
    hover: &[Vec<HoverFrame>],
    (a, b): (f64, f64),
    crossings: &[f64],
    refresh: f64,
) -> bool {
    if !(refresh.is_finite() && refresh > 0.0 && b > a) {
        return false;
    }
    let (near_from, near_to) = (a - TRACE_NEAR * refresh, b + TRACE_NEAR * refresh);
    let mut idle = false;
    for chain in hover {
        if !chain.iter().any(|f| f.at >= near_from && f.at <= near_to) {
            continue;
        }
        let mut at: Vec<HoverFrame> = chain.clone();
        at.sort_by(|x, y| x.at.total_cmp(&y.at));
        let next = at.partition_point(|f| f.at <= a);
        let Some(&close) = at.get(next).filter(|f| f.at <= b) else {
            // This window submitted nothing in the gap.
            continue;
        };
        // Only a new highlight target can end a quiet spell; a flight tick (`!highlight`)
        // leaves the gap counted as a real stall.
        if !close.highlight {
            return false;
        }
        let Some(&last) = next.checked_sub(1).and_then(|k| at.get(k)) else {
            return false;
        };
        // Positive evidence that nothing was due when the gap began: the previous frame must
        // record `idle_at` (no further CPU frame due) and any compositor-run animation it
        // started must have finished by `a`. Older traces and mid-flight stalls stay counted.
        if !last.idle_at.is_some_and(|t| t <= a) {
            return false;
        }
        let answered = crossings
            .iter()
            .copied()
            .filter(|&c| c > last.at)
            .min_by(f64::total_cmp)
            .is_some_and(|c| (close.at - c).abs() <= CROSSING_NEAR_MS);
        if !answered || b - close.at > 1.5 * refresh {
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
pub(crate) fn snip_kept_pace(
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
        let mut at: Vec<f64> = chain
            .iter()
            .filter_map(|f| f.present.map(|p| p.1))
            .collect();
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
pub(crate) fn input_refreshes(
    moves: &[f64],
    window: (f64, f64),
    a: f64,
    b: f64,
    refresh: f64,
) -> u32 {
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
/// plus half a refresh, `(k + 0.5) * refresh_ms`. [`input_refreshes`] uses sorted
/// `moves` in ms (empty for animations). A move every refresh gives `k = 1`.
/// A 125 Hz mouse on a 240 Hz display gives `k = 2`.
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
    crate::sorted_median(&v)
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
    if !line.contains("capture: overlay shown") && !line.contains("capture: overlay prepared") {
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

/// What [`transition_response_latency`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transitions {
    /// For each state change of the pointer, the time until a frame showed the new state.
    pub values: Vec<f64>,
    /// Changes no frame showed before a later state appeared (or at all).
    pub missed: usize,
    /// For each of `values`: when the state changed and the time of the frame that showed it
    /// (ms).
    pub shown: Vec<(f64, f64)>,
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

/// The log line's UTC time in seconds since 1970.
pub fn log_time(line: &str) -> Option<f64> {
    Some(log_field(line, "utc_ms")?.parse::<u64>().ok()? as f64 / 1000.0)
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
    /// The swap chains' frame statistics.
    pub dxgi: DxgiRefreshes,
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
    let dxgi = DxgiRefreshes {
        refreshes: num("dxgi_refreshes")?,
        new_frames: num("dxgi_new_frames")?,
        missed: num("dxgi_missed")?,
        worst_gap: num("dxgi_worst_gap")?,
        pauses: num("dxgi_pauses")?,
        unavailable: num("dxgi_unavailable")?,
        resets: num("dxgi_resets")?,
    };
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
    /// A new selection, resize or move.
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
    /// QPC timestamp at or after which neither another CPU frame nor any compositor-run
    /// animation was due (`idle_qpc`), when present and idle.
    pub idle_qpc: Option<i64>,
    /// Virtual-desktop horizontal bounds `[left, right)` of the hovered highlight target
    /// (`highlight_left`, `highlight_right`), when traced and hovering a target.
    pub highlight_x: Option<(i32, i32)>,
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
    /// The session's traced frames, every window's.
    pub rows: Vec<TraceRow>,
}

/// A traced frame on the analysis' clock (ms), for [`snip_on_time`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TracedFrame {
    /// When the frame's present returned (when its paint began, if that is not known).
    pub at: f64,
    /// Its present's number and when that present returned, when both are known.
    pub present: Option<(u32, f64)>,
    /// Its swap chain's statistics, with the refresh's time in ms.
    pub shown: Option<TracedShown>,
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

/// One traced hover/highlight frame on the analysis' clock (ms), for [`nothing_due`]:
/// covers both swap-chain presents and `layers_only` compositor commits of `TraceKind::Free`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverFrame {
    /// When the frame was handed to the compositor (the later of its present's and its
    /// commit's return).
    pub at: f64,
    /// It brought a new highlight target (`TraceRow::highlight`).
    pub highlight: bool,
    /// When neither another CPU frame nor any compositor-run animation remained due
    /// (`TraceRow::idle_qpc` in ms); `None` when another CPU frame was still due or on older
    /// traces without the column.
    pub idle_at: Option<f64>,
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

    /// The session's frames per swap chain (one per window, in window order), times
    /// converted to ms by `ms`. Every kind of a window's frames goes in its chain: they
    /// share its marks layer's swap chain and the numbering of its presents. Frames of the
    /// compositor's layers alone ([`TraceRow::layers_only`]) do not: they present nothing.
    pub fn chains(&self, ms: impl Fn(i64) -> f64) -> Vec<Vec<TracedFrame>> {
        let mut out: Vec<Vec<TracedFrame>> = Vec::new();
        for r in self.rows.iter().filter(|r| !r.layers_only) {
            if out.len() <= r.window {
                out.resize_with(r.window + 1, Vec::new);
            }
            out[r.window].push(TracedFrame {
                at: ms(r.present_done_qpc.unwrap_or(r.paint_start_qpc)),
                present: r.present_id.zip(r.present_done_qpc.map(&ms)),
                shown: r.sample.map(|s| TracedShown {
                    present_count: s.present_count,
                    present_refresh_count: s.present_refresh_count,
                    sync_refresh_count: s.sync_refresh_count,
                    sync_at: ms(s.sync_qpc),
                }),
            });
        }
        out.retain(|c| !c.is_empty());
        out
    }

    /// The session's free-pointer hover/highlight frames per window (in window order),
    /// including `layers_only` compositor commits, times converted to ms by `ms`. Used by
    /// [`nothing_due`] so compositor-only zone-line and dim-band flights carry the same
    /// landed-highlight proof as swap-chain frames.
    pub fn hover_frames(&self, ms: impl Fn(i64) -> f64) -> Vec<Vec<HoverFrame>> {
        let mut out: Vec<Vec<HoverFrame>> = Vec::new();
        for r in self.rows.iter().filter(|r| r.kind == TraceKind::Free) {
            let Some(at) = [r.present_done_qpc, r.commit_done_qpc]
                .into_iter()
                .flatten()
                .map(&ms)
                .reduce(f64::max)
            else {
                continue;
            };
            if out.len() <= r.window {
                out.resize_with(r.window + 1, Vec::new);
            }
            out[r.window].push(HoverFrame {
                at,
                highlight: r.highlight,
                idle_at: r.idle_qpc.map(&ms),
            });
        }
        out.retain(|c| !c.is_empty());
        out
    }

    /// Sorted, deduplicated vertical target boundaries (`left` and `right` x-coordinates in
    /// virtual-desktop pixels) recorded on free-pointer hover frames of this session. Empty
    /// on older traces without `highlight_left`/`highlight_right`.
    pub fn highlight_edges(&self) -> Vec<i32> {
        let mut edges = Vec::new();
        for r in self.rows.iter().filter(|r| r.kind == TraceKind::Free) {
            if let Some((left, right)) = r.highlight_x {
                edges.push(left);
                edges.push(right);
            }
        }
        edges.sort_unstable();
        edges.dedup();
        edges
    }
}

/// The sessions of a frame trace file's text. The column line names the columns; without
/// it or a required column nothing is read. A line that does not parse is left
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
        Some(kind),
    ) = (
        col("window"),
        col("paint_start_qpc"),
        col("present_done_qpc"),
        col("present_id"),
        col("present_count"),
        col("present_refresh_count"),
        col("sync_refresh_count"),
        col("sync_qpc"),
        col("kind"),
    )
    else {
        return Vec::new();
    };
    // Columns of newer files, empty (unknown, 0) in older ones.
    let commit = col("commit_done_qpc");
    let highlight = col("highlight");
    let layers_only = col("layers_only");
    let idle_qpc = col("idle_qpc");
    let highlight_left = col("highlight_left");
    let highlight_right = col("highlight_right");
    let flag = |f: &[&str], c: Option<usize>| c.is_some_and(|c| f[c] == "1");
    let mut out: Vec<TraceSession> = Vec::new();
    for line in lines {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('#') {
            if log_field(rest, "qpc_freq").is_some_and(|v| v.parse::<i64>().is_ok()) {
                out.push(TraceSession { rows: Vec::new() });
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
        let Some(kind) = TraceKind::parse(f[kind]) else {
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
            idle_qpc: idle_qpc.and_then(|c| f[c].parse().ok()),
            highlight_x: highlight_left
                .and_then(|c| f[c].parse().ok())
                .zip(highlight_right.and_then(|c| f[c].parse().ok())),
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
pub(crate) const CROSSING_HANDED_MARGIN_MS: f64 = 0.5;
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
pub(crate) fn snip_on_time(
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
        if presents.is_empty() {
            continue;
        }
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
mod tests;
