//! Motion shared by every window's controls, light and quick (speed first): a fill that
//! follows the pointer with one short fade ([`HOVER_FADE`], the same for cards, buttons, the
//! navigation, menus' buttons and the segmented control), and a control that comes and goes
//! in a row of controls by unfolding from its middle ([`InlineReveal`], over [`REVEAL`]), or in
//! a column by unfolding downwards to its measured height ([`Fold`], over [`FOLD_OPEN`]). What moves
//! rides the renderer's curves: a [`glide`] on decelerate over the table's durations, which a
//! new target mid-way continues from where the value got to. Each eases only while its target
//! changes, so nothing runs at rest, and the first frame of an element adopts its state
//! without motion (no animation on a window's cold open). A press stays instant, so a click
//! answers at once. Windows' "Animation effects" off settles everything at once: [`transition`],
//! [`Presence`], and GPUI's own `with_animation` read `App::reduce_motion`, which
//! [`apply_system_reduce_motion`] fills from `SPI_GETCLIENTAREAANIMATION` (the app reads it
//! again whenever a window is activated); the few loops of snip's own (the scene's march) ask
//! `App::reduce_motion` themselves.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Bounds, ElementId, Entity, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement as _, Pixels, RenderOnce, Rgba, SharedString, Styled as _, Window, div, px,
};
use snip_geometry::design::motion as table;

/// Reads Windows' "Animation effects" setting (`SPI_GETCLIENTAREAANIMATION`) and updates
/// GPUI's `App::reduce_motion` preference.
pub fn apply_system_reduce_motion(cx: &mut App) {
    cx.set_reduce_motion(!snip_win::animations_enabled());
}

/// CSS-compatible easing policy for Facet's UI transitions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Easing {
    /// Constant speed (`0..=1` unchanged).
    Linear,
    /// Unit cubic Bézier curve `cubic-bezier(x1, y1, x2, y2)` with `p0 = (0, 0)` and `p3 = (1, 1)`.
    CubicBezier {
        /// First control point X (`0..=1`).
        x1: f32,
        /// First control point Y.
        y1: f32,
        /// Second control point X (`0..=1`).
        x2: f32,
        /// Second control point Y.
        y2: f32,
    },
}

impl Easing {
    /// Maps elapsed `progress` (clamped to `0..=1`) through the easing curve.
    #[inline]
    pub fn sample(self, progress: f32) -> f32 {
        let t = progress.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::CubicBezier { x1, y1, x2, y2 } => cubic_bezier_at(x1, y1, x2, y2, t),
        }
    }
}

/// Evaluates `cubic-bezier(x1, y1, x2, y2)` at elapsed fraction `t` (`0..=1`), solving
/// `x(s) = t` via Newton-Raphson with bisection fallback.
fn cubic_bezier_at(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (cx, cy) = (3.0 * x1, 3.0 * y1);
    let (bx, by) = (3.0 * (x2 - x1) - cx, 3.0 * (y2 - y1) - cy);
    let (ax, ay) = (1.0 - cx - bx, 1.0 - cy - by);
    let sample_x = |s: f32| ((ax * s + bx) * s + cx) * s;
    let sample_y = |s: f32| ((ay * s + by) * s + cy) * s;
    let slope_x = |s: f32| (3.0 * ax * s + 2.0 * bx) * s + cx;

    let mut s = t;
    let mut solved = false;
    for _ in 0..8 {
        let error = sample_x(s) - t;
        if error.abs() < 1e-6 {
            solved = true;
            break;
        }
        let slope = slope_x(s);
        if slope.abs() < 1e-6 {
            break;
        }
        s = (s - error / slope).clamp(0.0, 1.0);
    }
    if !solved {
        let (mut low, mut high) = (0.0_f32, 1.0_f32);
        s = t;
        for _ in 0..32 {
            let x = sample_x(s);
            if (x - t).abs() < 1e-6 {
                break;
            }
            if x < t {
                low = s;
            } else {
                high = s;
            }
            s = (low + high) * 0.5;
        }
    }
    sample_y(s)
}

/// A value that can be smoothly interpolated between two targets by [`transition`].
pub trait Interpolate: Clone {
    /// Interpolates from `self` toward `target` at eased `progress`.
    fn interpolate(&self, target: &Self, progress: f32) -> Self;
}

impl Interpolate for f32 {
    #[inline]
    fn interpolate(&self, target: &Self, progress: f32) -> Self {
        self + (target - self) * progress
    }
}

impl Interpolate for Pixels {
    #[inline]
    fn interpolate(&self, target: &Self, progress: f32) -> Self {
        let a: f32 = (*self).into();
        let b: f32 = (*target).into();
        px(a + (b - a) * progress)
    }
}

impl Interpolate for Hsla {
    #[inline]
    fn interpolate(&self, target: &Self, progress: f32) -> Self {
        mix(*self, *target, progress)
    }
}

