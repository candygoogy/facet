//! Smooth mouse-wheel scrolling shared by every scrolling area in snip-ui.
//!
//! A discrete wheel notch (`ScrollDelta::Lines`) eases toward its target on Facet's
//! 250 ms decelerate curve ([`crate::widgets::motion::NORMAL`]), launching immediately at the
//! curve's initial speed so the very first frame after a notch already moves. Further notches
//! mid-flight retarget from the current position and velocity, adding to the remaining travel
//! so a fast wheel spin stays continuous without stuttering, snapping back, or overshooting
//! the content bounds.
//!
//! Precise pixel streams (`ScrollDelta::Pixels`, from Windows' precision touchpads and touch
//! gestures) follow 1:1 with no easing. External offset writes (scrollbar thumb drags, page
//! switches, `ScrollHandle::scroll_to_item`) are detected and adopted directly. With Windows'
//! "Animation effects" off (`App::reduce_motion`), wheel notches jump immediately. Frames are
//! requested only while an animation is moving.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Element, ElementId, Global, GlobalElementId, Hitbox,
    HitboxBehavior, HitboxId, InspectorElementId, IntoElement, LayoutId, Pixels, Point,
    ScrollEvent, ScrollHandle, SpringConfig, SpringState, Window, point, px,
};

use crate::widgets::motion::NORMAL;

/// Time scale of a discrete wheel notch: Facet's "normal" 250 ms.
pub const WHEEL_DURATION: Duration = NORMAL;

/// Positional tolerance (in logical pixels) below which an animation settles cleanly.
const SETTLE_EPSILON: f32 = 0.25;

/// Minimum change in logical pixels counted as movement.
const MOVE_EPSILON: f32 = 1e-4;

/// Threshold above which a difference between the handle's offset and our last write counts
/// as an external change (scrollbar drag, programmatic jump, layout clamp).
const EXTERNAL_EPSILON: f32 = 0.01;

/// Upper bound on a single integration step, avoiding degenerate `0.0 * inf` on clock jumps.
const MAX_STEP_SECS: f32 = 10.0;

/// Natural angular frequency ($\omega = 2\pi / T$) for [`WHEEL_DURATION`].
fn wheel_omega() -> f32 {
    std::f32::consts::TAU / WHEEL_DURATION.as_secs_f32()
}

/// Critically damped spring ($\zeta = 1$, no overshoot) matching [`WHEEL_DURATION`].
///
/// Starting from rest with initial velocity $\omega (\text{target} - \text{pos})$ produces
/// the monotonic decelerate curve $p(t) = \text{target} - (\text{target} - p_0) e^{-\omega t}$,
/// matching `cubic-bezier(0, 0, 0, 1)` over 250 ms while supporting velocity-continuous
/// retargeting across any sequence of wheel notches without overshooting.
fn scroll_spring() -> SpringConfig {
    let omega = wheel_omega();
    SpringConfig::new(omega * omega, 2.0 * omega, 1.0)
}

/// Non-negative finite maximum scroll extent.
fn sanitize_max(max_scroll: f32) -> f32 {
    if max_scroll.is_finite() {
        max_scroll.max(0.0)
    } else {
        0.0
    }
}

/// Clamps a GPUI scroll offset to `[-max_scroll, 0.0]` (`0.0` is the top).
fn clamp_offset(offset: f32, max_scroll: f32) -> f32 {
    offset.clamp(-max_scroll, 0.0)
}

/// Pure 1D smooth scroll animator along one axis (GPUI offset convention: `0.0` at the top,
/// `-max_scroll` at the bottom).
#[derive(Clone, Debug)]
pub struct ScrollAnimator {
    position: f32,
    velocity: f32,
    target: f32,
    active: bool,
    updated_at: Option<Instant>,
}

impl Default for ScrollAnimator {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollAnimator {
    /// Creates an idle animator resting at offset `0.0`.
    pub fn new() -> Self {
        Self {
            position: 0.0,
            velocity: 0.0,
            target: 0.0,
            active: false,
            updated_at: None,
        }
    }

    /// Current animated scroll offset in logical pixels.
    pub fn position(&self) -> f32 {
        self.position
    }

    /// Current instantaneous scroll velocity in logical pixels per second.
    pub fn velocity(&self) -> f32 {
        self.velocity
    }

    /// Current clamped target offset in logical pixels.
    pub fn target(&self) -> f32 {
        self.target
    }

