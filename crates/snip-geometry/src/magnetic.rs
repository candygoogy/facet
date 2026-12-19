//! Opt-in magnetic edge snapping while dragging or resizing a rectangular selection.
//!
//! Pure geometry and contrast sampling: no unsafe code, no Windows calls.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::{Point, Rect};

/// How far from a border an edge snaps, in DIPs.
pub const SNAP_REACH_DIP: f32 = 6.0;
/// Length of the contrast-sampling strip along the selection's side, in DIPs.
pub const SAMPLE_LEN_DIP: f32 = 28.0;
/// Pointer speed below which magnetic snapping engages while dragging, in DIPs per second.
pub const SLOW_SPEED_DIP_PER_S: f32 = 900.0;
/// Distance the pointer must move after an arrow nudge before snapping re-engages, in DIPs.
pub const NUDGE_RELEASE_DIP: f32 = 3.0;
/// Minimum luma difference between adjacent pixels to count as a strong contrast step.
pub const CONTRAST_THRESHOLD: u8 = 24;
/// Minimum luma difference for a long-span subtle UI hairline or card divider (e.g. `#EFF3F4` on
/// `#FFFFFF`, luma delta ~13) when corroborated across at least 80% of the selection's side.
pub const SUBTLE_CONTRAST_THRESHOLD: u8 = 8;
/// Maximum outer-side luma variation allowed for a subtle step to be treated as crisp (rejects
/// smooth photo/UI gradients while keeping flat panels and 1–2 px hairlines).
const SUBTLE_FLAT_MAX: i16 = 4;
/// Maximum number of evenly-spaced points sampled across the interior span for strong edges.
const SPAN_STRONG_SAMPLES: i32 = 64;
/// Maximum number of evenly-spaced points sampled across the interior span for subtle hairlines.
const SPAN_SUBTLE_SAMPLES: i32 = 96;

/// Time window over which pointer speed is measured for [`SnapGate`].
const SPEED_SPAN: Duration = Duration::from_millis(32);
/// Spans shorter than this (coalesced messages in the same tick) yield no speed measurement.
const SPAN_MIN: Duration = Duration::from_millis(1);
/// Maximum samples buffered in [`SnapGate`].
const MAX_SAMPLES: usize = 64;

/// Snapped inclusive pixel coordinates on each axis (`None` when that axis did not snap).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SnapResult {
    /// Snapped vertical edge coordinate (column index), if any.
    pub x: Option<i32>,
    /// Snapped horizontal edge coordinate (row index), if any.
    pub y: Option<i32>,
}

impl SnapResult {
    /// True when neither axis snapped.
    pub fn is_empty(self) -> bool {
        self.x.is_none() && self.y.is_none()
    }

    /// Applies any snapped coordinates onto `p`.
    pub fn apply(self, p: Point) -> Point {
        Point {
            x: self.x.unwrap_or(p.x),
            y: self.y.unwrap_or(p.y),
        }
    }
}

/// Approximate perceptual luma (`0..=255`) of a BGRA pixel (`[b, g, r, a]`).
#[inline]
pub fn luma_bgra(bgra: [u8; 4]) -> u8 {
    let b = u32::from(bgra[0]);
    let g = u32::from(bgra[1]);
    let r = u32::from(bgra[2]);
    ((54 * r + 183 * g + 19 * b + 128) >> 8).min(255) as u8
}

/// Snaps the moving corner (`moving`) of a rectangular selection anchored at `anchor`
/// independently on X and Y within `reach_px` (clamped to at least 1 px).
///
/// Delegates to [`snap_edges`] using the full spans between `anchor` and `moving` on each axis.
pub fn snap_corner(
    anchor: Point,
    moving: Point,
    reach_px: i32,
    sample_len_px: i32,
    window_rects: &[Rect],
    sample_luma: impl Fn(i32, i32) -> Option<u8>,
) -> SnapResult {
    let x_span = (anchor.y.min(moving.y), anchor.y.max(moving.y));
    let y_span = (anchor.x.min(moving.x), anchor.x.max(moving.x));
    snap_edges(
        anchor,
        moving,
        x_span,
        y_span,
        reach_px,
        sample_len_px,
        window_rects,
        sample_luma,
    )
}

/// Which axes [`snap_edges_on`] looks for an edge on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapAxes {
    /// Look for a vertical edge (a column) for `moving.x`.
    pub x: bool,
    /// Look for a horizontal edge (a row) for `moving.y`.
    pub y: bool,
}

impl SnapAxes {
    /// Both axes.
    pub const BOTH: Self = Self { x: true, y: true };
}

/// Snaps the moving edge coordinates (`moving.x`, `moving.y`) of a rectangular selection anchored
/// at `anchor` independently on X and Y within `reach_px` (clamped to at least 1 px), using the
/// explicit orthogonal spans `x_span` (vertical span `[top, bottom]` for snapping vertical X
/// edges) and `y_span` (horizontal span `[left, right]` for snapping horizontal Y edges).
///
/// 1. Checks `window_rects` edges first (vertical left/right edges when the window overlaps
///    `x_span` expanded by `reach_px`; horizontal top/bottom edges when the window overlaps
///    `y_span` expanded by `reach_px`). Window right and bottom bounds are exclusive in [`Rect`],
///    so their inclusive edge pixels are `right - 1` and `bottom - 1`.
/// 2. If no window edge matched on an axis, scans candidate coordinates within
///    `[moving - reach_px ..= moving + reach_px]` using two tiers:
///    - **Tier 1 (Strong step edge, `>= 24` luma):** coherent sign across `>= 60%` of the local
///      `sample_len_px` corner strip OR `>= 70%` of evenly-spaced samples across the interior
///      `12%..88%` of the full side span (so rounded card corners still snap cleanly).
///    - **Tier 2 (Subtle UI hairline / card divider, `>= 8` luma):** when the side span is at
///      least `1.5 * sample_len_px` and no Tier 1 edge matched within reach, checks evenly-spaced
///      samples across the interior `8%..92%` of the full side span for a coherent (`>= 80%`)
///      crisp step or 1–2 px anti-aliased hairline (rejecting smooth gradients via outer-side
///      flatness).
///
/// For a thin 1–2 px border whose inner and outer steps both qualify within `reach_px`, the
/// outer step wins so the border stays inside the captured rectangle.
#[allow(
    clippy::too_many_arguments,
    reason = "pure geometry snap entry point with explicit orthogonal edge spans"
)]
pub fn snap_edges(
    anchor: Point,
    moving: Point,
    x_span: (i32, i32),
    y_span: (i32, i32),
    reach_px: i32,
    sample_len_px: i32,
    window_rects: &[Rect],
    sample_luma: impl Fn(i32, i32) -> Option<u8>,
) -> SnapResult {
    snap_edges_on(
        SnapAxes::BOTH,
        anchor,
        moving,
        x_span,
        y_span,
        reach_px,
        sample_len_px,
        window_rects,
        sample_luma,
    )
}

/// [`snap_edges`] on the axes `axes` names only: an axis left out is not searched (no window
/// edge visited, no brightness sampled) and stays `None`. The other axis snaps exactly as
/// [`snap_edges`] snaps it.
#[allow(
    clippy::too_many_arguments,
    reason = "pure geometry snap entry point with explicit orthogonal edge spans"
)]
pub fn snap_edges_on(
    axes: SnapAxes,
    anchor: Point,
    moving: Point,
    x_span: (i32, i32),
    y_span: (i32, i32),
    reach_px: i32,
    sample_len_px: i32,
    window_rects: &[Rect],
    sample_luma: impl Fn(i32, i32) -> Option<u8>,
) -> SnapResult {
    let reach = reach_px.max(1);
    let sample_len = sample_len_px.max(1);
    let x_span = (x_span.0.min(x_span.1), x_span.0.max(x_span.1));
    let y_span = (y_span.0.min(y_span.1), y_span.0.max(y_span.1));

    let outward_x = moving.x.saturating_sub(anchor.x).signum();
    let outward_y = moving.y.saturating_sub(anchor.y).signum();

    let x = axes.x.then(|| {
        snap_window_x(anchor.x, moving.x, x_span, reach, window_rects).or_else(|| {
            snap_luma_axis(
                moving.x,
                moving.y,
                anchor.y,
                x_span,
                outward_x,
                reach,
                sample_len,
                &sample_luma,
            )
        })
    });

    let y = axes.y.then(|| {
        snap_window_y(anchor.y, moving.y, y_span, reach, window_rects).or_else(|| {
            snap_luma_axis(
                moving.y,
                moving.x,
                anchor.x,
                y_span,
                outward_y,
                reach,
                sample_len,
                |c, along| sample_luma(along, c),
            )
        })
    });

    SnapResult {
        x: x.flatten(),
        y: y.flatten(),
    }
}