/// Timing policy for a target-value [`transition`] or [`Presence`] animation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transition {
    duration: Duration,
    easing: Easing,
}

impl Transition {
    /// Creates a transition lasting `duration` with [`Easing::Linear`] by default.
    pub const fn new(duration: Duration) -> Self {
        Self {
            duration,
            easing: Easing::Linear,
        }
    }

    /// Sets the easing curve.
    pub const fn easing(mut self, easing: Easing) -> Self {
        self.easing = easing;
        self
    }

    fn progress(self, elapsed: Duration, duration: Duration) -> (f32, bool) {
        if duration.is_zero() || elapsed >= duration {
            (1.0, false)
        } else {
            (elapsed.as_secs_f32() / duration.as_secs_f32(), true)
        }
    }
}

#[derive(Clone)]
struct TransitionState<T> {
    from: T,
    reversing_adjusted_start: T,
    policy: Transition,
    target: T,
    started_at: Instant,
    reversing_factor: f32,
    duration: Duration,
}

/// How much of new content shows, 0 to 1: it fades in over [`HOVER_FADE`] whenever `content`
/// changes, and is simply there on the first frame. For content whose controls keep their
/// identity (and the focus) through the change, which GPUI's `with_animation` would not give.
pub fn fade_in_on_change(
    id: impl Into<ElementId>,
    content: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let id = ElementId::from((id.into(), "__content"));
    let state = window.use_keyed_state(id, cx, |_, _| (content.clone(), None::<Instant>));
    let now = cx.background_executor().now();
    if state.read(cx).0 != content {
        let from = (!cx.reduce_motion()).then_some(now);
        state.update(cx, |s, _| *s = (content, from));
    }
    let Some(from) = state.read(cx).1 else {
        return 1.0;
    };
    let t = now.saturating_duration_since(from).as_secs_f32() / HOVER_FADE.as_secs_f32();
    if t >= 1.0 {
        state.update(cx, |s, _| s.1 = None);
        return 1.0;
    }
    window.request_animation_frame();
    t
}

/// Returns the current value for a CSS-style transition toward `target`, keyed by `id`.
///
/// The first frame adopts `target` immediately (zero cold-open motion). Later target changes
/// smoothly continue from the live sampled value, shortening mid-flight reversals proportionally
/// as CSS transitions do. Under `cx.reduce_motion()` or zero duration, snaps immediately.
/// Settled transitions perform zero entity updates and request zero frames.
pub fn transition<T>(
    id: impl Into<ElementId>,
    target: T,
    policy: Transition,
    window: &mut Window,
    cx: &mut App,
) -> T
where
    T: Interpolate + PartialEq + 'static,
{
    let id = ElementId::from((id.into(), "__motion"));
    let state = window.use_keyed_state(id, cx, |_, cx| TransitionState {
        from: target.clone(),
        reversing_adjusted_start: target.clone(),
        policy,
        target: target.clone(),
        started_at: cx.background_executor().now(),
        reversing_factor: 1.0,
        duration: policy.duration,
    });

    // Fast-path for the common settled case: zero clock syscall, clone, update, or frame request.
    {
        let snap = state.read(cx);
        if snap.from == target && snap.target == target {
            return target;
        }
    }

    let now = cx.background_executor().now();
    let reduced = cx.reduce_motion();

    if reduced || policy.duration.is_zero() {
        state.update(cx, |s, _| {
            s.from = target.clone();
            s.reversing_adjusted_start = target.clone();
            s.policy = policy;
            s.target = target.clone();
            s.started_at = now;
            s.reversing_factor = 1.0;
            s.duration = policy.duration;
        });
        return target;
    }

    let snap = state.read(cx).clone();
    let elapsed = now.saturating_duration_since(snap.started_at);
    let (progress, running) = snap.policy.progress(elapsed, snap.duration);
    let eased = snap.policy.easing.sample(progress);
    let sampled = snap.from.interpolate(&snap.target, eased);

    if snap.target != target {
        let reversing = running && target == snap.reversing_adjusted_start;
        let reversing_factor = if reversing {
            (eased * snap.reversing_factor + (1.0 - snap.reversing_factor))
                .abs()
                .clamp(0.0, 1.0)
        } else {
            1.0
        };
        let duration = policy.duration.mul_f64(f64::from(reversing_factor));
        state.update(cx, |s, _| {
            s.reversing_adjusted_start = if reversing {
                snap.target.clone()
            } else {
                sampled.clone()
            };
            s.policy = policy;
            s.from = sampled.clone();
            s.target = target.clone();
            s.started_at = now;
            s.reversing_factor = reversing_factor;
            s.duration = duration;
        });
        let (initial, still_running) = policy.progress(Duration::ZERO, duration);
        if still_running {
            window.request_animation_frame();
        }
        sampled.interpolate(&target, policy.easing.sample(initial))
    } else if running {
        window.request_animation_frame();
        sampled
    } else {
        // Settled: lock `from = target` so future renders hit the zero-update fast-path.
        state.update(cx, |s, _| {
            s.from = target.clone();
            s.reversing_adjusted_start = target.clone();
            s.reversing_factor = 1.0;
        });
        target
    }
}