    /// Whether an animation is still in flight and needs further frames.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Applies a discrete mouse-wheel delta (`delta` in logical pixels; negative scrolls down).
    ///
    /// Adds `delta` to the current target (clamped to `[-max_scroll, 0.0]`). Starting from
    /// rest launches at the decelerate curve's initial speed so the first frame moves at once;
    /// retargeting while already moving preserves both position and velocity verbatim. With
    /// `reduce_motion`, jumps straight to the target without animating.
    ///
    /// Returns `true` when the offset moved or an animation is active.
    pub fn add_wheel_delta(
        &mut self,
        delta: f32,
        max_scroll: f32,
        now: Instant,
        reduce_motion: bool,
    ) -> bool {
        let max_scroll = sanitize_max(max_scroll);
        if !delta.is_finite() {
            return self.active;
        }

        if self.active {
            self.step(now, max_scroll);
        } else {
            self.position = clamp_offset(self.position, max_scroll);
            self.target = self.position;
            self.velocity = 0.0;
        }

        let base_target = if self.active {
            self.target
        } else {
            self.position
        };
        let new_target = clamp_offset(base_target + delta, max_scroll);

        if reduce_motion {
            let moved = (new_target - self.position).abs() > MOVE_EPSILON;
            self.position = new_target;
            self.target = new_target;
            self.velocity = 0.0;
            self.active = false;
            self.updated_at = Some(now);
            return moved;
        }

        if self.active {
            self.target = new_target;
            let spring = scroll_spring();
            let state = SpringState {
                position: self.position,
                velocity: self.velocity,
            };
            if spring.is_settled(state, self.target, SETTLE_EPSILON) {
                self.position = self.target;
                self.velocity = 0.0;
                self.active = false;
            } else {
                self.updated_at = Some(now);
            }
            return true;
        }

        if (new_target - self.position).abs() <= SETTLE_EPSILON {
            let moved = (new_target - self.position).abs() > MOVE_EPSILON;
            self.position = new_target;
            self.target = new_target;
            self.velocity = 0.0;
            self.active = false;
            self.updated_at = Some(now);
            return moved;
        }

        self.target = new_target;
        self.velocity = wheel_omega() * (self.target - self.position);
        self.updated_at = Some(now);
        self.active = true;
        true
    }

    /// Applies a precise pixel delta (touchpad or high-resolution stream) 1:1 with no easing,
    /// cancelling any running wheel animation.
    ///
    /// Returns `true` if the offset changed.
    pub fn apply_pixel_delta(&mut self, delta: f32, max_scroll: f32, now: Instant) -> bool {
        let max_scroll = sanitize_max(max_scroll);
        if !delta.is_finite() {
            return false;
        }
        if self.active {
            self.step(now, max_scroll);
        }
        let before = self.position;
        let next = clamp_offset(self.position + delta, max_scroll);
        self.position = next;
        self.target = next;
        self.velocity = 0.0;
        self.active = false;
        self.updated_at = Some(now);
        (next - before).abs() > MOVE_EPSILON
    }

    /// Advances the animation to `now`, clamping both position and target to `[-max_scroll, 0.0]`.
    ///
    /// Returns `true` if the offset changed on this step.
    pub fn step(&mut self, now: Instant, max_scroll: f32) -> bool {
        let max_scroll = sanitize_max(max_scroll);
        self.target = clamp_offset(self.target, max_scroll);
        if !self.active {
            let clamped = clamp_offset(self.position, max_scroll);
            let moved = (clamped - self.position).abs() > MOVE_EPSILON;
            self.position = clamped;
            self.target = clamped;
            self.velocity = 0.0;
            self.updated_at = Some(now);
            return moved;
        }

        let dt = self
            .updated_at
            .map_or(0.0, |prev| {
                now.saturating_duration_since(prev).as_secs_f32()
            })
            .min(MAX_STEP_SECS);
        self.updated_at = Some(now);

        let before = self.position;
        let spring = scroll_spring();
        let next = spring.step(
            SpringState {
                position: self.position,
                velocity: self.velocity,
            },
            self.target,
            dt,
        );

        let mut pos = next.position;
        let mut vel = next.velocity;
        if !pos.is_finite() || !vel.is_finite() {
            pos = self.target;
            vel = 0.0;
        }

        let min_offset = -max_scroll;
        if pos <= min_offset {
            pos = min_offset;
            if vel < 0.0 {
                vel = 0.0;
            }
        } else if pos >= 0.0 {
            pos = 0.0;
            if vel > 0.0 {
                vel = 0.0;
            }
        }

        let state = SpringState {
            position: pos,
            velocity: vel,
        };
        if spring.is_settled(state, self.target, SETTLE_EPSILON) {
            self.position = self.target;
            self.velocity = 0.0;
            self.active = false;
        } else {
            self.position = pos;
            self.velocity = vel;
        }

        (self.position - before).abs() > MOVE_EPSILON
    }