/// Result of [`snap_start_point`]: snapped coordinates plus the detected interior direction
/// along each axis (`+1` right/down, `-1` left/up, `0` symmetric/both ways) so the overlay
/// can orient its corner viewfinder bracket cleanly around the element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StartSnapResult {
    /// Snapped vertical edge coordinate (column index), if any.
    pub x: Option<i32>,
    /// Snapped horizontal edge coordinate (row index), if any.
    pub y: Option<i32>,
    /// Horizontal direction the element extends from `x` (`+1` right, `-1` left, `0` both).
    pub dir_x: i8,
    /// Vertical direction the element extends from `y` (`+1` down, `-1` up, `0` both).
    pub dir_y: i8,
}

impl StartSnapResult {
    /// True when neither axis snapped.
    pub fn is_empty(self) -> bool {
        self.x.is_none() && self.y.is_none()
    }

    /// Applies any snapped coordinates onto `p`.
    pub fn apply(self, p: Point) -> Point {
        Point {
            x: self.x.unwrap_or(p.x),
            y: self.y.unwrap_or(p.y),
        }
    }
}

/// A contrast edge found near a start point along one axis.
#[derive(Debug, Clone, Copy)]
struct StartHit {
    /// Boundary index `b` (step between `b - 1` and `b`).
    boundary: i32,
    /// Direction along the orthogonal axis where the edge extends: `+1` (only forward),
    /// `-1` (only backward), or `0` (centered, extends both ways).
    ray_dir: i8,
    /// True when `boundary` is a 1-px hairline ridge (so the pixel itself is `boundary`,
    /// never shifted to `boundary - 1`).
    is_ridge: bool,
}

/// Snaps a starting cursor position `p` before a drag begins (hover preview and mouse-down
/// anchor placement) to nearby window borders, straight UI edges, subtle hairlines, and
/// rounded card corners within `reach_px`.
///
/// 1. Checks `window_rects` edges first (vertical `left`/`right - 1`, horizontal
///    `top`/`bottom - 1`).
/// 2. If no window edge matched on an axis, scans boundaries within `reach_px` for:
///    - **Direct strong edges (`>= 24` luma):** coherent along a centered strip
///      `[along - L/2 .. along + L/2]`, a forward corner ray `[along .. along + L]`, or a
///      backward corner ray `[along - L .. along]`.
///    - **Direct subtle hairlines (`>= 8` luma, e.g. `#EFF3F4` dividers):** coherent (`>= 80%`)
///      crisp step or 1–2 px anti-aliased hairline along a `2 * L` span (rejecting gradients).
///    - **Rounded corners (radius up to ~`L/2`):** if an axis found no direct edge, checks
///      offset rays `[along + skip .. along + skip + L]` and `[along - skip - L .. along - skip]`
///      (`skip = L / 2`, `>= 80%` coherent strong step) and accepts a rounded-corner candidate
///      only when the orthogonal axis also snapped (preventing false snaps in empty whitespace
///      outside a card).
///
/// When both axes snap at a card/box corner, each axis aligns to the interior pixel of the
/// corner (`left`/`top` or `right - 1`/`bottom - 1`) using the orthogonal edge's ray direction.
pub fn snap_start_point(
    p: Point,
    reach_px: i32,
    sample_len_px: i32,
    window_rects: &[Rect],
    sample_luma: impl Fn(i32, i32) -> Option<u8>,
) -> StartSnapResult {
    let reach = reach_px.max(1);
    let sample_len = sample_len_px.max(1);
    let reach_u = reach.unsigned_abs();

    let win_x = snap_window_x_dir(p.x, (p.y, p.y), reach, window_rects);
    let win_y = snap_window_y_dir(p.y, (p.x, p.x), reach, window_rects);

    let (direct_x, rounded_x) = if win_x.is_some() {
        (None, None)
    } else {
        probe_start_axis(p.x, p.y, reach, sample_len, &sample_luma)
    };
    let (direct_y, rounded_y) = if win_y.is_some() {
        (None, None)
    } else {
        probe_start_axis(p.y, p.x, reach, sample_len, |c, along| {
            sample_luma(along, c)
        })
    };

    let has_x_any = win_x.is_some() || direct_x.is_some() || rounded_x.is_some();
    let has_y_any = win_y.is_some() || direct_y.is_some() || rounded_y.is_some();

    let hit_x = direct_x.or_else(|| has_y_any.then_some(rounded_x).flatten());
    let hit_y = direct_y.or_else(|| has_x_any.then_some(rounded_y).flatten());

    let y_ray = hit_y.map_or(0, |h| h.ray_dir);
    let x_ray = hit_x.map_or(0, |h| h.ray_dir);

    let resolve = |hit: StartHit, ortho_ray: i8, coord: i32| -> Option<i32> {
        let pixel = if hit.is_ridge || ortho_ray >= 0 {
            hit.boundary
        } else {
            hit.boundary.saturating_sub(1)
        };
        if pixel.abs_diff(coord) <= reach_u {
            return Some(pixel);
        }
        let alt = if hit.is_ridge {
            hit.boundary
        } else if pixel == hit.boundary {
            hit.boundary.saturating_sub(1)
        } else {
            hit.boundary
        };
        (alt.abs_diff(coord) <= reach_u).then_some(alt)
    };

    let x = win_x
        .map(|(edge, _)| edge)
        .or_else(|| hit_x.and_then(|h| resolve(h, y_ray, p.x)));
    let y = win_y
        .map(|(edge, _)| edge)
        .or_else(|| hit_y.and_then(|h| resolve(h, x_ray, p.y)));
    let dir_x = win_x.map_or(y_ray, |(_, dir)| dir);
    let dir_y = win_y.map_or(x_ray, |(_, dir)| dir);

    StartSnapResult { x, y, dir_x, dir_y }
}

/// Nearest vertical window edge and its interior horizontal direction (`+1` for `left`, `-1` for
/// `right - 1`).
fn snap_window_x_dir(
    moving_x: i32,
    y_span: (i32, i32),
    reach: i32,
    windows: &[Rect],
) -> Option<(i32, i8)> {
    let reach_u = reach.unsigned_abs();
    let mut best: Option<(i32, i8, u32)> = None;
    for w in windows {
        if w.is_empty() {
            continue;
        }
        let span_top = w.top.saturating_sub(reach);
        let span_bottom = w.bottom.saturating_add(reach);
        if y_span.1 < span_top || y_span.0 > span_bottom {
            continue;
        }
        for (edge, dir) in [(w.left, 1i8), (w.right.saturating_sub(1), -1i8)] {
            let dist = edge.abs_diff(moving_x);
            if dist <= reach_u && best.is_none_or(|(_, _, pd)| dist < pd) {
                best = Some((edge, dir, dist));
            }
        }
    }
    best.map(|(edge, dir, _)| (edge, dir))
}

/// Nearest horizontal window edge and its interior vertical direction (`+1` for `top`, `-1` for
/// `bottom - 1`).
fn snap_window_y_dir(
    moving_y: i32,
    x_span: (i32, i32),
    reach: i32,
    windows: &[Rect],
) -> Option<(i32, i8)> {
    let reach_u = reach.unsigned_abs();
    let mut best: Option<(i32, i8, u32)> = None;
    for w in windows {
        if w.is_empty() {
            continue;
        }
        let span_left = w.left.saturating_sub(reach);
        let span_right = w.right.saturating_add(reach);
        if x_span.1 < span_left || x_span.0 > span_right {
            continue;
        }
        for (edge, dir) in [(w.top, 1i8), (w.bottom.saturating_sub(1), -1i8)] {
            let dist = edge.abs_diff(moving_y);
            if dist <= reach_u && best.is_none_or(|(_, _, pd)| dist < pd) {
                best = Some((edge, dir, dist));
            }
        }
    }
    best.map(|(edge, dir, _)| (edge, dir))
}