/// Lifecycle phase of a mounted/unmounting [`Presence`] element.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresencePhase {
    /// Fading or sliding in (`0..1`).
    Entering,
    /// Fully present (`1.0`).
    Present,
    /// Fading or sliding out (`1..0`).
    Exiting,
    /// Fully absent (`0.0`); caller may unmount.
    Absent,
}

/// Sampled state of a [`Presence`] transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresenceSample {
    /// Current lifecycle phase.
    pub phase: PresencePhase,
    /// Current progress (`0.0` absent .. `1.0` present).
    pub progress: f32,
}

impl PresenceSample {
    /// True while the element should remain mounted (entering, present, or exiting).
    pub const fn should_render(self) -> bool {
        !matches!(self.phase, PresencePhase::Absent)
    }
}

#[derive(Clone, Copy)]
struct PresenceState {
    from: f32,
    target: f32,
    started_at: Instant,
    reversing_factor: f32,
    duration: Duration,
}

/// Manages mount/unmount presence animations (entering from `0.0`, exiting back to `0.0`
/// before unmounting), matching CSS reversal timing and instant reduced-motion settling.
pub struct Presence {
    id: ElementId,
    present: bool,
    transition: Transition,
}

impl Presence {
    /// Creates a presence tracker keyed by `id` for `present`.
    pub fn new(id: impl Into<ElementId>, present: bool) -> Self {
        Self {
            id: id.into(),
            present,
            transition: Transition::new(Duration::ZERO),
        }
    }

    /// Sets the enter/exit transition policy.
    pub const fn transition(mut self, transition: Transition) -> Self {
        self.transition = transition;
        self
    }

    /// Samples the presence state for this frame and requests the next animation frame while
    /// entering or exiting.
    pub fn sample(self, window: &mut Window, cx: &mut App) -> PresenceSample {
        let id = ElementId::from((self.id, "__presence"));
        let target = if self.present { 1.0_f32 } else { 0.0_f32 };
        let state = window.use_keyed_state(id, cx, |_, cx| PresenceState {
            from: 0.0,
            target,
            started_at: cx.background_executor().now(),
            reversing_factor: 1.0,
            duration: self.transition.duration,
        });
        let snap = *state.read(cx);

        if snap.from == target && snap.target == target {
            return stable_presence(self.present);
        }

        let now = cx.background_executor().now();
        if cx.reduce_motion() || self.transition.duration.is_zero() {
            state.update(cx, |s, _| {
                s.from = target;
                s.target = target;
                s.started_at = now;
                s.reversing_factor = 1.0;
                s.duration = self.transition.duration;
            });
            return stable_presence(self.present);
        }

        let elapsed = now.saturating_duration_since(snap.started_at);
        let (progress, running) = self.transition.progress(elapsed, snap.duration);
        let eased = self.transition.easing.sample(progress);
        let sampled = snap.from + (snap.target - snap.from) * eased;

        let (progress, still_running) = if snap.target != target {
            let reversing = target == snap.from;
            let reversing_factor = if reversing {
                (eased * snap.reversing_factor + (1.0 - snap.reversing_factor)).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let duration = self
                .transition
                .duration
                .mul_f64(f64::from(reversing_factor));
            state.update(cx, |s, _| {
                s.from = sampled;
                s.target = target;
                s.started_at = now;
                s.reversing_factor = reversing_factor;
                s.duration = duration;
            });
            let (initial, active) = self.transition.progress(Duration::ZERO, duration);
            (
                sampled + (target - sampled) * self.transition.easing.sample(initial),
                active,
            )
        } else if !running {
            state.update(cx, |s, _| {
                s.from = target;
                s.reversing_factor = 1.0;
            });
            return stable_presence(self.present);
        } else {
            (sampled, true)
        };

        if still_running {
            window.request_animation_frame();
            PresenceSample {
                phase: if self.present {
                    PresencePhase::Entering
                } else {
                    PresencePhase::Exiting
                },
                progress,
            }
        } else {
            stable_presence(self.present)
        }
    }
}

/// One animated value that keeps its own curve, as each part of the renderer's `Presence`:
/// sent to a new target, it moves there from what is on the screen over the full span, on
/// the curve given with that target, so a turn half-way never jumps and never re-eases the
/// time already run on another curve. Held, it stays where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Channel {
    from: f32,
    target: f32,
    /// When it set off; `None` at rest on `target`.
    since: Option<Instant>,
    span: Duration,
    easing: Easing,
}

