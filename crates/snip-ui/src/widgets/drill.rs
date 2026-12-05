//! Fluent's "drill in" navigation, as Windows 11 Settings moves into a deeper page: the
//! deeper view (Settings) comes from a little smaller than the window and the shallower one
//! (Home) goes a little larger, each fading; drilling out is the reverse. The view that comes
//! settles over [`ENTER`] on decelerate, the one left goes over [`LEAVE`] on accelerate, and
//! the window's size glides with the view that comes. On the way in, Settings' navigation and
//! its page's first rows rise into place one after the other ([`stagger`]).
//!
//! GPUI cannot scale a subtree (only glyphs and icons take a transformation), so a view's
//! scale is drawn by its layout box: grown or shrunk about the window's centre
//! ([`Pose::insets`]), its edges and what hangs on them moving as in a scale while text and
//! icons keep their size.
//!
//! Everything here is a pure function of the time since the turn began, so a frame computes
//! where everything is and the tests can check the timings.

use std::time::Duration;

use gpui::{AnyElement, IntoElement, ParentElement as _, Styled as _, div, px};

use super::motion::{NORMAL, accelerate_at, decelerate_at};

/// How long the view that comes takes to settle in (Fluent's "normal", 250 ms, decelerate);
/// the window's size glides over the same span.
pub const ENTER: Duration = NORMAL;
/// How long the view left takes to go (100 ms, accelerate).
pub const LEAVE: Duration = Duration::from_millis(100);
/// The deeper view's scale while it is not in front: where Settings comes from going in, and
/// where it goes coming back.
pub const DEEP: f32 = 0.96;
/// The shallower view's scale while it is not in front: where Home goes going in, and where
/// it comes from coming back.
pub const NEAR: f32 = 1.04;

/// How long after the previous one each staggered item starts.
pub const STAGGER_STEP: Duration = Duration::from_millis(20);
/// How many items start one after the other; the rest start with the last of them.
pub const STAGGER_MAX: usize = 8;
/// How far an item rises into place, in DIPs.
pub const STAGGER_RISE: f32 = 12.0;

/// When the last staggered item has settled.
pub fn stagger_end() -> Duration {
    STAGGER_STEP * (STAGGER_MAX as u32 - 1) + ENTER
}

/// Which way a turn goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drill {
    /// Into the deeper view (Home to Settings).
    In,
    /// Back out to the shallower one (Settings to Home).
    Out,
}

/// A view's look at one moment of a turn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    /// How opaque it is, 0 to 1.
    pub opacity: f32,
    /// Its scale about the window's centre.
    pub scale: f32,
}

impl Pose {
    /// At rest: fully there, at its own size.
    pub const REST: Pose = Pose {
        opacity: 1.0,
        scale: 1.0,
    };

    /// How far the view's box sits inside a `width` x `height` window on each side (negative
    /// outside it), horizontally and vertically, for its scale.
    pub fn insets(self, width: f32, height: f32) -> (f32, f32) {
        let k = (1.0 - self.scale) / 2.0;
        (width * k, height * k)
    }
}

fn progress(since: Duration, span: Duration) -> f32 {
    (since.as_secs_f32() / span.as_secs_f32()).clamp(0.0, 1.0)
}

/// The view that comes, `since` into a turn going `drill`: from [`DEEP`] (in) or [`NEAR`]
/// (out) to its own size as it fades in, over [`ENTER`] on decelerate.
pub fn entering(drill: Drill, since: Duration) -> Pose {
    let e = decelerate_at(progress(since, ENTER));
    let from = match drill {
        Drill::In => DEEP,
        Drill::Out => NEAR,
    };
    Pose {
        opacity: e,
        scale: from + (1.0 - from) * e,
    }
}

/// The view left, `since` into a turn going `drill`: from its own size to [`NEAR`] (in) or
/// [`DEEP`] (out) as it fades out, over [`LEAVE`] on accelerate; `None` once gone.
pub fn leaving(drill: Drill, since: Duration) -> Option<Pose> {
    let t = progress(since, LEAVE);
    if t >= 1.0 {
        return None;
    }
    let e = accelerate_at(t);
    let to = match drill {
        Drill::In => NEAR,
        Drill::Out => DEEP,
    };
    Some(Pose {
        opacity: 1.0 - e,
        scale: 1.0 + (to - 1.0) * e,
    })
}

/// The `ix`th item of a staggered list, `since` into the drill in: its opacity and how far
/// below its place it still is (DIPs). It starts [`STAGGER_STEP`] after the one before (the
/// items from [`STAGGER_MAX`] on start with the last staggered one) and settles over
/// [`ENTER`] on decelerate.
pub fn stagger(ix: usize, since: Duration) -> (f32, f32) {
    let delay = STAGGER_STEP * ix.min(STAGGER_MAX - 1) as u32;
    let e = decelerate_at(progress(since.saturating_sub(delay), ENTER));
    if since < delay {
        return (0.0, STAGGER_RISE);
    }
    (e, STAGGER_RISE * (1.0 - e))
}

/// `item`, the `ix`th of a list rising into place `since` into the stagger ([`stagger`]);
/// as it is when there is none.
pub fn staggered(item: impl IntoElement, ix: usize, since: Option<Duration>) -> AnyElement {
    let Some(since) = since else {
        return item.into_any_element();
    };
    let (opacity, rise) = stagger(ix, since);
    div()
        .relative()
        .top(px(rise))
        .opacity(opacity)
        .child(item)
        .into_any_element()
}