/// True when `hits` (out of `total` valid samples so far, with `rem` probes remaining) can still
/// reach `coherent / total >= num / den` even if every remaining probe is a hit.
#[inline]
fn can_reach_ratio(hits: u32, total: u32, rem: u32, num: u32, den: u32) -> bool {
    let non_hits = total - hits;
    u64::from(hits.saturating_add(rem)) * u64::from(den - num)
        >= u64::from(non_hits) * u64::from(num)
}

/// Probes one axis around `coord` for a direct start-point edge (strong or subtle) and, as a
/// fallback, a rounded-corner offset ray.
fn probe_start_axis(
    coord: i32,
    along: i32,
    reach: i32,
    sample_len: i32,
    sample_at: impl Fn(i32, i32) -> Option<u8>,
) -> (Option<StartHit>, Option<StartHit>) {
    let strong_thresh = i16::from(CONTRAST_THRESHOLD);
    // Slightly higher threshold on pre-drag hover (10 luma: still catches `#EFF3F4` on
    // `#FFFFFF` at ~13 luma while avoiding false catches on subtle shaded panels).
    let subtle_thresh = i16::from(SUBTLE_CONTRAST_THRESHOLD).max(10);
    let half = sample_len / 2;
    let skip = (sample_len / 2).max(4);
    let subtle_len = (sample_len.saturating_mul(5) / 2).max(20);

    let strong_strip = |b: i32, start: i32, len: i32, num: u32, den: u32| -> bool {
        let mut pos: u32 = 0;
        let mut neg: u32 = 0;
        let mut total: u32 = 0;
        let step = (len / 48).max(1);
        let end = start.saturating_add(len);
        if end <= start {
            return false;
        }
        let max_iters = ((i64::from(end) - i64::from(start) - 1) / i64::from(step) + 1) as u32;
        if max_iters < 4 {
            return false;
        }
        let prev_b = b.saturating_sub(1);
        let mut s = start;
        let mut done: u32 = 0;
        while s < end {
            done += 1;
            if let (Some(a), Some(prev)) = (sample_at(b, s), sample_at(prev_b, s)) {
                total += 1;
                let diff = i16::from(a) - i16::from(prev);
                if diff >= strong_thresh {
                    pos += 1;
                } else if diff <= -strong_thresh {
                    neg += 1;
                }
            }
            let rem = max_iters - done;
            if total + rem < 4
                || (!can_reach_ratio(pos, total, rem, num, den)
                    && !can_reach_ratio(neg, total, rem, num, den))
            {
                return false;
            }
            match s.checked_add(step) {
                Some(next) => s = next,
                None => break,
            }
        }
        let coherent = pos.max(neg);
        total >= 4 && coherent.saturating_mul(den) >= total.saturating_mul(num)
    };

    let subtle_strip = |b: i32, start: i32, len: i32| -> Option<bool> {
        let probes = i64::from(len).min(i64::from(SPAN_SUBTLE_SAMPLES));
        if probes < 8 {
            return None;
        }
        let probes_u = probes as u32;
        let prev_b = b.saturating_sub(1);
        let far_b = b.saturating_sub(2);
        let far3_b = b.saturating_sub(3);
        let next_b = b.saturating_add(1);
        let mut pos: u32 = 0;
        let mut neg: u32 = 0;
        let mut ridges: u32 = 0;
        let mut total: u32 = 0;
        for i in 0..probes {
            let s = (i64::from(start) + i * (i64::from(len) - 1) / (probes - 1)) as i32;
            if let (Some(a), Some(prev)) = (sample_at(b, s), sample_at(prev_b, s)) {
                total += 1;
                let diff1 = i16::from(a) - i16::from(prev);
                if diff1.abs() >= subtle_thresh {
                    let far = sample_at(far_b, s);
                    let outer_calm = far
                        .is_none_or(|f| (i16::from(prev) - i16::from(f)).abs() <= SUBTLE_FLAT_MAX);
                    let is_ridge = sample_at(next_b, s).is_some_and(|next| {
                        let back = i16::from(a) - i16::from(next);
                        back.signum() == diff1.signum() && back.abs() >= subtle_thresh / 2
                    });
                    if outer_calm || is_ridge {
                        if diff1 > 0 {
                            pos += 1;
                        } else {
                            neg += 1;
                        }
                        if is_ridge {
                            ridges += 1;
                        }
                    }
                } else if diff1 != 0
                    && let Some(f) = sample_at(far_b, s)
                {
                    let diff2 = i16::from(a) - i16::from(f);
                    let monotonic = (a < prev && prev < f) || (a > prev && prev > f);
                    if monotonic && diff2.abs() >= subtle_thresh {
                        let far3 = sample_at(far3_b, s);
                        let outer_calm = far3.is_none_or(|f3| {
                            (i16::from(f) - i16::from(f3)).abs() <= SUBTLE_FLAT_MAX
                        });
                        if outer_calm {
                            if diff2 > 0 {
                                pos += 1;
                            } else {
                                neg += 1;
                            }
                        }
                    }
                }
            }
            let rem = probes_u - 1 - i as u32;
            if total + rem < 8
                || (!can_reach_ratio(pos, total, rem, 17, 20)
                    && !can_reach_ratio(neg, total, rem, 17, 20))
            {
                return None;
            }
        }
        let coherent = pos.max(neg);
        if total >= 8 && coherent.saturating_mul(20) >= total.saturating_mul(17) {
            Some(ridges.saturating_mul(2) >= coherent)
        } else {
            None
        }
    };

    // Scan outward by increasing distance from `coord` (`coord - d`, then `coord + d + 1`,
    // both at distance `d` with the smaller boundary winning ties) so the first strong hit
    // is guaranteed optimal and we can skip subtle/rounded scans as soon as a closer match
    // exists.
    let mut best_subtle: Option<StartHit> = None;
    let mut best_rounded: Option<StartHit> = None;

    for d in 0..=reach {
        let cands = [
            coord.checked_sub(d),
            coord.checked_add(d).and_then(|v| v.checked_add(1)),
        ];
        for b in cands.into_iter().flatten() {
            // Direct strong edge: centered, forward (+ray), or backward (-ray). Require 80%
            // coherence so short text strokes and stray icons do not grab the hover preview.
            let fwd = strong_strip(b, along, sample_len, 4, 5);
            let bwd = strong_strip(b, along.saturating_sub(sample_len), sample_len, 4, 5);
            let mid = !fwd && !bwd && strong_strip(b, along.saturating_sub(half), sample_len, 4, 5);
            if fwd || bwd || mid {
                let ray_dir = match (fwd, bwd) {
                    (true, false) => 1,
                    (false, true) => -1,
                    _ => 0,
                };
                return (
                    Some(StartHit {
                        boundary: b,
                        ray_dir,
                        is_ridge: false,
                    }),
                    None,
                );
            }

            if best_subtle.is_none() {
                // Direct subtle UI hairline / divider (centered, forward, or backward).
                let sfwd = subtle_strip(b, along, subtle_len);
                let sbwd = subtle_strip(b, along.saturating_sub(subtle_len), subtle_len);
                let smid = if sfwd.is_none() && sbwd.is_none() {
                    subtle_strip(b, along.saturating_sub(subtle_len / 2), subtle_len)
                } else {
                    None
                };
                if sfwd.is_some() || sbwd.is_some() || smid.is_some() {
                    let ray_dir = match (sfwd.is_some(), sbwd.is_some()) {
                        (true, false) => 1,
                        (false, true) => -1,
                        _ => 0,
                    };
                    let is_ridge =
                        sfwd.unwrap_or(false) || sbwd.unwrap_or(false) || smid.unwrap_or(false);
                    best_subtle = Some(StartHit {
                        boundary: b,
                        ray_dir,
                        is_ridge,
                    });
                } else if best_rounded.is_none() {
                    // Rounded-corner offset ray: skips up to `skip` px of corner arc.
                    let rfwd = strong_strip(b, along.saturating_add(skip), sample_len, 4, 5);
                    let rbwd = strong_strip(
                        b,
                        along.saturating_sub(skip).saturating_sub(sample_len),
                        sample_len,
                        4,
                        5,
                    );
                    if rfwd ^ rbwd {
                        best_rounded = Some(StartHit {
                            boundary: b,
                            ray_dir: if rfwd { 1 } else { -1 },
                            is_ridge: false,
                        });
                    }
                }
            }
        }
    }

    (best_subtle, best_rounded)
}