impl Channel {
    /// At rest on `value`.
    pub(crate) const fn at_rest(value: f32) -> Channel {
        Channel {
            from: value,
            target: value,
            since: None,
            span: Duration::ZERO,
            easing: Easing::Linear,
        }
    }

    /// Where it is at `now`.
    pub(crate) fn value(&self, now: Instant) -> f32 {
        let Some(since) = self.since else {
            return self.target;
        };
        let elapsed = now.saturating_duration_since(since);
        if self.span.is_zero() || elapsed >= self.span {
            return self.target;
        }
        let t = elapsed.as_secs_f32() / self.span.as_secs_f32();
        self.from + (self.target - self.from) * self.easing.sample(t)
    }

    /// Where it is going.
    pub(crate) fn target(&self) -> f32 {
        self.target
    }

    /// It still moves at `now`.
    pub(crate) fn running(&self, now: Instant) -> bool {
        self.since
            .is_some_and(|since| now.saturating_duration_since(since) < self.span)
    }

    /// Sets off at `now` towards `target`, from where it is, over `span` on `easing`;
    /// nothing if it already goes there.
    pub(crate) fn go(&mut self, target: f32, span: Duration, easing: Easing, now: Instant) {
        if target == self.target {
            return;
        }
        let from = self.value(now);
        if span.is_zero() || (from - target).abs() <= f32::EPSILON {
            *self = Channel::at_rest(target);
            return;
        }
        *self = Channel {
            from,
            target,
            since: Some(now),
            span,
            easing,
        };
    }

    /// Stops where it is at `now`.
    pub(crate) fn hold(&mut self, now: Instant) {
        *self = Channel::at_rest(self.value(now));
    }

    /// Lands on its target at once.
    pub(crate) fn settle(&mut self) {
        *self = Channel::at_rest(self.target);
    }
}

const fn stable_presence(present: bool) -> PresenceSample {
    PresenceSample {
        phase: if present {
            PresencePhase::Present
        } else {
            PresencePhase::Absent
        },
        progress: if present { 1.0 } else { 0.0 },
    }
}

/// How long a hover takes to come and go: Fluent's "faster" duration (the renderer's 83 ms).
pub const HOVER_FADE: Duration = Duration::from_millis(table::FASTER_MS);
/// Fluent's "fast" (167 ms): a command menu opening, any menu closing, a switch's knob,
/// keycaps dimming, a block folding in or out, a line of text fading in.
pub const FAST: Duration = Duration::from_millis(table::FAST_MS);
/// How long the opacity of something that also moves takes, evenly, either way: a command
/// menu, the InfoBar, new keys dropping in.
pub const MOVING_FADE: Duration = Duration::from_millis(table::MOVING_FADE_MS);
/// A list revealed from its chosen row (204 ms), as the overlay's mode menu.
pub const LIST: Duration = Duration::from_millis(table::LIST_MS);
/// Fluent's "normal" (250 ms): something that moves or changes size.
pub const NORMAL: Duration = Duration::from_millis(table::NORMAL_MS);

/// How long an action may wait before its button says it is busy (New's "Starting…",
/// Done's "Saving…"): a wait shorter than this shows nothing, so a quick one never flickers.
pub const BUSY_AFTER: Duration = Duration::from_millis(400);

/// How long a control that comes or goes in a row, or a thumb or mark that moves, takes: the
/// renderer's 250 ms, as the capture bar's Photo/Video pill.
pub const REVEAL: Duration = NORMAL;

/// How long a block takes to unfold into a column (a dependent row, a hint, a bar): Fluent's
/// "normal", on [`open`]. The page below moves with it, so it eases in gently instead of
/// jumping and lands without a long creep.
pub const FOLD_OPEN: Duration = NORMAL;
/// How long a block takes to fold away, on [`move_curve`]: a little quicker than it opens.
pub const FOLD_CLOSE: Duration = Duration::from_millis(table::FOLD_CLOSE_MS);

/// How a folding block moves towards `shown`: [`FOLD_OPEN`] on [`open`] as it unfolds,
/// [`FOLD_CLOSE`] on [`move_curve`] as it folds away. A turn mid-way continues from where it
/// got to, on the new direction's curve.
pub fn fold_glide(shown: bool) -> Transition {
    if shown {
        Transition::new(FOLD_OPEN).easing(open())
    } else {
        Transition::new(FOLD_CLOSE).easing(move_curve())
    }
}

/// How opaque a folding block's content is at `v` of its travel (0 folded, 1 open): nothing
/// until a quarter of the room is made, all of it from 85 %, so half-clipped lines are not
/// sharp. The same span going either way.
pub fn fold_opacity(v: f32) -> f32 {
    ((v - 0.25) / 0.6).clamp(0.0, 1.0)
}

/// What opens into the page (a fold, a page coming in): `cubic-bezier(0.2, 0, 0.1, 1)`,
/// under way within a frame or two (10 % at ~22 ms of 250) and a soft landing, where
/// [`decelerate`] jumps a third of the way in its first frame and creeps at the end.
pub fn open() -> Easing {
    let [x1, y1, x2, y2] = table::OPEN;
    Easing::CubicBezier { x1, y1, x2, y2 }
}

