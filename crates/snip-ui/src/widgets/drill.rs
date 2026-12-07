//! WinUI 3 drill-in / drill-out navigation between Home and Settings, engineered for GPUI
//! without layout-box inset squeezing:
//!
//! - **Zero layout thrash / zero text re-wrap:** views keep their true layout dimensions
//!   throughout the window resize glide (never faking scale via shrinking/growing `left/right`
//!   or `top/bottom` insets).
//! - **Crisp sub-300 ms choreography:** the incoming view settles over [`ENTER`] (`250 ms`) on
//!   [`open_at`] (`cubic-bezier(0.2, 0.0, 0.1, 1.0)` — finite initial velocity so 240 Hz frames
//!   launch smoothly without an infinite-slope frame-1 jump), while the outgoing view dissolves
//!   over [`LEAVE`] (`90 ms`) on [`accelerate_at`] so the two views never muddy each other's text.
//! - **Tight cascade (`stagger`):** drilling into Settings (and opening Welcome) cascades the
//!   first [`STAGGER_MAX`] items by [`STAGGER_STEP`] (`14 ms`), each rising [`STAGGER_RISE`]
//!   (`8 DIPs`) over [`STAGGER_SPAN`] (`180 ms`) so [`stagger_end`] lands at exactly `250 ms`
//!   alongside the window glide.
//! - **Mid-flight interruptibility:** reversing mid-turn retargets smoothly from the live
//!   opacity and title-bar progress (`entering_from`, `leaving_from`, `title_progress`) with
//!   proportionally scaled duration and zero visual pop.
//!
//! Everything here is a pure function of elapsed time so frames evaluate deterministically and
//! tests can verify every curve and interruption point.

use std::time::Duration;

use gpui::{AnyElement, IntoElement, ParentElement as _, Styled as _, div, px};

use super::motion::{NORMAL, accelerate_at, open_at};

/// How long the incoming view (and the window resize glide) takes to settle from rest (`250 ms`).
pub const ENTER: Duration = NORMAL;
/// How long the outgoing view takes to dissolve from full opacity (`90 ms`, accelerate).
pub const LEAVE: Duration = Duration::from_millis(90);
/// Subtle upward settle distance (in DIPs) for Home when drilling back out from Settings.
/// Settings stays vertically flush (`0.0`) so its Plane-2 top border never detaches from the
/// 38-DIP title bar while its inner items cascade via [`stagger`].
pub const SLIDE_Y: f32 = 6.0;

/// Delay between consecutive staggered items (`14 ms`).
pub const STAGGER_STEP: Duration = Duration::from_millis(14);
/// Number of items that stagger individually; subsequent items rise with the last one.
pub const STAGGER_MAX: usize = 6;
/// Rise duration of each staggered item (`180 ms` on [`open_at`]).
pub const STAGGER_SPAN: Duration = Duration::from_millis(180);
/// Upward travel of each staggered item, in DIPs.
pub const STAGGER_RISE: f32 = 8.0;

/// Minimum fraction of [`ENTER`] used when reversing an almost-finished turn so short reversals
/// stay smooth rather than snapping in a single frame.
const MIN_TURN_SHARE: f32 = 0.45;
/// Minimum fraction of [`LEAVE`] used when fading out a partially-entered view on reversal.
const MIN_LEAVE_SHARE: f32 = 0.35;

/// Total duration until the last staggered item has settled (`5 * 14 + 180 = 250 ms`).
pub fn stagger_end() -> Duration {
    STAGGER_STEP * (STAGGER_MAX as u32 - 1) + STAGGER_SPAN
}

/// Which direction a turn moves in the hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drill {
    /// Deeper into the app (Home -> Settings).
    In,
    /// Back out to the root (Settings -> Home).
    Out,
}

/// A view's visual pose at one moment of a turn: pure opacity and vertical offset, never
/// layout-box inset scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    /// Opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Vertical offset in DIPs (`0.0` at rest; positive starts slightly lower and rises to `0`).
    pub offset_y: f32,
}

impl Pose {
    /// Settled at rest: opaque and aligned at `y = 0`.
    pub const REST: Pose = Pose {
        opacity: 1.0,
        offset_y: 0.0,
    };
}

fn progress(since: Duration, span: Duration) -> f32 {
    if span.is_zero() {
        return 1.0;
    }
    (since.as_secs_f32() / span.as_secs_f32()).clamp(0.0, 1.0)
}