/// Nearest vertical edge (`left` or `right - 1`) of any non-empty window whose vertical span
/// expanded by `reach` overlaps `y_span`.
fn snap_window_x(
    anchor_x: i32,
    moving_x: i32,
    y_span: (i32, i32),
    reach: i32,
    windows: &[Rect],
) -> Option<i32> {
    let reach_u = reach.unsigned_abs();
    let mut best: Option<(i32, u32)> = None;
    for w in windows {
        if w.is_empty() {
            continue;
        }
        let span_top = w.top.saturating_sub(reach);
        let span_bottom = w.bottom.saturating_add(reach);
        if y_span.1 < span_top || y_span.0 > span_bottom {
            continue;
        }
        for edge in [w.left, w.right.saturating_sub(1)] {
            let dist = edge.abs_diff(moving_x);
            if dist <= reach_u && is_better(edge, dist, best, anchor_x) {
                best = Some((edge, dist));
            }
        }
    }
    best.map(|(edge, _)| edge)
}

/// Nearest horizontal edge (`top` or `bottom - 1`) of any non-empty window whose horizontal span
/// expanded by `reach` overlaps `x_span`.
fn snap_window_y(
    anchor_y: i32,
    moving_y: i32,
    x_span: (i32, i32),
    reach: i32,
    windows: &[Rect],
) -> Option<i32> {
    let reach_u = reach.unsigned_abs();
    let mut best: Option<(i32, u32)> = None;
    for w in windows {
        if w.is_empty() {
            continue;
        }
        let span_left = w.left.saturating_sub(reach);
        let span_right = w.right.saturating_add(reach);
        if x_span.1 < span_left || x_span.0 > span_right {
            continue;
        }
        for edge in [w.top, w.bottom.saturating_sub(1)] {
            let dist = edge.abs_diff(moving_y);
            if dist <= reach_u && is_better(edge, dist, best, anchor_y) {
                best = Some((edge, dist));
            }
        }
    }
    best.map(|(edge, _)| edge)
}

/// True when `candidate` at `dist` beats `best` (strictly closer, or tied and farther outward
/// from `anchor`).
fn is_better(candidate: i32, dist: u32, best: Option<(i32, u32)>, anchor: i32) -> bool {
    match best {
        None => true,
        Some((prev, prev_dist)) => {
            dist < prev_dist
                || (dist == prev_dist && candidate.abs_diff(anchor) > prev.abs_diff(anchor))
        }
    }
}