/// What moves or leaves while the page moves with it (a fold closing, a page going):
/// `cubic-bezier(0.33, 0, 0.67, 1)`, an even ease in and out.
pub fn move_curve() -> Easing {
    let [x1, y1, x2, y2] = table::MOVE;
    Easing::CubicBezier { x1, y1, x2, y2 }
}

/// How a value moves to a new target over `span`, as the renderer glides things: on
/// [`point`], so it is under way in the first frames and lands exactly at the end.
/// A new target while it moves continues from where the value got to.
pub fn glide(span: Duration) -> Transition {
    Transition::new(span).easing(point())
}

/// What glides in place (the table's `GLIDE`, Windows 11's point-to-point curve
/// `cubic-bezier(0.55, 0.55, 0, 1)`): under way at once, then a soft landing.
pub fn point() -> Easing {
    let [x1, y1, x2, y2] = table::GLIDE;
    Easing::CubicBezier { x1, y1, x2, y2 }
}

/// Fluent's decelerate curve, for what enters or opens.
pub fn decelerate() -> Easing {
    let [x1, y1, x2, y2] = table::DECELERATE;
    Easing::CubicBezier { x1, y1, x2, y2 }
}

/// Fluent's accelerate curve, for what leaves or closes.
pub fn accelerate() -> Easing {
    let [x1, y1, x2, y2] = table::ACCELERATE;
    Easing::CubicBezier { x1, y1, x2, y2 }
}

/// Snipping Tool's curve for a list revealed from its chosen row, `cubic-bezier(0, 0.48, 0,
/// 0.86)`, as the overlay's mode menu (snip-render's `easing::snipping_reveal`).
pub fn list_reveal() -> Easing {
    let [x1, y1, x2, y2] = table::LIST_REVEAL;
    Easing::CubicBezier { x1, y1, x2, y2 }
}

/// [`decelerate`] as a plain function, for GPUI's own `Animation`.
pub fn decelerate_at(t: f32) -> f32 {
    decelerate().sample(t)
}

/// A value that settles to a new place in the page over `span` on [`point`] (a thumb, a
/// segment's width): under way at once, with a soft landing.
pub fn settle(span: Duration) -> Transition {
    Transition::new(span).easing(point())
}

/// [`open`] as a plain function, for GPUI's own `Animation`.
pub fn open_at(t: f32) -> f32 {
    open().sample(t)
}

/// [`move_curve`] as a plain function, for GPUI's own `Animation`.
pub fn move_at(t: f32) -> f32 {
    move_curve().sample(t)
}

/// Something that comes in over `span`, `t` (0 to 1, even) of it gone: how opaque it is, all
/// there after [`MOVING_FADE`], and what is left of its way on [`decelerate`].
pub fn drop_in(t: f32, span: Duration) -> (f32, f32) {
    let faded = t * span.as_secs_f32() / MOVING_FADE.as_secs_f32();
    (faded.clamp(0.0, 1.0), 1.0 - decelerate_at(t))
}

/// `from` moved `t` of the way to `to`, channel by channel in RGB (alpha too), so a colour
/// that changes hue passes through no third one.
pub fn mix(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let (a, b) = (from.to_rgb(), to.to_rgb());
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
    .into()
}

/// The pointer is over the element `id` (kept across frames; keep it from the element's
/// `on_hover` with [`set_hover`]).
pub fn hover_state(id: &ElementId, window: &mut Window, cx: &mut App) -> Entity<bool> {
    window.use_keyed_state(ElementId::from((id.clone(), "hover")), cx, |_, _| false)
}

/// An `on_hover` handler that keeps `hover` and redraws when it changes.
pub fn set_hover(hover: Entity<bool>) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    move |over, window, cx| {
        if *hover.read(cx) != *over {
            hover.update(cx, |h, _| *h = *over);
            window.refresh();
        }
    }
}

/// Tracks left-button press state on an interactive element (`on_mouse_down` sets `true`,
/// `on_mouse_up` and `on_mouse_up_out` clear it, each refreshing the window on change).
pub fn track_pressed<E: InteractiveElement>(el: E, pressed: &Entity<bool>) -> E {
    let down = pressed.clone();
    let up = pressed.clone();
    let out = pressed.clone();
    el.on_mouse_down(MouseButton::Left, move |_, window, cx| {
        if !*down.read(cx) {
            down.update(cx, |v, _| *v = true);
            window.refresh();
        }
    })
    .on_mouse_up(MouseButton::Left, move |_, window, cx| {
        if *up.read(cx) {
            up.update(cx, |v, _| *v = false);
            window.refresh();
        }
    })
    .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
        if *out.read(cx) {
            out.update(cx, |v, _| *v = false);
            window.refresh();
        }
    })
}

