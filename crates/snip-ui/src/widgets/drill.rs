//! How one view gives way to another, the same for a page change in Settings and for the
//! turn between Home and Settings (WinUI's page refresh): the two start together and
//! cross-fade over [`CROSS_FADE`] (83 ms), evenly and complementary, so the layer is never
//! faint between them and the page left never lingers; the view that comes rises [`RISE`]
//! DIPs into place over [`RISE_SPAN`] on [`open_at`] meanwhile. The view that comes takes the
//! pointer and the keys at once; the one left is drawn under it, deaf to the pointer.
//!
//! A turn half-way goes on from what is on the screen ([`Turn::start`]): back to the view
//! that was leaving, each view goes from its strength and place then; to a third view, the
//! stronger of the two keeps going from its strength (never brighter) and the other gives way
//! to the new one, so at most one view is ever going.
//!
//! [`stagger`] is the Welcome page's entrance as its window opens: its rows rise in one after
//! the other.
//!
//! Everything here is a pure function of elapsed time, so frames evaluate deterministically
//! and tests can check every frame and every turn.

use std::time::{Duration, Instant};

use gpui::{AnyElement, IntoElement, ParentElement as _, Styled as _, div, px};
use snip_geometry::design::motion as table;

use super::motion::{HOVER_FADE, MOVING_FADE, NORMAL, open_at};

/// How long the two views cross-fade, linear: Fluent's "faster" fade.
pub(crate) const CROSS_FADE: Duration = HOVER_FADE;
/// How far the view that comes rises into place, in DIPs.
pub(crate) const RISE: f32 = table::PAGE_RISE_DIP;
/// How long its rise takes, on [`open_at`].
pub(crate) const RISE_SPAN: Duration = Duration::from_millis(table::PAGE_RISE_MS);
/// How long the title bar takes to morph between Home's and Settings' (`250 ms`).
pub(crate) const ENTER: Duration = NORMAL;

/// Delay between consecutive staggered items (`14 ms`).
pub(crate) const STAGGER_STEP: Duration = Duration::from_millis(14);
/// Number of items that stagger individually; subsequent items rise with the last one.
pub(crate) const STAGGER_MAX: usize = 6;
/// Rise duration of each staggered item (`180 ms` on [`open_at`]).
pub(crate) const STAGGER_SPAN: Duration = Duration::from_millis(180);
/// Upward travel of each staggered item, in DIPs.
pub const STAGGER_RISE: f32 = RISE;

/// Minimum fraction of [`ENTER`] used when reversing an almost-finished title morph so short
/// reversals stay smooth rather than snapping in a single frame.
const MIN_TURN_SHARE: f32 = 0.45;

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

/// A view's visual pose at one moment of a turn: opacity and vertical offset, never
/// layout-box inset scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    /// Opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Vertical offset in DIPs (`0.0` at rest; positive is lower).
    pub offset_y: f32,
}

impl Pose {
    /// Settled at rest: opaque and aligned at `y = 0`.
    pub(crate) const REST: Pose = Pose {
        opacity: 1.0,
        offset_y: 0.0,
    };
}

fn progress(since: Duration, span: Duration) -> f32 {
    (since.as_secs_f32() / span.as_secs_f32()).clamp(0.0, 1.0)
}

/// How far below its place a view that came from `from` DIPs down is `since` into its rise.
pub fn rise(from: f32, since: Duration) -> f32 {
    from * (1.0 - open_at(progress(since, RISE_SPAN)))
}

/// One frame of a [`Turn`]: the view coming, and the view going while it shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnPose<V> {
    /// The view coming.
    pub coming: Pose,
    /// The view going and its pose, while it still shows.
    pub going: Option<(V, Pose)>,
}

/// A turn from one view to another under way (a page of Settings, or Home and Settings).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Turn<V> {
    /// The view coming.
    pub to: V,
    /// The view going.
    pub from: V,
    since: Instant,
    /// The going view's strength when the turn began.
    going_from: f32,
    /// How far below its place the coming view began, DIPs.
    rise_from: f32,
    /// Where the going view stays while it fades, DIPs.
    going_offset: f32,
}