/// Scans candidate edge coordinates along one axis using two-tier pixel luma contrast steps.
#[allow(
    clippy::too_many_arguments,
    reason = "internal axis scanner parameterized by span, direction, and pixel sampler"
)]
fn snap_luma_axis(
    moving_coord: i32,
    along_start: i32,
    along_anchor: i32,
    edge_span: (i32, i32),
    outward: i32,
    reach: i32,
    sample_len: i32,
    sample_at: impl Fn(i32, i32) -> Option<u8>,
) -> Option<i32> {
    let strip_start = if along_start > along_anchor {
        along_start.saturating_sub(sample_len.saturating_sub(1))
    } else if along_start < along_anchor {
        along_start
    } else {
        along_start.saturating_sub(sample_len / 2)
    };
    let strip_end = strip_start.saturating_add(sample_len);
    // Compare candidate `c` against its outer neighbor (`c + 1` on right/bottom edges, `c - 1`
    // on left/top edges or when anchor == moving) so a border at `c` stays inside the selection.
    let neighbor_offset = if outward > 0 { 1 } else { -1 };
    let span_len = i64::from(edge_span.1) - i64::from(edge_span.0) + 1;
    let strong_thresh = i16::from(CONTRAST_THRESHOLD);
    let subtle_thresh = i16::from(SUBTLE_CONTRAST_THRESHOLD);
    let min_subtle_span = i64::from(sample_len) * 3 / 2;

    // Tier 1: strong contrast step (>= 24 luma) along either the local corner strip (60%
    // coherent) or the interior 12%..88% of the full side span (70% coherent, catching rounded
    // card corners and side-handle resizes).
    let strip_iters = if strip_end > strip_start {
        (i64::from(strip_end) - i64::from(strip_start)) as u32
    } else {
        0
    };
    let qualifies_strong = |c: i32| -> bool {
        let c_out = c.saturating_add(neighbor_offset);
        let mut pos_hits: u32 = 0;
        let mut neg_hits: u32 = 0;
        let mut total: u32 = 0;
        let mut along = strip_start;
        let mut done: u32 = 0;
        let mut local_possible = strip_iters > 0;
        while along < strip_end && local_possible {
            done += 1;
            if let (Some(a), Some(b)) = (sample_at(c, along), sample_at(c_out, along)) {
                total += 1;
                let diff = i16::from(a) - i16::from(b);
                if diff >= strong_thresh {
                    pos_hits += 1;
                } else if diff <= -strong_thresh {
                    neg_hits += 1;
                }
            }
            let rem = strip_iters - done;
            if !can_reach_ratio(pos_hits, total, rem, 3, 5)
                && !can_reach_ratio(neg_hits, total, rem, 3, 5)
            {
                local_possible = false;
                break;
            }
            match along.checked_add(1) {
                Some(next) => along = next,
                None => break,
            }
        }
        if local_possible {
            let coherent = pos_hits.max(neg_hits);
            if total > 0 && coherent.saturating_mul(5) >= total.saturating_mul(3) {
                return true;
            }
        }
        if span_len <= i64::from(sample_len) {
            return false;
        }
        // Interior 12%..88% of the full selection side: avoids rounded corners while keeping
        // full-edge alignment fast (at most SPAN_STRONG_SAMPLES probes).
        let margin = span_len * 3 / 25;
        let inner_lo = i64::from(edge_span.0) + margin;
        let inner_hi = i64::from(edge_span.1) - margin;
        let inner_len = inner_hi - inner_lo + 1;
        if inner_len < 4 {
            return false;
        }
        let probes = inner_len.min(i64::from(SPAN_STRONG_SAMPLES));
        let probes_u = probes as u32;
        let mut span_pos: u32 = 0;
        let mut span_neg: u32 = 0;
        let mut span_total: u32 = 0;
        for i in 0..probes {
            let along = if probes == 1 {
                inner_lo
            } else {
                inner_lo + i * (inner_len - 1) / (probes - 1)
            } as i32;
            if let (Some(a), Some(b)) = (sample_at(c, along), sample_at(c_out, along)) {
                span_total += 1;
                let diff = i16::from(a) - i16::from(b);
                if diff >= strong_thresh {
                    span_pos += 1;
                } else if diff <= -strong_thresh {
                    span_neg += 1;
                }
            }
            let rem = probes_u - 1 - i as u32;
            if !can_reach_ratio(span_pos, span_total, rem, 7, 10)
                && !can_reach_ratio(span_neg, span_total, rem, 7, 10)
            {
                return false;
            }
        }
        let span_coherent = span_pos.max(span_neg);
        span_total > 0 && span_coherent.saturating_mul(10) >= span_total.saturating_mul(7)
    };

    // Tier 2: long-span subtle UI hairline / low-contrast divider (e.g. `#EFF3F4` on `#FFFFFF`,
    // including 1.5–2x DPI anti-aliased CSS hairlines). Requires a side of at least 1.5× the
    // corner strip length, >= 80% coherent direction across the interior 8%..92%, and outer-side
    // flatness (or a 1-px ridge) so smooth gradients never false-snap.
    let qualifies_subtle = |c: i32| -> bool {
        if span_len < min_subtle_span {
            return false;
        }
        let margin = span_len * 2 / 25;
        let inner_lo = i64::from(edge_span.0) + margin;
        let inner_hi = i64::from(edge_span.1) - margin;
        let inner_len = inner_hi - inner_lo + 1;
        if inner_len < 8 {
            return false;
        }
        let probes = inner_len.min(i64::from(SPAN_SUBTLE_SAMPLES));
        let probes_u = probes as u32;
        let off1 = neighbor_offset;
        let off2 = neighbor_offset.saturating_mul(2);
        let off3 = neighbor_offset.saturating_mul(3);
        let c1 = c.saturating_add(off1);
        let c2 = c.saturating_add(off2);
        let c3 = c.saturating_add(off3);
        let c_in = c.saturating_sub(off1);
        let mut pos_hits: u32 = 0;
        let mut neg_hits: u32 = 0;
        let mut total: u32 = 0;
        for i in 0..probes {
            let along = if probes == 1 {
                inner_lo
            } else {
                inner_lo + i * (inner_len - 1) / (probes - 1)
            } as i32;
            if let (Some(a), Some(b)) = (sample_at(c, along), sample_at(c1, along)) {
                total += 1;
                let diff1 = i16::from(a) - i16::from(b);
                if diff1.abs() >= subtle_thresh {
                    let far = sample_at(c2, along);
                    let outer_calm =
                        far.is_none_or(|f| (i16::from(b) - i16::from(f)).abs() <= SUBTLE_FLAT_MAX);
                    let ridge = sample_at(c_in, along).is_some_and(|inner| {
                        let back = i16::from(a) - i16::from(inner);
                        back.signum() == diff1.signum() && back.abs() >= subtle_thresh / 2
                    });
                    if outer_calm || ridge {
                        if diff1 > 0 {
                            pos_hits += 1;
                        } else {
                            neg_hits += 1;
                        }
                    }
                } else if diff1 != 0
                    && let Some(f) = sample_at(c2, along)
                {
                    // 150%-DPI anti-aliased hairline: the step splits across `c -> c+off1 -> c+2*off1`
                    // with `b` strictly between `a` and `f`, settling cleanly on `c+3*off1`.
                    let diff2 = i16::from(a) - i16::from(f);
                    let monotonic = (a < b && b < f) || (a > b && b > f);
                    if monotonic && diff2.abs() >= subtle_thresh {
                        let far3 = sample_at(c3, along);
                        let outer_calm = far3.is_none_or(|f3| {
                            (i16::from(f) - i16::from(f3)).abs() <= SUBTLE_FLAT_MAX
                        });
                        if outer_calm {
                            if diff2 > 0 {
                                pos_hits += 1;
                            } else {
                                neg_hits += 1;
                            }
                        }
                    }
                }
            }
            let rem = probes_u - 1 - i as u32;
            if !can_reach_ratio(pos_hits, total, rem, 4, 5)
                && !can_reach_ratio(neg_hits, total, rem, 4, 5)
            {
                return false;
            }
        }
        let coherent = pos_hits.max(neg_hits);
        total > 0 && coherent.saturating_mul(5) >= total.saturating_mul(4)
    };

    let reach_u = reach.unsigned_abs();
    // Scan outward from `moving_coord` by distance `d` (checking the outward side first on ties
    // when `outward != 0`, or the lower coordinate first when `outward == 0`) so the first
    // strong match terminates immediately and subtle scanning stops once a closest match exists.
    let mut best_strong: Option<i32> = None;
    let mut best_subtle: Option<i32> = None;
    'scan: for d in 0..=reach {
        let cands = if d == 0 {
            [Some(moving_coord), None]
        } else if outward > 0 {
            [moving_coord.checked_add(d), moving_coord.checked_sub(d)]
        } else {
            [moving_coord.checked_sub(d), moving_coord.checked_add(d)]
        };
        for c in cands.into_iter().flatten() {
            if qualifies_strong(c) {
                best_strong = Some(c);
                break 'scan;
            }
            if best_subtle.is_none() && qualifies_subtle(c) {
                best_subtle = Some(c);
            }
        }
    }

    // Prefer a strong Tier 1 edge when one exists within reach; otherwise fall back to a crisp
    // Tier 2 subtle UI hairline. For a thin 1–2 px border whose inner and outer contrast steps
    // both qualify within reach, prefer the outer step so the border stays inside the capture.
    let (mut chosen, used_strong) = match (best_strong, best_subtle) {
        (Some(c), _) => (c, true),
        (None, Some(c)) => (c, false),
        (None, None) => return None,
    };
    if outward != 0 {
        let base = chosen;
        let base_dist = base.abs_diff(moving_coord);
        for k in 1..=2 {
            let outer = base.saturating_add(outward.saturating_mul(k));
            let outer_dist = outer.abs_diff(moving_coord);
            // Any coordinate strictly closer to `moving_coord` than `base` (or tied with `base`
            // on the outward side, which the scan visits first) was already checked and rejected.
            if outer_dist > reach_u
                || outer_dist < base_dist
                || (outer_dist == base_dist && outer != base)
            {
                continue;
            }
            if if used_strong {
                qualifies_strong(outer)
            } else {
                qualifies_subtle(outer)
            } {
                chosen = outer;
            }
        }
    }
    Some(chosen)
}

#[derive(Debug, Clone, Copy)]
struct SpeedSample {
    at: Point,
    time: Instant,
    step_dip: f32,
}

/// Pure gate deciding when magnetic edge snapping is allowed during a drag or on release:
/// - Bypassed whenever Ctrl is held (including on release).
/// - Bypassed after an arrow-key nudge until the pointer moves at least [`NUDGE_RELEASE_DIP`]
///   from the nudged position (including on release).
/// - While dragging, allowed only when pointer speed is below [`SLOW_SPEED_DIP_PER_S`]; on
///   release, allowed regardless of speed (unless bypassed by Ctrl or nudge).
#[derive(Debug, Default)]
pub struct SnapGate {
    samples: VecDeque<SpeedSample>,
    nudge_origin: Option<Point>,
}

impl SnapGate {
    /// Starts a fresh drag at `at` at time `now`.
    pub fn begin_drag(&mut self, at: Point, now: Instant) {
        self.samples.clear();
        self.samples.push_back(SpeedSample {
            at,
            time: now,
            step_dip: 0.0,
        });
    }

    /// Ends the current drag, clearing speed history and any nudge suppression.
    pub fn end_drag(&mut self) {
        self.samples.clear();
        self.nudge_origin = None;
    }

    /// Records an arrow-key nudge to `nudged_at`: suppresses snapping until the pointer moves
    /// at least [`NUDGE_RELEASE_DIP`] from `nudged_at`.
    pub fn on_nudge(&mut self, nudged_at: Point) {
        self.samples.clear();
        self.nudge_origin = Some(nudged_at);
    }

    /// Whether snapping is currently suppressed by a recent arrow-key nudge.
    pub fn nudge_suppressed(&self) -> bool {
        self.nudge_origin.is_some()
    }

    /// Clears nudge suppression if `at` is at least [`NUDGE_RELEASE_DIP`] from the nudged point.
    pub fn release_nudge_if_moved(&mut self, at: Point, scale_percent: u32) {
        if let Some(origin) = self.nudge_origin
            && dist_dip(origin, at, scale_percent) >= NUDGE_RELEASE_DIP
        {
            self.nudge_origin = None;
        }
    }