/// Clears `pressed` if it is currently set, refreshing `window` when `refresh` is true.
pub fn clear_pressed(pressed: &Entity<bool>, window: &mut Window, cx: &mut App, refresh: bool) {
    if *pressed.read(cx) {
        pressed.update(cx, |v, _| *v = false);
        if refresh {
            window.refresh();
        }
    }
}

/// `target` (a fill, or an amount) reached through a [`HOVER_FADE`] on [`decelerate`], as
/// the renderer's state blends; `channel` names the value within `id`.
pub fn faded<T: Interpolate + PartialEq + 'static>(
    id: &ElementId,
    channel: &'static str,
    target: T,
    window: &mut Window,
    cx: &mut App,
) -> T {
    transition(
        ElementId::from((id.clone(), channel)),
        target,
        Transition::new(HOVER_FADE).easing(decelerate()),
        window,
        cx,
    )
}

/// How far down a drop-down's chevron sits now, in DIPs, while its button is `pressed` or
/// not: [`table::CHEVRON_DIP`] down over [`HOVER_FADE`] and back over [`FAST`], both on
/// [`decelerate`], from wherever it got to, as the renderer's bars and flyouts.
pub fn chevron_dip(id: &ElementId, pressed: bool, window: &mut Window, cx: &mut App) -> f32 {
    let (target, span) = if pressed {
        (table::CHEVRON_DIP, HOVER_FADE)
    } else {
        (0.0, FAST)
    };
    transition(
        ElementId::from((id.clone(), "chevron-dip")),
        target,
        Transition::new(span).easing(decelerate()),
        window,
        cx,
    )
}

/// The hover of the element `id`: whether the pointer is over it (feed it to the element's
/// `on_hover` through [`set_hover`]), and how lit it is now, from 0 to 1, through a
/// [`HOVER_FADE`].
pub fn hover_fade(id: &ElementId, window: &mut Window, cx: &mut App) -> (Entity<bool>, f32) {
    let hover = hover_state(id, window, cx);
    let over = *hover.read(cx);
    let lit = faded(
        id,
        "hover-fade",
        if over { 1.0_f32 } else { 0.0 },
        window,
        cx,
    );
    (hover, lit.clamp(0.0, 1.0))
}

/// A control that comes and goes in a row of controls `gap` apart: it unfolds from its
/// middle to `width` while it fades in, and folds away the same way, the controls beside it
/// sliding to make room. Folded away, it takes no room and is not drawn.
#[derive(IntoElement)]
pub struct InlineReveal {
    id: ElementId,
    shown: bool,
    width: f32,
    /// The child keeps its own width at rest; `width` only bounds it while it moves.
    natural: bool,
    height: f32,
    gap: f32,
    /// Lands at once this frame (a first known state, as a first frame).
    snap: bool,
    child: AnyElement,
}

impl InlineReveal {
    /// `child` (a 32 px square button by default), shown or not.
    pub fn new(id: impl Into<ElementId>, shown: bool, child: impl IntoElement) -> InlineReveal {
        InlineReveal {
            id: id.into(),
            shown,
            width: 32.0,
            natural: false,
            height: 32.0,
            gap: crate::widgets::card::CONTROLS_GAP,
            snap: false,
            child: child.into_any_element(),
        }
    }

    /// While `snap`, a change lands at once instead of unfolding.
    pub fn snap(mut self, snap: bool) -> InlineReveal {
        self.snap = snap;
        self
    }

    /// The child's size when shown.
    pub fn size(mut self, width: f32, height: f32) -> InlineReveal {
        self.width = width;
        self.height = height;
        self
    }

    /// The child keeps its own width (a labelled button), at most `max` while it moves.
    pub fn natural_width(mut self, max: f32) -> InlineReveal {
        self.width = max;
        self.natural = true;
        self
    }

    /// The gap of the row it sits in, which it gives back while folded.
    pub fn gap(mut self, gap: f32) -> InlineReveal {
        self.gap = gap;
        self
    }
}

impl RenderOnce for InlineReveal {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let v: f32 = transition(
            ElementId::from((self.id.clone(), "reveal")),
            if self.shown { 1.0_f32 } else { 0.0 },
            if self.snap {
                Transition::new(Duration::ZERO)
            } else {
                glide(REVEAL)
            },
            window,
            cx,
        );
        let v = v.clamp(0.0, 1.0);
        let gone = !self.shown && v <= 0.001;
        let fully_open = self.shown && v >= 1.0;
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(self.height))
            .map(|this| match (self.natural, v >= 1.0) {
                (true, true) => this,
                (true, false) => this.max_w(px(self.width * v)),
                (false, _) => this.w(px(self.width * v)),
            })
            .ml(px(-self.gap * (1.0 - v)))
            // Only clip while revealing/folding: once fully shown, leave overflow open so
            // the 3 px keyboard focus ring around 32×32 children (Cancel/Reset) is never clipped.
            .when(!fully_open, |this| this.overflow_hidden())
            .when(v < 1.0, |this| this.opacity(v))
            .when(!gone, |this| {
                this.child(div().flex_none().child(self.child))
            })
    }
}