    /// Adopts an external offset (scrollbar drag, page switch, `scroll_to_item`) immediately
    /// and stops any running animation.
    pub fn snap_to(&mut self, offset: f32, max_scroll: f32, now: Instant) {
        let max_scroll = sanitize_max(max_scroll);
        let clamped = if offset.is_finite() {
            clamp_offset(offset, max_scroll)
        } else {
            0.0
        };
        self.position = clamped;
        self.target = clamped;
        self.velocity = 0.0;
        self.active = false;
        self.updated_at = Some(now);
    }

    /// Jumps any running animation directly to its clamped target (used when reduced motion
    /// turns on mid-scroll). Returns `true` if the offset changed.
    pub fn finish_immediately(&mut self, max_scroll: f32) -> bool {
        let max_scroll = sanitize_max(max_scroll);
        let before = self.position;
        let clamped = clamp_offset(self.target, max_scroll);
        self.position = clamped;
        self.target = clamped;
        self.velocity = 0.0;
        self.active = false;
        (self.position - before).abs() > MOVE_EPSILON
    }

    /// Clamps the active target and position after layout changes the scrollable extent.
    pub fn clamp_bounds(&mut self, max_scroll: f32) {
        let max_scroll = sanitize_max(max_scroll);
        self.target = clamp_offset(self.target, max_scroll);
        self.position = clamp_offset(self.position, max_scroll);
        if self.active {
            let spring = scroll_spring();
            let state = SpringState {
                position: self.position,
                velocity: self.velocity,
            };
            if spring.is_settled(state, self.target, SETTLE_EPSILON) {
                self.position = self.target;
                self.velocity = 0.0;
                self.active = false;
            }
        }
    }
}

/// Identifies which nested [`SmoothScroll`] under the pointer owns the current scroll event.
///
/// Capture listeners run outside-in, so every eligible [`SmoothScroll`] writes its own
/// hitbox before its children paint, leaving the innermost area in charge when the handle
/// listeners run after the children paint.
#[derive(Default)]
struct SmoothScrollOwner(Option<HitboxId>);

impl Global for SmoothScrollOwner {}

fn claim_scroll(hitbox: HitboxId, cx: &mut App) {
    cx.default_global::<SmoothScrollOwner>().0 = Some(hitbox);
}

fn owns_scroll(hitbox: HitboxId, cx: &App) -> bool {
    cx.try_global::<SmoothScrollOwner>()
        .is_some_and(|owner| owner.0 == Some(hitbox))
}

#[derive(Default)]
struct SmoothScrollState {
    animator: ScrollAnimator,
    last_written: Option<f32>,
    /// Ring position in the content, independent of scrolling, and the area's height. A
    /// wheel can still move away from a focused row until the keyboard moves the ring again.
    focus: Option<(Point<Pixels>, Pixels)>,
}

impl SmoothScrollState {
    fn external_change(&self, actual: f32) -> bool {
        self.last_written
            .is_none_or(|written| (actual - written).abs() > EXTERNAL_EPSILON)
    }
}

/// Prepaint state kept between [`SmoothScroll::prepaint`] and [`SmoothScroll::paint`].
#[doc(hidden)]
pub struct SmoothScrollPrepaint {
    state: Rc<RefCell<SmoothScrollState>>,
    hitbox: Option<Hitbox>,
}

/// Wraps a vertically scrollable element (one styled with `.overflow_y_scroll()` and
/// `.track_scroll(&handle)`) so mouse-wheel notches scroll smoothly while touchpads,
/// scrollbar drags, and programmatic jumps stay direct.
///
/// Delegates layout directly to its child, imposing no extra box or dimensions.
pub struct SmoothScroll {
    id: ElementId,
    handle: ScrollHandle,
    child: AnyElement,
}

impl SmoothScroll {
    /// Wraps `child`, driving smooth wheel scrolling through `handle` under keyed state `id`.
    pub fn new(id: impl Into<ElementId>, handle: &ScrollHandle, child: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            handle: handle.clone(),
            child: child.into_any_element(),
        }
    }
}