    /// Records a pointer move to `at` at `now`, updating speed history and releasing nudge
    /// suppression once the pointer has moved at least [`NUDGE_RELEASE_DIP`].
    pub fn record_move(&mut self, at: Point, scale_percent: u32, now: Instant) {
        self.release_nudge_if_moved(at, scale_percent);
        let step_dip = self
            .samples
            .back()
            .map_or(0.0, |prev| dist_dip(prev.at, at, scale_percent));
        if self.samples.len() == MAX_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(SpeedSample {
            at,
            time: now,
            step_dip,
        });
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|second| now.saturating_duration_since(second.time) >= SPEED_SPAN)
        {
            self.samples.pop_front();
        }
    }

    /// Recent pointer speed in DIPs per second over [`SPEED_SPAN`], or `None` when fewer than
    /// two samples exist or the elapsed span is shorter than 1 ms.
    pub fn speed_dip_per_s(&self, now: Instant) -> Option<f32> {
        let first = self.samples.front()?;
        if self.samples.len() < 2 {
            return None;
        }
        let elapsed = now.saturating_duration_since(first.time);
        if elapsed < SPAN_MIN {
            return None;
        }
        if elapsed <= SPEED_SPAN {
            let path: f32 = self.samples.iter().skip(1).map(|s| s.step_dip).sum();
            return Some(path / elapsed.as_secs_f32());
        }
        let cutoff = now.checked_sub(SPEED_SPAN)?;
        let anchor = self.samples.iter().rposition(|s| s.time <= cutoff)?;
        let before = self.samples.get(anchor)?;
        let after = self.samples.get(anchor + 1)?;
        let seg_dt = after.time.saturating_duration_since(before.time);
        let first_part = if seg_dt.is_zero() {
            after.step_dip
        } else {
            let inside = after.time.saturating_duration_since(cutoff);
            after.step_dip * (inside.as_secs_f32() / seg_dt.as_secs_f32())
        };
        let rest: f32 = self
            .samples
            .iter()
            .skip(anchor + 2)
            .map(|s| s.step_dip)
            .sum();
        Some((first_part + rest) / SPEED_SPAN.as_secs_f32())
    }

    /// True when magnetic snapping may run now.
    pub fn allows_snap(&self, ctrl_held: bool, on_release: bool, now: Instant) -> bool {
        if ctrl_held || self.nudge_origin.is_some() {
            return false;
        }
        if on_release {
            return true;
        }
        self.speed_dip_per_s(now)
            .is_none_or(|speed| speed < SLOW_SPEED_DIP_PER_S)
    }
}