/// `now` while there is one, else the value last given under `id`: what a block that goes
/// keeps showing while it folds or fades away.
pub fn kept<T: Clone + PartialEq + 'static>(
    id: &ElementId,
    now: Option<T>,
    window: &mut Window,
    cx: &mut App,
) -> Option<T> {
    let last = window.use_keyed_state(ElementId::from((id.clone(), "kept")), cx, |_, _| None::<T>);
    match now {
        Some(value) => {
            if last.read(cx).as_ref() != Some(&value) {
                last.update(cx, |last, _| *last = Some(value.clone()));
            }
            Some(value)
        }
        None => last.read(cx).clone(),
    }
}

/// A height measured on the last frame drawn, `None` before the first.
pub type MeasuredHeight = Rc<Cell<Option<f32>>>;

/// The height of what folds under `id`, as last measured (its own height, at rest or while
/// it moves), kept across frames so that it folds over exactly that; `None` before the first
/// measure.
pub fn folded_height(id: &ElementId, window: &mut Window, cx: &mut App) -> MeasuredHeight {
    window
        .use_keyed_state(ElementId::from((id.clone(), "fold-height")), cx, |_, _| {
            Rc::new(Cell::new(None))
        })
        .read(cx)
        .clone()
}

/// An `on_children_prepainted` listener that keeps the height of a div's one child in
/// `height` (see [`folded_height`]).
pub fn measure_height(
    height: MeasuredHeight,
) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
    move |bounds, _, _| {
        if let Some(b) = bounds.first() {
            height.set(Some(f32::from(b.size.height)));
        }
    }
}

/// A block that comes and goes in a column whose rows are `gap` apart: it unfolds
/// downwards (sliding out from under the row above) while it fades in, and folds back up
/// the same way, the rows below sliding to make room, over its own height (measured each
/// frame it shows). Folded away, it takes no room (its gap included) and is not drawn. Going,
/// it shows the content it is given, which the caller keeps ([`kept`]).
#[derive(IntoElement)]
pub struct Fold {
    id: ElementId,
    shown: bool,
    max_height: f32,
    gap: f32,
    child: Option<AnyElement>,
}

impl Fold {
    /// `child` (none once there is nothing left to show), shown or not.
    pub fn new(id: impl Into<ElementId>, shown: bool, child: Option<AnyElement>) -> Fold {
        Fold {
            id: id.into(),
            shown,
            max_height: 96.0,
            gap: 0.0,
            child,
        }
    }

    /// The height it is taken to have on the first frame it ever unfolds, before it has been
    /// measured; from then on it moves over its own height.
    pub fn max_height(mut self, height: f32) -> Fold {
        self.max_height = height;
        self
    }

    /// The gap of the column it sits in, which it gives back while folded.
    pub fn gap(mut self, gap: f32) -> Fold {
        self.gap = gap;
        self
    }
}