impl<V: Copy + PartialEq> Turn<V> {
    /// A turn from `from` to `to` at `now`. With `prev` still under way it goes on from what
    /// is on the screen; otherwise `from` is at rest, `from_offset` DIPs below its place (a
    /// rise of its own still running), and `to` comes from nothing, [`RISE`] below.
    pub fn start(
        prev: Option<&Turn<V>>,
        from: V,
        to: V,
        from_offset: f32,
        now: Instant,
    ) -> Turn<V> {
        let fresh = Turn {
            to,
            from,
            since: now,
            going_from: 1.0,
            rise_from: RISE,
            going_offset: from_offset,
        };
        let Some((prev, pose)) = prev.and_then(|p| p.sample(now).map(|s| (p, s))) else {
            return fresh;
        };
        match pose.going {
            // Back to the view that was going: each goes on from where it is.
            Some((going, was)) if going == to => Turn {
                to,
                from: prev.to,
                since: now,
                going_from: pose.coming.opacity,
                rise_from: was.offset_y,
                going_offset: pose.coming.offset_y,
            },
            // A third view: the stronger of the two keeps going; the new one takes the other's
            // strength.
            going => {
                let (keep, kept) = match going {
                    Some((view, was)) if was.opacity > pose.coming.opacity => (view, was),
                    _ => (prev.to, pose.coming),
                };
                Turn {
                    to,
                    from: keep,
                    since: now,
                    going_from: kept.opacity,
                    rise_from: RISE,
                    going_offset: kept.offset_y,
                }
            }
        }
    }

    /// How far below its place the coming view began, and when.
    pub(crate) fn rise_start(&self) -> (f32, Instant) {
        (self.rise_from, self.since)
    }

    /// The turn's frame at `now`; `None` once it is over.
    pub(crate) fn sample(&self, now: Instant) -> Option<TurnPose<V>> {
        let since = now.saturating_duration_since(self.since);
        let going = (self.going_from - progress(since, CROSS_FADE)).max(0.0);
        let offset = rise(self.rise_from, since);
        if going <= 0.0 && offset <= 0.0 {
            return None;
        }
        Some(TurnPose {
            coming: Pose {
                opacity: 1.0 - going,
                offset_y: offset,
            },
            going: (going > 0.0).then_some((
                self.from,
                Pose {
                    opacity: going,
                    offset_y: self.going_offset,
                },
            )),
        })
    }
}

/// Effective title-bar morph duration from `from_progress` towards `drill`'s target (`0` when
/// already at the target).
pub(crate) fn title_span(drill: Drill, from_progress: f32) -> Duration {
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
pub(crate) fn title_progress(drill: Drill, from_progress: f32, since: Duration) -> f32 {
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
/// Starts `ix.min(STAGGER_MAX - 1) * STAGGER_STEP` in and rises over [`STAGGER_SPAN`] on
/// [`open_at`], fading in evenly over [`MOVING_FADE`].
pub fn stagger(ix: usize, since: Duration) -> (f32, f32) {
    let delay = STAGGER_STEP * ix.min(STAGGER_MAX - 1) as u32;
    if since < delay {
        return (0.0, STAGGER_RISE);
    }
    let since = since.saturating_sub(delay);
    let e = open_at(progress(since, STAGGER_SPAN));
    (progress(since, MOVING_FADE), STAGGER_RISE * (1.0 - e))
}

/// Wraps `item` in its staggered entrance offset/opacity at `since`, or returns `item` untouched
/// when settled (`None`).
pub(crate) fn staggered(item: impl IntoElement, ix: usize, since: Option<Duration>) -> AnyElement {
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

/// `item` lowered `offset` DIPs, or untouched at rest.
pub(crate) fn lowered(item: impl IntoElement, offset: f32) -> AnyElement {
    if offset <= 1e-3 {
        return item.into_any_element();
    }
    div()
        .relative()
        .top(px(offset))
        .child(item)
        .into_any_element()
}