/// Euclidean distance between `a` and `b` in DIPs at `scale_percent`.
fn dist_dip(a: Point, b: Point, scale_percent: u32) -> f32 {
    let dx = (i64::from(b.x) - i64::from(a.x)) as f32;
    let dy = (i64::from(b.y) - i64::from(a.y)) as f32;
    let scale = scale_percent.max(1) as f32 / 100.0;
    dx.hypot(dy) / scale
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn snaps_within_6_px_to_window_border() {
        let win = rect(100, 100, 500, 400);
        // Dragging down-right towards bottom-right of `win` (inclusive corner 499, 399), 4 px off.
        let res = snap_corner(pt(100, 100), pt(495, 395), 6, 28, &[win], |_, _| None);
        assert_eq!(
            res,
            SnapResult {
                x: Some(499),
                y: Some(399),
            }
        );
        assert_eq!(
            Rect::from_points(pt(100, 100), res.apply(pt(495, 395))),
            win
        );

        // Dragging up-left towards top-left of `win` (inclusive corner 100, 100), 6 px off.
        let res_tl = snap_corner(pt(499, 399), pt(106, 106), 6, 28, &[win], |_, _| None);
        assert_eq!(
            res_tl,
            SnapResult {
                x: Some(100),
                y: Some(100),
            }
        );
    }

    #[test]
    fn snaps_to_high_contrast_box_edge_choosing_outer_step() {
        // A box spanning inclusive pixels x = 100..=300, y = 100..=250 with a 1-px dark border
        // (luma 20) around a bright interior (luma 200) on a white background (luma 240).
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..600).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            let on_border = ((x == 100 || x == 300) && (100..=250).contains(&y))
                || ((y == 100 || y == 250) && (100..=300).contains(&x));
            if on_border {
                Some(20)
            } else if (101..=299).contains(&x) && (101..=249).contains(&y) {
                Some(200)
            } else {
                Some(240)
            }
        };

        // Dragging down-right from (100, 100) to (297, 247): closer to inner step (299, 249),
        // but outer step (300, 250) must win so the 1-px border stays INSIDE the capture.
        let res = snap_corner(pt(100, 100), pt(297, 247), 6, 28, &[], luma);
        assert_eq!(
            res,
            SnapResult {
                x: Some(300),
                y: Some(250),
            }
        );

        // Dragging up-left from (300, 250) to (103, 103): closer to inner step (101, 101),
        // but outer step (100, 100) must win so the 1-px border stays INSIDE the capture.
        let res_tl = snap_corner(pt(300, 250), pt(103, 103), 6, 28, &[], luma);
        assert_eq!(
            res_tl,
            SnapResult {
                x: Some(100),
                y: Some(100),
            }
        );
    }

    #[test]
    fn ignores_short_text_like_speckles() {
        // Sparse 6-px glyphs every 20 px on a light background: far under 60% of a 28-px strip.
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..600).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            let glyph = (x == 200 && (y % 20) < 6) || (y == 200 && (x % 20) < 6);
            Some(if glyph { 20 } else { 240 })
        };

        let res = snap_corner(pt(100, 100), pt(198, 198), 6, 28, &[], luma);
        assert_eq!(res, SnapResult { x: None, y: None });
    }

    #[test]
    fn ignores_borders_beyond_reach() {
        let win = rect(100, 100, 500, 400);
        // 10 px away from window right/bottom (499, 399), beyond reach = 6.
        let res_win = snap_corner(pt(100, 100), pt(489, 389), 6, 28, &[win], |_, _| None);
        assert_eq!(res_win, SnapResult { x: None, y: None });

        // High-contrast vertical border at x = 300, pointer at x = 290 (10 px away > reach 6).
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..600).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            Some(if x <= 300 && y <= 300 { 30 } else { 240 })
        };
        let res_img = snap_corner(pt(100, 100), pt(290, 290), 6, 28, &[], luma);
        assert_eq!(res_img, SnapResult { x: None, y: None });
    }

    #[test]
    fn snap_gate_respects_speed_ctrl_and_nudge() {
        let mut gate = SnapGate::default();
        let t0 = Instant::now();
        gate.begin_drag(pt(100, 100), t0);

        // Slow drag (10 DIP over 20 ms = 500 DIP/s < 900): allowed.
        let t1 = t0 + Duration::from_millis(20);
        gate.record_move(pt(110, 100), 100, t1);
        assert!(gate.allows_snap(false, false, t1));
        // Ctrl held bypasses snapping even when slow or on release.
        assert!(!gate.allows_snap(true, false, t1));
        assert!(!gate.allows_snap(true, true, t1));

        // Fast drag (60 DIP over 20 ms = 3000 DIP/s > 900): suppressed during drag, allowed on release.
        let t2 = t1 + Duration::from_millis(20);
        gate.record_move(pt(170, 100), 100, t2);
        assert!(!gate.allows_snap(false, false, t2));
        assert!(gate.allows_snap(false, true, t2));

        // Arrow nudge suppresses snapping (even on release) until mouse moves >= 3 DIP.
        gate.on_nudge(pt(171, 100));
        assert!(gate.nudge_suppressed());
        let t3 = t2 + Duration::from_millis(20);
        gate.record_move(pt(173, 100), 100, t3); // 2 DIP < 3 DIP
        assert!(gate.nudge_suppressed());
        assert!(!gate.allows_snap(false, false, t3));
        assert!(!gate.allows_snap(false, true, t3));

        // At 150% DPI, 3 DIP = 4.5 px: moving 4 px from (171, 100) stays suppressed; 5 px releases.
        gate.record_move(pt(175, 100), 150, t3 + Duration::from_millis(10));
        assert!(gate.nudge_suppressed());
        let t4 = t3 + Duration::from_millis(30);
        gate.record_move(pt(176, 100), 150, t4);
        assert!(!gate.nudge_suppressed());
        assert!(gate.allows_snap(false, false, t4));
    }

    #[test]
    fn ignores_alternating_high_contrast_texture_noise() {
        // Every adjacent pixel pair has a 200-luma step, but its sign alternates row by row
        // (checkerboard / texture noise) rather than forming a real UI border.
        let checkerboard = |x: i32, y: i32| -> Option<u8> {
            if !(0..600).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            Some(if (x + y) & 1 == 0 { 20 } else { 220 })
        };
        let res = snap_corner(pt(100, 100), pt(300, 300), 6, 28, &[], checkerboard);
        assert_eq!(res, SnapResult { x: None, y: None });
    }

    #[test]
    fn snaps_to_subtle_horizontal_hairline_dividers_on_white() {
        // Subtle 1-px light-grey dividers (`#EFF3F4` -> luma 242) on pure white (`#FFFFFF` -> 255),
        // matching X/Twitter post separators at y = 100 and y = 400.
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            Some(if y == 100 || y == 400 { 242 } else { 255 })
        };

        // Dragging downward near bottom hairline (y = 397 -> snaps to 400).
        let down = snap_corner(pt(50, 100), pt(550, 397), 6, 28, &[], luma);
        assert_eq!(down.y, Some(400));

        // Dragging upward near top hairline (y = 103 -> snaps to 100).
        let up = snap_corner(pt(550, 400), pt(50, 103), 6, 28, &[], luma);
        assert_eq!(up.y, Some(100));
    }

    #[test]
    fn snaps_to_antialiased_high_dpi_subtle_hairline() {
        // 150% DPI anti-aliased CSS hairline: 255 -> 243 (y=300) -> 249 (y=301) -> 255.
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            Some(match y {
                300 => 243,
                301 => 249,
                _ => 255,
            })
        };
        let res = snap_corner(pt(50, 100), pt(550, 297), 6, 28, &[], luma);
        assert!(matches!(res.y, Some(300 | 301)), "got {:?}", res.y);
    }

    #[test]
    fn snaps_to_rounded_card_top_and_bottom_edges() {
        // Dark photo card spanning x = 100..=500, y = 120..=360 with 20-px rounded corners
        // (empty white in the 20x20 corner squares, so a local corner-only strip misses it).
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            let in_box = (100..=500).contains(&x) && (120..=360).contains(&y);
            let in_corner = !(120..=480).contains(&x) && !(140..=340).contains(&y);
            Some(if in_box && !in_corner { 45 } else { 255 })
        };
        // Dragging down-right near bottom-right corner (500, 360) -> snaps cleanly on BOTH X and Y.
        let br = snap_corner(pt(100, 120), pt(497, 357), 6, 28, &[], luma);
        assert_eq!(
            br,
            SnapResult {
                x: Some(500),
                y: Some(360),
            }
        );
        // Dragging up-left near top-left corner (100, 120) -> snaps cleanly on BOTH X and Y.
        let tl = snap_corner(pt(500, 360), pt(103, 123), 6, 28, &[], luma);
        assert_eq!(
            tl,
            SnapResult {
                x: Some(100),
                y: Some(120),
            }
        );
    }

    #[test]
    fn rejects_smooth_luminance_gradient() {
        // Smooth vertical ramp stepping by 9 luma per row: never a crisp UI border.
        let ramp = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            let v = (255 - (y.clamp(100, 128) - 100) * 9).clamp(0, 255) as u8;
            Some(v)
        };
        let res = snap_corner(pt(50, 50), pt(550, 114), 6, 28, &[], ramp);
        assert_eq!(res.y, None);
    }

    #[test]
    fn snap_edges_uses_full_span_for_side_handle_resize() {
        // Horizontal hairline at y = 200 across x = 100..=500, interrupted by a 40-px icon gap
        // right where the user grabbed the top handle (x = 280..=320).
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            let on_line = y == 200 && (100..=500).contains(&x) && !(280..=320).contains(&x);
            Some(if on_line { 242 } else { 255 })
        };
        let res = snap_edges(
            pt(100, 400),
            pt(300, 203),
            (203, 400),
            (100, 500),
            6,
            28,
            &[],
            luma,
        );
        assert_eq!(res.y, Some(200));
    }

    #[test]
    fn start_point_snaps_all_four_sharp_card_corners_to_interior_pixels() {
        let card = rect(100, 120, 600, 400);
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            Some(if card.contains(pt(x, y)) { 40 } else { 255 })
        };
        assert_eq!(
            snap_start_point(pt(103, 123), 6, 28, &[], luma),
            StartSnapResult {
                x: Some(100),
                y: Some(120),
                dir_x: 1,
                dir_y: 1,
            }
        );
        assert_eq!(
            snap_start_point(pt(596, 123), 6, 28, &[], luma),
            StartSnapResult {
                x: Some(599),
                y: Some(120),
                dir_x: -1,
                dir_y: 1,
            }
        );
        assert_eq!(
            snap_start_point(pt(103, 396), 6, 28, &[], luma),
            StartSnapResult {
                x: Some(100),
                y: Some(399),
                dir_x: 1,
                dir_y: -1,
            }
        );
        assert_eq!(
            snap_start_point(pt(596, 396), 6, 28, &[], luma),
            StartSnapResult {
                x: Some(599),
                y: Some(399),
                dir_x: -1,
                dir_y: -1,
            }
        );
    }

    #[test]
    fn start_point_snaps_rounded_card_corners_and_ignores_outer_whitespace() {
        // Card [100, 120, 600, 400) with 16-px rounded corners (the exact corners are white).
        let r = 16i32;
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            if !(100..600).contains(&x) || !(120..400).contains(&y) {
                return Some(255);
            }
            let cx = if x < 100 + r {
                100 + r
            } else if x > 599 - r {
                599 - r
            } else {
                x
            };
            let cy = if y < 120 + r {
                120 + r
            } else if y > 399 - r {
                399 - r
            } else {
                y
            };
            let dx = x - cx;
            let dy = y - cy;
            Some(if dx * dx + dy * dy <= r * r { 40 } else { 255 })
        };
        assert_eq!(
            snap_start_point(pt(102, 122), 6, 28, &[], luma),
            StartSnapResult {
                x: Some(100),
                y: Some(120),
                dir_x: 1,
                dir_y: 1,
            }
        );
        assert_eq!(
            snap_start_point(pt(597, 397), 6, 28, &[], luma),
            StartSnapResult {
                x: Some(599),
                y: Some(399),
                dir_x: -1,
                dir_y: -1,
            }
        );
        // 25 px above the card in empty whitespace: must NOT false-snap onto x = 100.
        assert_eq!(
            snap_start_point(pt(102, 95), 6, 28, &[], luma),
            StartSnapResult::default()
        );
    }

    #[test]
    fn start_point_snaps_subtle_divider_intersection_and_rejects_gradient() {
        let luma = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            let on_div =
                (x == 60 && (40..=500).contains(&y)) || (y == 120 && (60..=660).contains(&x));
            Some(if on_div { 242 } else { 255 })
        };
        let hit = snap_start_point(pt(63, 123), 6, 28, &[], luma);
        assert_eq!((hit.x, hit.y), (Some(60), Some(120)));

        let ramp = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            let v = (255 - (y.clamp(100, 128) - 100) * 9).clamp(0, 255) as u8;
            Some(v)
        };
        assert_eq!(
            snap_start_point(pt(200, 114), 6, 28, &[], ramp),
            StartSnapResult::default()
        );
    }

    #[test]
    fn snap_edges_tie_breaking_and_strong_over_subtle_priority() {
        // Two symmetric strong edges at x = 197 and x = 203 around moving x = 200 (dist 3 each):
        // outward > 0 (anchor at 100) picks 203; outward < 0 (anchor at 300) picks 197.
        let luma_sym = |x: i32, y: i32| -> Option<u8> {
            if !(0..600).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            Some(if (198..=203).contains(&x) { 30 } else { 240 })
        };
        let right = snap_edges(
            pt(100, 100),
            pt(200, 200),
            (100, 200),
            (100, 200),
            6,
            28,
            &[],
            luma_sym,
        );
        assert_eq!(right.x, Some(203));
        let left = snap_edges(
            pt(300, 100),
            pt(200, 200),
            (100, 200),
            (200, 300),
            6,
            28,
            &[],
            luma_sym,
        );
        assert_eq!(left.x, Some(198));

        // Subtle hairline right at y = 300 (dist 0) vs strong edge at y = 304 (dist 4 <= reach 6):
        // strong Tier 1 edge must still beat closer subtle Tier 2 hairline.
        let luma_tiers = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            Some(if y >= 305 {
                40
            } else if y == 300 {
                242
            } else {
                255
            })
        };
        let res = snap_corner(pt(50, 100), pt(550, 300), 6, 28, &[], luma_tiers);
        assert_eq!(res.y, Some(304));
        let start_res = snap_start_point(pt(300, 300), 6, 28, &[], luma_tiers);
        assert_eq!(start_res.y, Some(305));
    }

    #[test]
    fn magnetic_handles_extreme_coordinates_and_exact_coherence_boundary() {
        // Extreme i32 coordinates must never panic or overflow in snap_edges / snap_start_point / SnapGate.
        assert_eq!(
            snap_corner(
                pt(i32::MIN, i32::MIN),
                pt(i32::MAX, i32::MAX),
                6,
                28,
                &[],
                |_, _| None
            ),
            SnapResult::default()
        );
        assert_eq!(
            snap_start_point(pt(i32::MAX, i32::MIN), 6, 28, &[], |_, _| None),
            StartSnapResult::default()
        );
        let mut gate = SnapGate::default();
        let t0 = Instant::now();
        gate.begin_drag(pt(i32::MIN, 0), t0);
        gate.record_move(pt(i32::MAX, 0), 100, t0 + Duration::from_millis(10));
        assert!(
            gate.speed_dip_per_s(t0 + Duration::from_millis(10))
                .is_some()
        );

        // Exact 60% local strip boundary (17/28 = 60.7% passes; 16/28 = 57.1% fails) on a 28-px strip.
        let make_luma = |hits: i32| {
            move |x: i32, y: i32| -> Option<u8> {
                if !(0..600).contains(&x) || !(0..600).contains(&y) {
                    return None;
                }
                // Strip runs y = 173..=200 (28 px). Put the step on the LAST `hits` rows so
                // early-abort is maximally exercised on the leading misses.
                let in_hit = y > 200 - hits && y <= 200;
                Some(if in_hit && x <= 200 { 30 } else { 240 })
            }
        };
        let pass = snap_edges(
            pt(100, 173),
            pt(199, 200),
            (173, 200),
            (100, 199),
            6,
            28,
            &[],
            make_luma(17),
        );
        assert_eq!(pass.x, Some(200));
        let fail = snap_edges(
            pt(100, 173),
            pt(199, 200),
            (173, 200),
            (100, 199),
            6,
            28,
            &[],
            make_luma(16),
        );
        assert_eq!(fail.x, None);
    }

    /// The overlay's drag geometry for resize handle `handle` of `original`, grabbed at
    /// `start` and now at `raw`: anchor, moving point, spans, and which axes move.
    fn handle_drag(
        handle: crate::Handle,
        original: Rect,
        start: Point,
        raw: Point,
    ) -> (Point, Point, (i32, i32), (i32, i32), bool, bool) {
        use crate::Handle;
        let (dx, dy) = (raw.x - start.x, raw.y - start.y);
        let moves_w = matches!(handle, Handle::W | Handle::NW | Handle::SW);
        let moves_e = matches!(handle, Handle::E | Handle::NE | Handle::SE);
        let moves_n = matches!(handle, Handle::N | Handle::NW | Handle::NE);
        let moves_s = matches!(handle, Handle::S | Handle::SW | Handle::SE);
        let (orig_r, orig_b) = (original.right - 1, original.bottom - 1);
        let mx = if moves_w {
            original.left + dx
        } else if moves_e {
            orig_r + dx
        } else {
            raw.x.clamp(original.left, orig_r)
        };
        let my = if moves_n {
            original.top + dy
        } else if moves_s {
            orig_b + dy
        } else {
            raw.y.clamp(original.top, orig_b)
        };
        let ax = if moves_w { orig_r } else { original.left };
        let ay = if moves_n { orig_b } else { original.top };
        let x_span = if moves_n || moves_s {
            (ay.min(my), ay.max(my))
        } else {
            (original.top, orig_b)
        };
        let y_span = if moves_w || moves_e {
            (ax.min(mx), ax.max(mx))
        } else {
            (original.left, orig_r)
        };
        (
            pt(ax, ay),
            pt(mx, my),
            x_span,
            y_span,
            moves_w || moves_e,
            moves_n || moves_s,
        )
    }

    /// Replays every resize handle across window borders, card edges and hairlines, with
    /// and without a ready picture and with each axis held by a guide or free: searching
    /// only the axes the overlay keeps gives exactly the edges [`snap_edges`] gives on them,
    /// with fewer brightness samples.
    #[test]
    fn snapping_only_the_wanted_axes_matches_both_with_fewer_samples() {
        use crate::Handle;
        use std::cell::Cell;
        let windows = [rect(90, 70, 410, 330), rect(300, 200, 700, 520)];
        let card = rect(150, 120, 380, 300);
        let scene = |x: i32, y: i32| -> Option<u8> {
            if !(0..800).contains(&x) || !(0..600).contains(&y) {
                return None;
            }
            let hairline = y == 400 || x == 520;
            Some(if card.contains(pt(x, y)) {
                40
            } else if hairline {
                240
            } else {
                255
            })
        };
        let original = rect(200, 160, 460, 380);
        let handles = [
            Handle::N,
            Handle::S,
            Handle::E,
            Handle::W,
            Handle::NE,
            Handle::NW,
            Handle::SE,
            Handle::SW,
        ];
        let (mut both_samples, mut wanted_samples) = (0usize, 0usize);
        let mut moves = 0usize;
        for ready in [true, false] {
            let samples = Cell::new(0usize);
            let luma = |x: i32, y: i32| {
                samples.set(samples.get() + 1);
                if ready { scene(x, y) } else { None }
            };
            for handle in handles {
                let start = pt(
                    match handle {
                        Handle::W | Handle::NW | Handle::SW => original.left,
                        Handle::E | Handle::NE | Handle::SE => original.right - 1,
                        _ => (original.left + original.right) / 2,
                    },
                    match handle {
                        Handle::N | Handle::NW | Handle::NE => original.top,
                        Handle::S | Handle::SW | Handle::SE => original.bottom - 1,
                        _ => (original.top + original.bottom) / 2,
                    },
                );
                for step in -110..=110 {
                    let raw = pt(start.x + step, start.y + step * 3 / 4);
                    let (anchor, moving, x_span, y_span, moves_x, moves_y) =
                        handle_drag(handle, original, start, raw);
                    for (held_x, held_y) in [(false, false), (true, false), (false, true)] {
                        let axes = SnapAxes {
                            x: moves_x && !held_x,
                            y: moves_y && !held_y,
                        };
                        if !moves_x && !moves_y || (held_x && !moves_x) || (held_y && !moves_y) {
                            continue;
                        }
                        moves += 1;
                        samples.set(0);
                        let both =
                            snap_edges(anchor, moving, x_span, y_span, 6, 28, &windows, luma);
                        both_samples += samples.get();
                        samples.set(0);
                        let wanted = snap_edges_on(
                            axes, anchor, moving, x_span, y_span, 6, 28, &windows, luma,
                        );
                        wanted_samples += samples.get();
                        let expected = SnapResult {
                            x: both.x.filter(|_| axes.x),
                            y: both.y.filter(|_| axes.y),
                        };
                        assert_eq!(wanted, expected, "{handle:?} {raw:?} {axes:?} {ready}");
                        if axes == SnapAxes::BOTH {
                            assert_eq!(wanted, both);
                        }
                        if !axes.x && !axes.y {
                            assert_eq!(samples.get(), 0, "{handle:?}: nothing to search");
                        }
                    }
                }
            }
        }
        eprintln!("{moves} moves: {both_samples} samples on both axes, {wanted_samples} wanted");
        assert!(wanted_samples < both_samples);
    }
}