impl RenderOnce for Fold {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let v: f32 = transition(
            ElementId::from((self.id.clone(), "fold")),
            if self.shown { 1.0_f32 } else { 0.0 },
            fold_glide(self.shown),
            window,
            cx,
        );
        let v = v.clamp(0.0, 1.0);
        let height = folded_height(&self.id, window, cx);
        let full = height.get().unwrap_or(self.max_height);
        let shown = self.shown;
        let Some(child) = self.child.filter(|_| shown || v > 0.001) else {
            return div().flex_none().mt(px(-self.gap));
        };
        if v >= 1.0 {
            return div()
                .flex_none()
                .w_full()
                .on_children_prepainted(measure_height(height))
                .child(child);
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .justify_end()
            .w_full()
            .max_h(px(full * v))
            .mt(px(-self.gap * (1.0 - v)))
            .overflow_hidden()
            .on_children_prepainted(measure_height(height))
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .opacity(fold_opacity(v))
                    .child(child),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::draw;

    /// What drops in or rises in (new keys, the Welcome page's rows) fades in evenly over 83
    /// ms while its travel keeps its own time and curve, frame by frame at 60 and 240 Hz.
    #[test]
    fn what_comes_in_moving_fades_in_over_83_ms() {
        use crate::widgets::drill::{STAGGER_RISE, STAGGER_SPAN, stagger};
        for hz in [60_u32, 240] {
            for n in 0..=hz / 6 {
                let s = n as f32 / hz as f32;
                let faded = (s / 0.083).min(1.0);
                let (opacity, left) = drop_in((s / 0.167).min(1.0), FAST);
                assert!((opacity - faded).abs() < 1e-3, "{hz} Hz {n}: {opacity}");
                let want = 1.0 - decelerate_at((s / 0.167).min(1.0));
                assert!((left - want).abs() < 1e-3, "{hz} Hz {n}: {left}");
                let (opacity, rise) = stagger(0, Duration::from_secs_f32(s));
                assert!((opacity - faded).abs() < 1e-3, "{hz} Hz {n}: row {opacity}");
                let want = 1.0 - open_at((s / STAGGER_SPAN.as_secs_f32()).min(1.0));
                assert!(
                    (rise - STAGGER_RISE * want).abs() < 1e-2,
                    "{hz} Hz {n}: {rise}"
                );
            }
        }
    }

    #[test]
    fn curves_start_at_0_end_at_1_and_bend_the_right_way() {
        for curve in [open_at, move_at, decelerate_at] {
            assert_eq!((curve(0.0), curve(1.0)), (0.0, 1.0));
        }
        assert!((move_at(0.5) - 0.5).abs() < 1e-3, "{}", move_at(0.5));
        assert!(decelerate_at(0.25) > 0.55);
        assert!(decelerate_at(0.5) > decelerate_at(0.25));
        for (at, want) in [(-0.5, 0.0), (0.35, 0.35), (1.5, 1.0)] {
            assert_eq!(Easing::Linear.sample(at), want);
        }
    }

    struct MotionHost {
        target: f32,
        present: bool,
        last_val: Rc<Cell<f32>>,
        last_presence: Rc<Cell<PresenceSample>>,
    }

    impl gpui::Render for MotionHost {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let v = transition(
                "test-val",
                self.target,
                Transition::new(Duration::from_millis(200)).easing(Easing::Linear),
                window,
                cx,
            );
            self.last_val.set(v);
            let p = Presence::new("test-pres", self.present)
                .transition(Transition::new(Duration::from_millis(200)).easing(Easing::Linear))
                .sample(window, cx);
            self.last_presence.set(p);
            div()
        }
    }

    /// Inlined `transition` adopts initial value immediately, interpolates smoothly, reverses
    /// proportionally mid-flight, settles with zero idle frames, and snaps under `reduce_motion`.
    #[gpui::test]
    fn inlined_transition_and_presence_retarget_and_reduce_motion(cx: &mut gpui::TestAppContext) {
        let last_val = Rc::new(Cell::new(-1.0_f32));
        let last_presence = Rc::new(Cell::new(stable_presence(false)));
        let v_cell = Rc::clone(&last_val);
        let p_cell = Rc::clone(&last_presence);
        let (host, cx) = cx.add_window_view(|_, _| MotionHost {
            target: 0.0,
            present: false,
            last_val: v_cell,
            last_presence: p_cell,
        });
        cx.update(|_, cx| cx.set_reduce_motion(false));
        draw(cx);
        assert_eq!(last_val.get(), 0.0, "first frame adopts target immediately");
        assert!(!last_presence.get().should_render());
        assert_eq!(
            cx.update(|window, cx| window.simulate_next_frame(cx)),
            0,
            "settled motion requests zero idle frames"
        );

        // Start transitioning 0 -> 1 and Presence false -> true; halfway at 100 ms.
        host.update(cx, |h, cx| {
            h.target = 1.0;
            h.present = true;
            cx.notify();
        });
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(100));
        draw(cx);
        assert!(
            (last_val.get() - 0.5).abs() < 0.05,
            "halfway value: {}",
            last_val.get()
        );
        assert_eq!(last_presence.get().phase, PresencePhase::Entering);
        assert!((last_presence.get().progress - 0.5).abs() < 0.05);

        // Mid-flight reversal back to 0 / false shortens duration proportionally (~100 ms).
        host.update(cx, |h, cx| {
            h.target = 0.0;
            h.present = false;
            cx.notify();
        });
        draw(cx);
        assert!(
            (last_val.get() - 0.5).abs() < 0.05,
            "reversal starts continuously from live value"
        );
        assert_eq!(last_presence.get().phase, PresencePhase::Exiting);
        cx.executor().advance_clock(Duration::from_millis(110));
        // Drain animation callbacks queued during the active transition, then redraw settled.
        let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
        draw(cx);
        assert_eq!(last_val.get(), 0.0, "reversed transition settled cleanly");
        assert_eq!(last_presence.get().phase, PresencePhase::Absent);
        assert_eq!(
            cx.update(|window, cx| window.simulate_next_frame(cx)),
            0,
            "settled after reversal requests zero idle frames"
        );

        // Reduced motion snaps immediately on the first frame.
        cx.update(|_, cx| cx.set_reduce_motion(true));
        host.update(cx, |h, cx| {
            h.target = 1.0;
            h.present = true;
            cx.notify();
        });
        draw(cx);
        assert_eq!(last_val.get(), 1.0);
        assert_eq!(last_presence.get().phase, PresencePhase::Present);
        assert_eq!(last_presence.get().progress, 1.0);
    }
}