impl Element for SmoothScroll {
    type RequestLayoutState = ();
    type PrepaintState = SmoothScrollPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let Some(global_id) = id else {
            self.child.prepaint(window, cx);
            return SmoothScrollPrepaint {
                state: Rc::new(RefCell::new(SmoothScrollState::default())),
                hitbox: None,
            };
        };

        let state = window.with_element_state(
            global_id,
            |state: Option<Rc<RefCell<SmoothScrollState>>>, _| {
                let state = state.unwrap_or_default();
                (state.clone(), state)
            },
        );

        let now = cx.background_executor().now();
        let reduced = cx.reduce_motion();
        {
            let mut s = state.borrow_mut();
            let actual = self.handle.offset().y.as_f32();
            let max_scroll = self.handle.max_offset().y.as_f32().max(0.0);
            if s.external_change(actual) {
                s.animator.snap_to(actual, max_scroll, now);
                s.last_written = Some(actual);
            } else if s.animator.is_active() {
                let moved = if reduced {
                    s.animator.finish_immediately(max_scroll)
                } else {
                    s.animator.step(now, max_scroll)
                };
                let next_y = s.animator.position();
                let mut offset = self.handle.offset();
                offset.y = px(next_y);
                self.handle.set_offset(offset);
                s.last_written = Some(next_y);
                if s.animator.is_active() || moved {
                    window.request_animation_frame();
                }
            }
        }

        // Only a ring inside this scroll area should move it (never the navigation,
        // title bar or footer). Leave an enclosing area's request as it was.
        let outside = window.take_autoscroll();
        self.child.prepaint(window, cx);
        let ring = window.take_autoscroll();
        if let Some(outside) = outside {
            window.request_autoscroll(outside);
        }
        {
            let mut s = state.borrow_mut();
            let after = self.handle.offset().y.as_f32();
            let fresh_max = self.handle.max_offset().y.as_f32().max(0.0);
            // An offset taken over above was cut to the reach of the last layout, which may be
            // another page's: at rest, the animator goes on from where the content is.
            let astray =
                !s.animator.is_active() && (s.animator.position() - after).abs() > EXTERNAL_EPSILON;
            if s.external_change(after) || astray {
                s.animator.snap_to(after, fresh_max, now);
                s.last_written = Some(after);
            } else if s.animator.is_active() {
                s.animator.clamp_bounds(fresh_max);
            }
            let focus = ring.map(|r| {
                let place = r.origin - bounds.origin - point(px(0.), px(after));
                (place, bounds.size.height)
            });
            // Rows snap to whole pixels and the offset doesn't: scrolling alone shifts the
            // place by up to a DIP or so. The next control is far more than that away.
            let moved = match (focus, s.focus) {
                (Some((place, height)), Some((old, before))) => {
                    (place.y - old.y).abs() > px(2.)
                        || (place.x - old.x).abs() > px(2.)
                        || height != before
                }
                (now, before) => now != before,
            };
            if moved {
                s.focus = focus;
                if let Some(r) = ring {
                    // Leave room for the double border and the row's label. Aim relative
                    // to the current destination so repeated Tab presses don't overshoot.
                    let pad = px(16.).min(((bounds.size.height - r.size.height) / 2.).max(px(0.)));
                    let target = s.animator.target();
                    let shift = px(target - after);
                    let above = bounds.top() + pad - r.top() - shift;
                    let below = bounds.bottom() - pad - r.bottom() - shift;
                    let delta = above.max(px(0.)) + below.min(px(0.));
                    if delta.abs() > px(SETTLE_EPSILON)
                        && s.animator
                            .add_wheel_delta(delta.as_f32(), fresh_max, now, reduced)
                    {
                        let mut offset = self.handle.offset();
                        offset.y = px(s.animator.position());
                        self.handle.set_offset(offset);
                        s.last_written = Some(offset.y.as_f32());
                        window.request_animation_frame();
                    }
                }
            }
        }

        // Inserted after `child.prepaint` so a child with `.occlude()` (such as a floating
        // menu surface) does not block its own smooth scroll area, while later deferred
        // popups still occlude scroll areas behind them.
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        SmoothScrollPrepaint {
            state,
            hitbox: Some(hitbox),
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(hitbox) = prepaint.hitbox.as_ref() {
            let hitbox_id = hitbox.id;
            window.on_mouse_event(move |_: &ScrollEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && hitbox_id.should_handle_scroll(window) {
                    claim_scroll(hitbox_id, cx);
                }
            });
        }