/// Effective entrance duration when starting from `from_opacity` (`0.0` from rest -> [`ENTER`];
/// shortened proportionally when reversing mid-turn).
pub fn enter_span(from_opacity: f32) -> Duration {
    let remaining = (1.0 - from_opacity.clamp(0.0, 1.0)).clamp(MIN_TURN_SHARE, 1.0);
    ENTER.mul_f32(remaining)
}

/// The incoming view's pose `since` into a fresh turn from rest (`from_opacity = 0.0`).
pub fn entering(drill: Drill, since: Duration) -> Pose {
    entering_from(drill, 0.0, since)
}

/// The incoming view's pose `since` into a turn starting from `from_opacity` (`0.0` from rest,
/// or the view's live remaining opacity when interrupted mid-flight).
pub fn entering_from(drill: Drill, from_opacity: f32, since: Duration) -> Pose {
    let from = from_opacity.clamp(0.0, 1.0);
    let span = enter_span(from);
    let e = open_at(progress(since, span));
    let opacity = from + (1.0 - from) * e;
    let offset_y = match drill {
        Drill::In => 0.0,
        Drill::Out => SLIDE_Y * (1.0 - from) * (1.0 - e),
    };
    Pose { opacity, offset_y }
}

/// The outgoing view's pose `since` into a fresh turn from rest (`from_opacity = 1.0`);
/// `None` once fully dissolved.
pub fn leaving(drill: Drill, since: Duration) -> Option<Pose> {
    leaving_from(drill, 1.0, since)
}

/// The outgoing view's pose `since` into a turn starting from `from_opacity` (`1.0` from rest,
/// or the interrupted view's partial opacity on reversal); `None` once fully dissolved.
pub fn leaving_from(_drill: Drill, from_opacity: f32, since: Duration) -> Option<Pose> {
    let from = from_opacity.clamp(0.0, 1.0);
    if from <= 1e-3 {
        return None;
    }
    let span = LEAVE.mul_f32(from.clamp(MIN_LEAVE_SHARE, 1.0));
    let t = progress(since, span);
    if t >= 1.0 {
        return None;
    }
    let e = accelerate_at(t);
    Some(Pose {
        opacity: from * (1.0 - e),
        offset_y: 0.0,
    })
}

/// Effective title-bar morph duration from `from_progress` towards `drill`'s target (`0` when
/// already at the target).
pub fn title_span(drill: Drill, from_progress: f32) -> Duration {
    let from = from_progress.clamp(0.0, 1.0);
    let target = match drill {
        Drill::In => 1.0,
        Drill::Out => 0.0,
    };
    let dist = (target - from).abs();
    if dist <= 1e-4 {
        return Duration::ZERO;
    }
    ENTER.mul_f32(dist.clamp(MIN_TURN_SHARE, 1.0))
}

/// Continuous morph progress (`0.0` = Home, `1.0` = Settings) for the unified 38-DIP title bar,
/// retargeting smoothly from `from_progress` on [`open_at`].
pub fn title_progress(drill: Drill, from_progress: f32, since: Duration) -> f32 {
    let from = from_progress.clamp(0.0, 1.0);
    let target = match drill {
        Drill::In => 1.0,
        Drill::Out => 0.0,
    };
    let span = title_span(drill, from);
    if span.is_zero() {
        return target;
    }
    let e = open_at(progress(since, span));
    (from + (target - from) * e).clamp(0.0, 1.0)
}

/// The `ix`th item of a staggered list, `since` into the entrance: `(opacity, rise_px)`.
/// Starts `ix.min(STAGGER_MAX - 1) * STAGGER_STEP` in and settles over [`STAGGER_SPAN`] on
/// [`open_at`].
pub fn stagger(ix: usize, since: Duration) -> (f32, f32) {
    let delay = STAGGER_STEP * ix.min(STAGGER_MAX - 1) as u32;
    if since < delay {
        return (0.0, STAGGER_RISE);
    }
    let e = open_at(progress(since.saturating_sub(delay), STAGGER_SPAN));
    (e, STAGGER_RISE * (1.0 - e))
}

/// Wraps `item` in its staggered entrance offset/opacity at `since`, or returns `item` untouched
/// when settled (`None`).
pub fn staggered(item: impl IntoElement, ix: usize, since: Option<Duration>) -> AnyElement {
    let Some(since) = since else {
        return item.into_any_element();
    };
    let (opacity, rise) = stagger(ix, since);
    if opacity >= 1.0 && rise <= 1e-3 {
        return item.into_any_element();
    }
    div()
        .relative()
        .top(px(rise))
        .opacity(opacity)
        .child(item)
        .into_any_element()
}