        self.child.paint(window, cx);

        if let Some(hitbox) = prepaint.hitbox.as_ref() {
            let hitbox_id = hitbox.id;
            let state = prepaint.state.clone();
            let handle = self.handle.clone();
            let line_height = window.line_height();
            let view = window.current_view();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture
                    || !hitbox_id.should_handle_scroll(window)
                    || !owns_scroll(hitbox_id, cx)
                {
                    return;
                }
                cx.default_global::<SmoothScrollOwner>().0 = None;

                let pixel_delta = event.delta.pixel_delta(line_height);
                // Ignore horizontal-only scrolls so GPUI's Div does not remap x onto y.
                if pixel_delta.y == px(0.0)
                    || (event.delta.precise() && pixel_delta.x.abs() > pixel_delta.y.abs())
                {
                    cx.stop_propagation();
                    return;
                }

                let now = cx.background_executor().now();
                let reduced = cx.reduce_motion();
                let max_scroll = handle.max_offset().y.as_f32().max(0.0);
                let mut s = state.borrow_mut();
                let actual = handle.offset().y.as_f32();
                if s.external_change(actual) {
                    s.animator.snap_to(actual, max_scroll, now);
                    s.last_written = Some(actual);
                }

                let delta_y = pixel_delta.y.as_f32();
                let needs_redraw = if event.delta.precise() {
                    let moved = s.animator.apply_pixel_delta(delta_y, max_scroll, now);
                    let next_y = s.animator.position();
                    let mut offset = handle.offset();
                    offset.y = px(next_y);
                    handle.set_offset(offset);
                    s.last_written = Some(next_y);
                    moved
                } else {
                    let changed = s
                        .animator
                        .add_wheel_delta(delta_y, max_scroll, now, reduced);
                    let next_y = s.animator.position();
                    let mut offset = handle.offset();
                    offset.y = px(next_y);
                    handle.set_offset(offset);
                    s.last_written = Some(next_y);
                    changed || s.animator.is_active()
                };
                drop(s);

                cx.stop_propagation();
                if needs_redraw {
                    cx.notify(view);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_accumulates_per_notch_and_first_frame_moves() {
        let t0 = Instant::now();
        let mut anim = ScrollAnimator::new();

        assert!(anim.add_wheel_delta(-60.0, 1000.0, t0, false));
        assert_eq!(anim.target(), -60.0);
        assert!(anim.is_active());

        // Even a single 240 Hz frame (~4 ms) already moves meaningfully toward the target.
        assert!(anim.step(t0 + Duration::from_millis(4), 1000.0));
        assert!(
            anim.position() < -4.0,
            "first frame moved: {}",
            anim.position()
        );
        assert!(anim.position() > -60.0);

        // A second notch mid-flight adds to the previous target, not the current position.
        assert!(anim.add_wheel_delta(-60.0, 1000.0, t0 + Duration::from_millis(40), false));
        assert_eq!(anim.target(), -120.0);

        // Settles cleanly at the accumulated target and stops requesting frames.
        anim.step(t0 + Duration::from_millis(500), 1000.0);
        assert_eq!(anim.position(), -120.0);
        assert_eq!(anim.velocity(), 0.0);
        assert!(!anim.is_active());
    }

    #[test]
    fn retarget_preserves_position_and_velocity_continuity() {
        let t0 = Instant::now();
        let mut anim = ScrollAnimator::new();

        anim.add_wheel_delta(-100.0, 1000.0, t0, false);
        let t1 = t0 + Duration::from_millis(40);
        anim.step(t1, 1000.0);
        let pos_before = anim.position();
        let vel_before = anim.velocity();
        assert!(vel_before < -100.0, "moving downward: {vel_before}");

        // Same-direction retarget: zero jump in position, exact velocity carried over.
        anim.add_wheel_delta(-100.0, 1000.0, t1, false);
        assert_eq!(anim.position(), pos_before);
        assert_eq!(anim.velocity(), vel_before);
        assert_eq!(anim.target(), -200.0);

        // A tiny step forward follows the carried velocity without snapping or overshooting.
        anim.step(t1 + Duration::from_millis(1), 1000.0);
        assert!(anim.position() < pos_before);
        assert!(anim.position() > -200.0);

        // Reversal mid-flight also keeps position and velocity continuous and settles cleanly.
        let t2 = t1 + Duration::from_millis(20);
        anim.step(t2, 1000.0);
        let pos_rev = anim.position();
        let vel_rev = anim.velocity();
        assert!(vel_rev < 0.0);

        anim.add_wheel_delta(200.0, 1000.0, t2, false);
        assert_eq!(anim.position(), pos_rev);
        assert_eq!(anim.velocity(), vel_rev);
        assert_eq!(anim.target(), 0.0);

        for step_ms in (4..=600).step_by(4) {
            anim.step(t2 + Duration::from_millis(step_ms), 1000.0);
            assert!(
                anim.position() <= 0.0 && anim.position() >= -1000.0,
                "clamped within bounds: {}",
                anim.position()
            );
        }
        assert_eq!(anim.position(), 0.0);
        assert!(!anim.is_active());
    }

    #[test]
    fn clamps_at_both_ends_without_overshoot() {
        let t0 = Instant::now();
        let max_scroll = 150.0;
        let mut anim = ScrollAnimator::new();

        // Already at top: scrolling up does nothing and stays idle.
        assert!(!anim.add_wheel_delta(60.0, max_scroll, t0, false));
        assert_eq!(anim.position(), 0.0);
        assert_eq!(anim.target(), 0.0);
        assert!(!anim.is_active());

        // Scroll past the bottom bound: target clamps to -max_scroll and never overshoots.
        anim.add_wheel_delta(-100.0, max_scroll, t0, false);
        anim.add_wheel_delta(-100.0, max_scroll, t0 + Duration::from_millis(20), false);
        assert_eq!(anim.target(), -max_scroll);

        for step_ms in (24..=500).step_by(4) {
            anim.step(t0 + Duration::from_millis(step_ms), max_scroll);
            assert!(
                anim.position() >= -max_scroll && anim.position() <= 0.0,
                "bottom clamp violated: {}",
                anim.position()
            );
        }
        assert_eq!(anim.position(), -max_scroll);
        assert!(!anim.is_active());

        // Scroll past the top bound from the bottom: clamps to 0.0 without overshooting.
        let t1 = t0 + Duration::from_millis(600);
        anim.add_wheel_delta(300.0, max_scroll, t1, false);
        assert_eq!(anim.target(), 0.0);

        for step_ms in (4..=500).step_by(4) {
            anim.step(t1 + Duration::from_millis(step_ms), max_scroll);
            assert!(
                anim.position() >= -max_scroll && anim.position() <= 0.0,
                "top clamp violated: {}",
                anim.position()
            );
        }
        assert_eq!(anim.position(), 0.0);
        assert!(!anim.is_active());
    }

    #[test]
    fn pixel_deltas_apply_directly_and_cancel_wheel_motion() {
        let t0 = Instant::now();
        let mut anim = ScrollAnimator::new();

        // Direct 1:1 from rest.
        assert!(anim.apply_pixel_delta(-37.5, 500.0, t0));
        assert_eq!(anim.position(), -37.5);
        assert_eq!(anim.target(), -37.5);
        assert_eq!(anim.velocity(), 0.0);
        assert!(!anim.is_active());

        // Mid-wheel animation: pixel delta takes over from current position with no easing.
        anim.add_wheel_delta(-120.0, 500.0, t0, false);
        let t1 = t0 + Duration::from_millis(30);
        anim.step(t1, 500.0);
        let mid = anim.position();
        assert!(anim.is_active());

        assert!(anim.apply_pixel_delta(-12.5, 500.0, t1));
        assert!((anim.position() - (mid - 12.5)).abs() < 1e-4);
        assert_eq!(anim.target(), anim.position());
        assert_eq!(anim.velocity(), 0.0);
        assert!(!anim.is_active());

        // Clamps to bounds too.
        anim.apply_pixel_delta(-1000.0, 500.0, t1);
        assert_eq!(anim.position(), -500.0);
        anim.apply_pixel_delta(1000.0, 500.0, t1);
        assert_eq!(anim.position(), 0.0);
    }

    #[test]
    fn reduced_motion_scrolls_immediately() {
        let t0 = Instant::now();
        let mut anim = ScrollAnimator::new();

        assert!(anim.add_wheel_delta(-90.0, 500.0, t0, true));
        assert_eq!(anim.position(), -90.0);
        assert_eq!(anim.target(), -90.0);
        assert_eq!(anim.velocity(), 0.0);
        assert!(!anim.is_active());

        // Clamps under reduced motion too.
        assert!(anim.add_wheel_delta(-1000.0, 500.0, t0, true));
        assert_eq!(anim.position(), -500.0);
        assert!(!anim.is_active());
    }
}
