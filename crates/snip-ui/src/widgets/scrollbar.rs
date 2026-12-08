//! WinUI 3 overlay vertical scrollbar (`ScrollBar_themeresources.xaml`) on GPUI's
//! [`ScrollHandle`].
//!
//! - **Panning indicator** (while scrolling, pointer outside): 2-DIP wide rounded pill,
//!   min height 32 DIPs, 2 DIPs from the right edge, drawn in `ControlStrongFillColorDefault`
//!   (`p.strong_fill`). Fades out over 83 ms after 2 s without scrolling.
//! - **Expanded** (pointer over the 12-DIP right hit zone): after a 400 ms hover delay,
//!   grows over 167 ms on `cubic-bezier(0, 0, 0, 1)` into a 12-DIP track (`p.fly`) with
//!   a 6-DIP rounded pill thumb (radius 3) and 8-DIP top/bottom arrow glyphs fading in over
//!   83 ms. Contracts 500 ms after the pointer leaves over 167 ms, then hides after 2 s.
//! - **Speed**: zero animation frames at rest and zero animation frames while waiting on
//!   the 400 ms / 500 ms / 2 s timers (a single async timer wakes the window at the exact
//!   deadline; frames are requested only during active 83 ms / 167 ms interpolation).
//! - **Reduced motion**: instant show, expand, contract and hide (0 ms ramps, matching
//!   WinUI's `ExpandedWithoutAnimation` / `CollapsedWithoutAnimation`).

use std::time::{Duration, Instant};

use crate::theme::palette;
use crate::widgets::DebugSelector;
use crate::widgets::icon::glyph;
use crate::widgets::motion::Easing;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Bounds, DispatchPhase, ElementId, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, RenderOnce,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, canvas,
    div, px,
};

/// Full width of the expanded scrollbar track and hit target (`ScrollBarSize`).
pub const TRACK_WIDTH: f32 = 12.0;
/// Corner radius of the expanded track (`ScrollBarCornerRadius * 2`).
pub const TRACK_RADIUS: f32 = 6.0;
/// Width of the panning indicator pill (scrolling without hover).
pub const PANNING_WIDTH: f32 = 2.0;
/// Right inset of the panning indicator from the viewport's right edge.
pub const PANNING_RIGHT_INSET: f32 = 2.0;
/// Visual width of the expanded thumb pill.
pub const EXPANDED_THUMB_WIDTH: f32 = 6.0;
/// Corner radius of the expanded thumb (`ScrollBarCornerRadius`).
pub const THUMB_RADIUS: f32 = 3.0;
/// Minimum thumb height (`VerticalPanningThumb.MinHeight`).
pub const MIN_THUMB_HEIGHT: f32 = 32.0;
/// Height of each top/bottom arrow repeat button (`ScrollBarSize`).
pub const ARROW_BUTTON_HEIGHT: f32 = 12.0;
/// Font size of the top/bottom arrow glyphs (`ScrollBarButtonArrowIconFontSize`).
pub const ARROW_GLYPH_SIZE: f32 = 8.0;
/// Scale applied to an arrow glyph while pressed (`ScrollBarButtonArrowScalePressed`).
pub const ARROW_PRESSED_SCALE: f32 = 0.875;
/// Scroll step per arrow button click, in logical pixels.
pub const ARROW_STEP: f32 = 48.0;

/// Hover delay before expanding (`ScrollBarExpandBeginTime`).
pub const EXPAND_DELAY: Duration = Duration::from_millis(400);
/// Duration of thumb expand/contract (`ScrollBarExpandDuration` / `ScrollBarContractDuration`).
pub const EXPAND_DURATION: Duration = Duration::from_millis(167);
/// Delay after pointer leaves before contracting (`ScrollBarContractBeginTime`).
pub const CONTRACT_DELAY: Duration = Duration::from_millis(500);
/// Delay after scrolling stops (or pointer leaves) before hiding (`ScrollBarContractDelay`).
pub const HIDE_DELAY: Duration = Duration::from_millis(2_000);
/// Opacity fade duration (`ScrollBarOpacityChangeDuration`).
pub const FADE_DURATION: Duration = Duration::from_millis(83);

/// Initial hold delay before an arrow button starts repeating.
const ARROW_REPEAT_DELAY: Duration = Duration::from_millis(400);
/// Repeat cadence while an arrow button is held (`RepeatButton.Interval = 50`).
const ARROW_REPEAT_INTERVAL: Duration = Duration::from_millis(50);
/// Vertical inset of the track inside the viewport.
const TRACK_INSET_Y: f32 = 2.0;
/// Gap between the arrow buttons and the thumb lane.
const THUMB_LANE_GAP: f32 = 2.0;
/// Minimum scrollable extent (in DIPs) before the scrollbar appears.
const SCROLLABLE_EPSILON: f32 = 0.5;
/// Minimum scroll delta (in DIPs) counted as scroll activity.
const OFFSET_EPSILON: f32 = 0.05;

/// Segoe Fluent Icons `CaretUpSolid8` (`VerticalDecrementTemplate`).
const ARROW_UP: &str = "\u{EDDB}";
/// Segoe Fluent Icons `CaretDownSolid8` (`VerticalIncrementTemplate`).
const ARROW_DOWN: &str = "\u{EDDC}";

/// WinUI 3 `ControlFastOutSlowInKeySpline` (`0, 0, 0, 1`).
fn fast_out_slow_in(t: f32) -> f32 {
    Easing::CubicBezier {
        x1: 0.0,
        y1: 0.0,
        x2: 0.0,
        y2: 1.0,
    }
    .sample(t.clamp(0.0, 1.0))
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

/// Computes the thumb's `(top, height)` inside the vertical lane `[lane_top, lane_top + lane_height]`.
///
/// Returns `None` when the content does not overflow (`max_scroll <= 0.5`) or the viewport / lane
/// has zero height.
pub fn thumb_geometry(
    viewport_height: f32,
    max_scroll: f32,
    scroll_offset_y: f32,
    lane_top: f32,
    lane_height: f32,
) -> Option<(f32, f32)> {
    if !viewport_height.is_finite()
        || !max_scroll.is_finite()
        || !lane_height.is_finite()
        || max_scroll <= SCROLLABLE_EPSILON
        || viewport_height <= 0.0
        || lane_height <= 0.0
    {
        return None;
    }
    let content_height = viewport_height + max_scroll;
    let raw_height = (viewport_height / content_height) * lane_height;
    let min_height = MIN_THUMB_HEIGHT.min(lane_height);
    let thumb_height = raw_height.clamp(min_height, lane_height);
    let travel = (lane_height - thumb_height).max(0.0);
    let progress = (-scroll_offset_y / max_scroll).clamp(0.0, 1.0);
    let thumb_top = lane_top + progress * travel;
    Some((thumb_top, thumb_height))
}

/// Converts a dragged thumb's desired top coordinate back into a GPUI vertical scroll offset
/// (`0.0` at the top, `-max_scroll` at the bottom).
pub fn scroll_offset_for_thumb_top(
    thumb_top: f32,
    lane_top: f32,
    lane_height: f32,
    thumb_height: f32,
    max_scroll: f32,
) -> f32 {
    if !max_scroll.is_finite() || max_scroll <= SCROLLABLE_EPSILON {
        return 0.0;
    }
    let travel = (lane_height - thumb_height).max(0.0);
    if travel <= 0.0 {
        return 0.0;
    }
    let progress = ((thumb_top - lane_top) / travel).clamp(0.0, 1.0);
    -progress * max_scroll
}

/// Visual `(width, right_inset, corner_radius)` of the thumb at expansion progress `expand` (`0..=1`).
pub fn thumb_visual_metrics(expand: f32) -> (f32, f32, f32) {
    let e = expand.clamp(0.0, 1.0);
    let width = lerp(PANNING_WIDTH, EXPANDED_THUMB_WIDTH, e);
    let expanded_right = (TRACK_WIDTH - EXPANDED_THUMB_WIDTH) * 0.5;
    let right_inset = lerp(PANNING_RIGHT_INSET, expanded_right, e);
    let radius = lerp(PANNING_WIDTH * 0.5, THUMB_RADIUS, e);
    (width, right_inset, radius)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Curve {
    Linear,
    FastOutSlowIn,
}

#[derive(Clone, Copy, Debug)]
struct AnimScalar {
    from: f32,
    to: f32,
    started: Option<Instant>,
    duration: Duration,
    curve: Curve,
}

impl AnimScalar {
    fn settled(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started: None,
            duration: Duration::ZERO,
            curve: Curve::Linear,
        }
    }

    fn value_at(&self, now: Instant) -> f32 {
        match self.started {
            Some(started) if !self.duration.is_zero() => {
                let t = (now.saturating_duration_since(started).as_secs_f32()
                    / self.duration.as_secs_f32())
                .clamp(0.0, 1.0);
                let eased = match self.curve {
                    Curve::Linear => t,
                    Curve::FastOutSlowIn => fast_out_slow_in(t),
                };
                self.from + (self.to - self.from) * eased
            }
            _ => self.to,
        }
    }

    fn is_active(&self, now: Instant) -> bool {
        self.started.is_some_and(|started| {
            !self.duration.is_zero() && now.saturating_duration_since(started) < self.duration
        })
    }

    fn settle_if_done(&mut self, now: Instant, reduce_motion: bool) {
        if reduce_motion
            || self.started.is_some_and(|started| {
                self.duration.is_zero() || now.saturating_duration_since(started) >= self.duration
            })
        {
            self.from = self.to;
            self.started = None;
            self.duration = Duration::ZERO;
        }
    }

    fn animate_to(
        &mut self,
        target: f32,
        full_duration: Duration,
        curve: Curve,
        at: Instant,
        reduce_motion: bool,
    ) {
        let cur = self.value_at(at);
        if (self.to - target).abs() < 1e-4
            && (self.started.is_some() || (cur - target).abs() < 1e-4)
        {
            if reduce_motion {
                self.from = target;
                self.to = target;
                self.started = None;
                self.duration = Duration::ZERO;
            }
            return;
        }
        let dist = (target - cur).abs();
        if reduce_motion || full_duration.is_zero() || dist < 1e-4 {
            self.from = target;
            self.to = target;
            self.started = None;
            self.duration = Duration::ZERO;
            self.curve = curve;
        } else {
            self.from = cur;
            self.to = target;
            self.started = Some(at);
            self.duration = Duration::from_secs_f32(full_duration.as_secs_f32() * dist.min(1.0));
            self.curve = curve;
        }
    }
}

/// Snapshot produced by [`ScrollBarState::sample`] for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollBarSnapshot {
    /// Thumb visibility (`0.0` hidden .. `1.0` visible).
    pub visibility: f32,
    /// Expansion factor (`0.0` 2-DIP panning pill .. `1.0` 12-DIP expanded track).
    pub expand: f32,
    /// Opacity of the expanded track backdrop and arrow glyphs (`0.0` .. `1.0`).
    pub chrome_opacity: f32,
    /// `true` only while an 83 ms fade or 167 ms expand/contract ramp is actively interpolating.
    pub is_animating: bool,
    /// Earliest future timer deadline (400 ms hover, 500 ms contract, or 2 s hide), if any.
    pub next_deadline: Option<Instant>,
}

/// Pure, clock-driven state machine for the WinUI 3 overlay scrollbar.
#[derive(Clone, Debug)]
pub struct ScrollBarState {
    visibility: AnimScalar,
    expand: AnimScalar,
    chrome_opacity: AnimScalar,
    hovered: bool,
    interacting: bool,
    expand_at: Option<Instant>,
    contract_at: Option<Instant>,
    hide_at: Option<Instant>,
}

impl Default for ScrollBarState {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollBarState {
    /// Creates an idle, hidden scrollbar state that requests zero frames.
    pub fn new() -> Self {
        Self {
            visibility: AnimScalar::settled(0.0),
            expand: AnimScalar::settled(0.0),
            chrome_opacity: AnimScalar::settled(0.0),
            hovered: false,
            interacting: false,
            expand_at: None,
            contract_at: None,
            hide_at: None,
        }
    }

    /// Resets immediately to hidden/idle (for page switches or non-scrollable content).
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Whether the pointer is currently hovering the scrollbar hit zone.
    pub fn is_hovered(&self) -> bool {
        self.hovered
    }

    /// Whether a thumb drag or arrow/track press is currently active.
    pub fn is_interacting(&self) -> bool {
        self.interacting
    }

    /// Records scroll activity (wheel, touchpad, programmatic scroll while on the same page).
    pub fn on_scroll(&mut self, now: Instant, reduce_motion: bool) {
        self.advance(now, reduce_motion);
        self.visibility
            .animate_to(1.0, FADE_DURATION, Curve::Linear, now, reduce_motion);
        if !self.hovered && !self.interacting {
            self.hide_at = Some(now + HIDE_DELAY);
        }
    }

    /// Updates pointer hover over the 12-DIP scrollbar hit zone.
    pub fn set_hovered(&mut self, over: bool, now: Instant, reduce_motion: bool) {
        self.advance(now, reduce_motion);
        if self.hovered == over {
            return;
        }
        self.hovered = over;
        if over {
            self.visibility
                .animate_to(1.0, FADE_DURATION, Curve::Linear, now, reduce_motion);
            self.hide_at = None;
            self.contract_at = None;
            if self.expand.value_at(now) > 0.001 {
                self.expand_at = None;
                self.expand.animate_to(
                    1.0,
                    EXPAND_DURATION,
                    Curve::FastOutSlowIn,
                    now,
                    reduce_motion,
                );
                self.chrome_opacity.animate_to(
                    1.0,
                    FADE_DURATION,
                    Curve::Linear,
                    now,
                    reduce_motion,
                );
            } else {
                self.expand_at = Some(now + EXPAND_DELAY);
            }
        } else {
            self.expand_at = None;
            if !self.interacting {
                self.hide_at = Some(now + HIDE_DELAY);
                if self.expand.value_at(now) > 0.001 || self.expand.to > 0.5 {
                    self.contract_at = Some(now + CONTRACT_DELAY);
                }
            }
        }
    }

    /// Begins a pointer interaction (thumb drag or arrow/track press), expanding immediately.
    pub fn begin_interaction(&mut self, now: Instant, reduce_motion: bool) {
        self.advance(now, reduce_motion);
        self.interacting = true;
        self.hide_at = None;
        self.contract_at = None;
        self.expand_at = None;
        self.visibility
            .animate_to(1.0, FADE_DURATION, Curve::Linear, now, reduce_motion);
        self.expand.animate_to(
            1.0,
            EXPAND_DURATION,
            Curve::FastOutSlowIn,
            now,
            reduce_motion,
        );
        self.chrome_opacity
            .animate_to(1.0, FADE_DURATION, Curve::Linear, now, reduce_motion);
    }

    /// Ends an active pointer interaction.
    pub fn end_interaction(&mut self, still_hovered: bool, now: Instant, reduce_motion: bool) {
        self.advance(now, reduce_motion);
        self.interacting = false;
        self.hovered = still_hovered;
        if !still_hovered {
            self.expand_at = None;
            if self.expand.value_at(now) > 0.001 || self.expand.to > 0.5 {
                self.contract_at = Some(now + CONTRACT_DELAY);
            }
            self.hide_at = Some(now + HIDE_DELAY);
        }
    }

    /// Advances any elapsed delay timers in chronological order and settles finished ramps.
    fn advance(&mut self, now: Instant, reduce_motion: bool) {
        loop {
            let next = [
                self.expand_at.map(|t| (t, 0u8)),
                self.contract_at.map(|t| (t, 1u8)),
                self.hide_at.map(|t| (t, 2u8)),
            ]
            .into_iter()
            .flatten()
            .filter(|(t, _)| *t <= now)
            .min_by_key(|(t, kind)| (*t, *kind));

            let Some((at, kind)) = next else {
                break;
            };
            match kind {
                0 => {
                    self.expand_at = None;
                    if self.hovered || self.interacting {
                        self.expand.animate_to(
                            1.0,
                            EXPAND_DURATION,
                            Curve::FastOutSlowIn,
                            at,
                            reduce_motion,
                        );
                        self.chrome_opacity.animate_to(
                            1.0,
                            FADE_DURATION,
                            Curve::Linear,
                            at,
                            reduce_motion,
                        );
                    }
                }
                1 => {
                    self.contract_at = None;
                    if !self.hovered && !self.interacting {
                        self.expand.animate_to(
                            0.0,
                            EXPAND_DURATION,
                            Curve::FastOutSlowIn,
                            at,
                            reduce_motion,
                        );
                        self.chrome_opacity.animate_to(
                            0.0,
                            FADE_DURATION,
                            Curve::Linear,
                            at,
                            reduce_motion,
                        );
                    }
                }
                _ => {
                    self.hide_at = None;
                    if !self.hovered && !self.interacting {
                        self.visibility.animate_to(
                            0.0,
                            FADE_DURATION,
                            Curve::Linear,
                            at,
                            reduce_motion,
                        );
                    }
                }
            }
        }
        self.visibility.settle_if_done(now, reduce_motion);
        self.expand.settle_if_done(now, reduce_motion);
        self.chrome_opacity.settle_if_done(now, reduce_motion);
    }

    /// Evaluates the current frame's visual values, whether animation frames are needed, and
    /// the next timer deadline (if any).
    pub fn sample(&mut self, now: Instant, reduce_motion: bool) -> ScrollBarSnapshot {
        self.advance(now, reduce_motion);
        let visibility = self.visibility.value_at(now);
        let expand = self.expand.value_at(now);
        let chrome_opacity = self.chrome_opacity.value_at(now);
        let is_animating = self.visibility.is_active(now)
            || self.expand.is_active(now)
            || self.chrome_opacity.is_active(now);
        let next_deadline = [self.expand_at, self.contract_at, self.hide_at]
            .into_iter()
            .flatten()
            .min();
        ScrollBarSnapshot {
            visibility,
            expand,
            chrome_opacity,
            is_animating,
            next_deadline,
        }
    }

    /// Returns a read-only snapshot when all animation ramps are settled (zero active
    /// interpolation), letting [`ScrollBar::render`] avoid mutating its entity on idle frames.
    fn settled_snapshot(&self) -> Option<ScrollBarSnapshot> {
        if self.visibility.started.is_some()
            || self.expand.started.is_some()
            || self.chrome_opacity.started.is_some()
        {
            return None;
        }
        let next_deadline = [self.expand_at, self.contract_at, self.hide_at]
            .into_iter()
            .flatten()
            .min();
        Some(ScrollBarSnapshot {
            visibility: self.visibility.to,
            expand: self.expand.to,
            chrome_opacity: self.chrome_opacity.to,
            is_animating: false,
            next_deadline,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverPart {
    UpArrow,
    DownArrow,
    Thumb,
    Track,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Interaction {
    Drag { grab_offset_y: f32 },
    UpArrow,
    DownArrow,
    Track,
}

struct ScrollBarModel {
    state: ScrollBarState,
    epoch: usize,
    last_offset: Option<f32>,
    bounds: Bounds<Pixels>,
    hover_part: Option<HoverPart>,
    interaction: Option<Interaction>,
    timer_deadline: Option<Instant>,
    timer_task: Option<Task<()>>,
    repeat_task: Option<Task<()>>,
}

impl ScrollBarModel {
    fn new() -> Self {
        Self {
            state: ScrollBarState::new(),
            epoch: 0,
            last_offset: None,
            bounds: Bounds::default(),
            hover_part: None,
            interaction: None,
            timer_deadline: None,
            timer_task: None,
            repeat_task: None,
        }
    }

    fn reset(&mut self, epoch: usize, current_offset: Option<f32>) {
        self.state.reset();
        self.epoch = epoch;
        self.last_offset = current_offset;
        self.hover_part = None;
        self.interaction = None;
        self.timer_deadline = None;
        self.timer_task = None;
        self.repeat_task = None;
    }
}

/// Vertical WinUI 3 overlay scrollbar bound to a GPUI [`ScrollHandle`].
///
/// Place as a sibling inside the scrollable viewport's `relative()` container (after the
/// scrolling child) so it overlays the right 12 DIPs without consuming layout width.
#[derive(IntoElement)]
pub struct ScrollBar {
    id: ElementId,
    handle: ScrollHandle,
    reset_key: usize,
    selector: Option<DebugSelector>,
}

impl ScrollBar {
    /// Creates a vertical overlay scrollbar tracking `handle`.
    pub fn vertical(id: impl Into<ElementId>, handle: &ScrollHandle) -> Self {
        Self {
            id: id.into(),
            handle: handle.clone(),
            reset_key: 0,
            selector: None,
        }
    }

    /// Resets visibility cleanly whenever `key` changes (e.g. switching settings pages so the
    /// scrollbar does not flash when a new page starts at offset 0).
    pub fn reset_key(mut self, key: usize) -> Self {
        self.reset_key = key;
        self
    }

    /// Found by tests under `selector` (and `<selector>.thumb`, `<selector>.track`).
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> Self {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }
}

/// Computes `(track_top, track_height, lane_top, lane_height)` for a viewport of `height` DIPs.
fn track_layout(height: f32) -> (f32, f32, f32, f32) {
    let track_top = TRACK_INSET_Y;
    let track_height = (height - 2.0 * TRACK_INSET_Y).max(0.0);
    let lane_top = track_top + ARROW_BUTTON_HEIGHT + THUMB_LANE_GAP;
    let lane_bottom =
        (track_top + track_height - ARROW_BUTTON_HEIGHT - THUMB_LANE_GAP).max(lane_top);
    let lane_height = (lane_bottom - lane_top).max(0.0);
    (track_top, track_height, lane_top, lane_height)
}

fn hit_part(local_y: f32, track_top: f32, track_height: f32, thumb: (f32, f32)) -> HoverPart {
    if local_y < track_top + ARROW_BUTTON_HEIGHT {
        HoverPart::UpArrow
    } else if local_y > track_top + track_height - ARROW_BUTTON_HEIGHT {
        HoverPart::DownArrow
    } else if local_y >= thumb.0 && local_y <= thumb.0 + thumb.1 {
        HoverPart::Thumb
    } else {
        HoverPart::Track
    }
}

fn step_scroll(handle: &ScrollHandle, delta_y: f32) {
    let max_scroll = handle.max_offset().y.as_f32().max(0.0);
    if max_scroll <= SCROLLABLE_EPSILON {
        return;
    }
    let mut offset = handle.offset();
    let next_y = (offset.y.as_f32() + delta_y).clamp(-max_scroll, 0.0);
    offset.y = px(next_y);
    handle.set_offset(offset);
}

impl RenderOnce for ScrollBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let model = window.use_keyed_state(
            ElementId::from((self.id.clone(), "winui-scrollbar")),
            cx,
            |_, _| ScrollBarModel::new(),
        );

        let max_scroll = self.handle.max_offset().y.as_f32().max(0.0);
        let offset_y = self.handle.offset().y.as_f32().clamp(-max_scroll, 0.0);
        if max_scroll <= SCROLLABLE_EPSILON {
            let needs_reset = {
                let m = model.read(cx);
                m.epoch != self.reset_key
                    || m.state.is_hovered()
                    || m.state.is_interacting()
                    || m.timer_task.is_some()
                    || m.repeat_task.is_some()
                    || m.last_offset != Some(offset_y)
            };
            if needs_reset {
                model.update(cx, |m, _| {
                    if m.epoch != self.reset_key
                        || m.state.is_hovered()
                        || m.state.is_interacting()
                        || m.timer_task.is_some()
                        || m.repeat_task.is_some()
                    {
                        m.reset(self.reset_key, Some(offset_y));
                    } else {
                        m.last_offset = Some(offset_y);
                    }
                });
            }
            return div().id(self.id).size_0();
        }

        let handle_h = f32::from(self.handle.bounds().size.height);

        // Read-only fast-path when epoch, scroll offset, animations and scheduled timer are
        // unchanged: avoids unconditional `model.update()` mutations on idle renders.
        let fast = {
            let m = model.read(cx);
            if m.epoch == self.reset_key
                && m.last_offset
                    .is_some_and(|prev| (offset_y - prev).abs() <= OFFSET_EPSILON)
            {
                m.state.settled_snapshot().and_then(|snap| {
                    let timer_ok = match snap.next_deadline {
                        None => m.timer_task.is_none() && m.timer_deadline.is_none(),
                        Some(deadline) => {
                            let now = cx.background_executor().now();
                            now < deadline
                                && m.timer_task.is_some()
                                && m.timer_deadline.is_some_and(|d| d <= deadline)
                        }
                    };
                    if timer_ok {
                        let measured_h = f32::from(m.bounds.size.height);
                        let h = if measured_h > 0.0 {
                            measured_h
                        } else {
                            handle_h
                        };
                        Some((snap, h, m.hover_part, m.interaction))
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        };

        let (snapshot, bounds_h, hover_part, interaction) = match fast {
            Some(values) => values,
            None => {
                let now = cx.background_executor().now();
                let reduced = cx.reduce_motion();
                model.update(cx, |m, cx| {
                    if m.epoch != self.reset_key {
                        m.reset(self.reset_key, Some(offset_y));
                    }

                    match m.last_offset {
                        None => m.last_offset = Some(offset_y),
                        Some(prev) if (offset_y - prev).abs() > OFFSET_EPSILON => {
                            m.last_offset = Some(offset_y);
                            m.state.on_scroll(now, reduced);
                        }
                        Some(_) => {}
                    }

                    let snap = m.state.sample(now, reduced);

                    // Schedule one single wakeup timer if waiting on a delay (never per-frame polling).
                    if snap.is_animating {
                        m.timer_task = None;
                        m.timer_deadline = None;
                    } else if let Some(deadline) = snap.next_deadline {
                        let needs_new =
                            m.timer_deadline.is_none_or(|d| deadline < d) || m.timer_task.is_none();
                        if needs_new {
                            let wait = deadline.saturating_duration_since(now);
                            m.timer_deadline = Some(deadline);
                            m.timer_task = Some(cx.spawn_in(window, async move |weak, cx| {
                                cx.background_executor().timer(wait).await;
                                let _ = weak.update_in(cx, |m, window, _| {
                                    m.timer_deadline = None;
                                    m.timer_task = None;
                                    window.refresh();
                                });
                            }));
                        }
                    } else {
                        m.timer_task = None;
                        m.timer_deadline = None;
                    }

                    let measured_h = f32::from(m.bounds.size.height);
                    let h = if measured_h > 0.0 {
                        measured_h
                    } else {
                        handle_h
                    };
                    (snap, h, m.hover_part, m.interaction)
                })
            }
        };

        if max_scroll <= SCROLLABLE_EPSILON {
            return div().id(self.id).size_0();
        }

        if snapshot.is_animating {
            window.request_animation_frame();
        }

        let (track_top, track_height, lane_top, lane_height) = track_layout(bounds_h);
        let thumb = thumb_geometry(bounds_h, max_scroll, offset_y, lane_top, lane_height);
        let (thumb_w, thumb_right, thumb_radius) = thumb_visual_metrics(snapshot.expand);

        let p = palette(cx);
        let show_chrome = snapshot.chrome_opacity > 0.001;
        let show_thumb = snapshot.visibility > 0.001 && thumb.is_some();

        // Capture scrollbar bounds and, while dragging or holding an arrow, listen to global
        // mouse move/up events so dragging stays smooth even outside the 12-DIP strip.
        let model_bounds = model.clone();
        let model_global = model.clone();
        let handle_drag = self.handle.clone();
        let active_interaction = interaction.is_some();
        let bounds_and_drag = canvas(
            move |bounds, _, cx| {
                if model_bounds.read(cx).bounds != bounds {
                    model_bounds.update(cx, |m, _| m.bounds = bounds);
                }
            },
            move |bounds, _, window, _| {
                if !active_interaction {
                    return;
                }
                let model_move = model_global.clone();
                let handle_move = handle_drag.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let drag = model_move.read(cx).interaction;
                    if let Some(Interaction::Drag { grab_offset_y }) = drag {
                        let h = f32::from(bounds.size.height);
                        let (_, _, lane_top, lane_height) = track_layout(h);
                        let max_s = handle_move.max_offset().y.as_f32().max(0.0);
                        let cur_y = handle_move.offset().y.as_f32().clamp(-max_s, 0.0);
                        if let Some((_, thumb_h)) =
                            thumb_geometry(h, max_s, cur_y, lane_top, lane_height)
                        {
                            let local_y = f32::from(event.position.y - bounds.origin.y);
                            let desired_top = local_y - grab_offset_y;
                            let next_y = scroll_offset_for_thumb_top(
                                desired_top,
                                lane_top,
                                lane_height,
                                thumb_h,
                                max_s,
                            );
                            let mut offset = handle_move.offset();
                            offset.y = px(next_y);
                            handle_move.set_offset(offset);
                            model_move.update(cx, |m, _| m.last_offset = Some(next_y));
                            window.refresh();
                        }
                    }
                });

                let model_up = model_global.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                        return;
                    }
                    let now = cx.background_executor().now();
                    let reduced = cx.reduce_motion();
                    let inside = bounds.contains(&event.position);
                    model_up.update(cx, |m, _| {
                        if m.interaction.is_some() {
                            m.interaction = None;
                            m.repeat_task = None;
                            if !inside {
                                m.hover_part = None;
                            }
                            m.state.end_interaction(inside, now, reduced);
                        }
                    });
                    window.refresh();
                });
            },
        )
        .absolute()
        .inset_0();

        let model_hover = model.clone();
        let model_move_local = model.clone();
        let model_down = model.clone();
        let handle_down = self.handle.clone();

        let track_selector = self.selector.clone();
        let thumb_selector = self.selector.clone();

        let up_pressed = matches!(interaction, Some(Interaction::UpArrow));
        let down_pressed = matches!(interaction, Some(Interaction::DownArrow));
        let up_color = if up_pressed || hover_part == Some(HoverPart::UpArrow) {
            p.text_secondary
        } else {
            p.strong_fill
        };
        let down_color = if down_pressed || hover_part == Some(HoverPart::DownArrow) {
            p.text_secondary
        } else {
            p.strong_fill
        };
        let up_size = if up_pressed {
            ARROW_GLYPH_SIZE * ARROW_PRESSED_SCALE
        } else {
            ARROW_GLYPH_SIZE
        };
        let down_size = if down_pressed {
            ARROW_GLYPH_SIZE * ARROW_PRESSED_SCALE
        } else {
            ARROW_GLYPH_SIZE
        };

        div()
            .id(self.id)
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(TRACK_WIDTH))
            .occlude()
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            .on_hover(move |over, window, cx| {
                let now = cx.background_executor().now();
                let reduced = cx.reduce_motion();
                model_hover.update(cx, |m, _| {
                    if !*over {
                        m.hover_part = None;
                    }
                    m.state.set_hovered(*over, now, reduced);
                });
                window.refresh();
            })
            .on_mouse_move(move |event: &MouseMoveEvent, window, cx| {
                let m = model_move_local.read(cx);
                let h = f32::from(m.bounds.size.height);
                if h <= 0.0 || !m.state.is_hovered() {
                    return;
                }
                let local_y = f32::from(event.position.y - m.bounds.origin.y);
                let (t_top, t_h, _, _) = track_layout(h);
                let part = thumb
                    .map(|th| hit_part(local_y, t_top, t_h, th))
                    .unwrap_or(HoverPart::Track);
                if m.hover_part != Some(part) {
                    model_move_local.update(cx, |m, _| m.hover_part = Some(part));
                    window.refresh();
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let now = cx.background_executor().now();
                    let reduced = cx.reduce_motion();
                    let bounds = model_down.read(cx).bounds;
                    let h = f32::from(bounds.size.height);
                    let max_s = handle_down.max_offset().y.as_f32().max(0.0);
                    let cur_y = handle_down.offset().y.as_f32().clamp(-max_s, 0.0);
                    let (t_top, t_h, l_top, l_h) = track_layout(h);
                    let Some(th) = thumb_geometry(h, max_s, cur_y, l_top, l_h) else {
                        return;
                    };
                    let local_y = f32::from(event.position.y - bounds.origin.y);
                    let part = hit_part(local_y, t_top, t_h, th);
                    match part {
                        HoverPart::UpArrow | HoverPart::DownArrow => {
                            let step = if part == HoverPart::UpArrow {
                                ARROW_STEP
                            } else {
                                -ARROW_STEP
                            };
                            step_scroll(&handle_down, step);
                            let next_y = handle_down.offset().y.as_f32();
                            let kind = if part == HoverPart::UpArrow {
                                Interaction::UpArrow
                            } else {
                                Interaction::DownArrow
                            };
                            let repeat_handle = handle_down.clone();
                            model_down.update(cx, |m, cx| {
                                m.last_offset = Some(next_y);
                                m.interaction = Some(kind);
                                m.state.begin_interaction(now, reduced);
                                m.repeat_task = Some(cx.spawn_in(window, async move |weak, cx| {
                                    cx.background_executor().timer(ARROW_REPEAT_DELAY).await;
                                    loop {
                                        let keep = weak
                                            .update_in(cx, |m, window, _| {
                                                if m.interaction != Some(kind) {
                                                    return false;
                                                }
                                                step_scroll(&repeat_handle, step);
                                                m.last_offset =
                                                    Some(repeat_handle.offset().y.as_f32());
                                                window.refresh();
                                                true
                                            })
                                            .unwrap_or(false);
                                        if !keep {
                                            break;
                                        }
                                        cx.background_executor().timer(ARROW_REPEAT_INTERVAL).await;
                                    }
                                }));
                            });
                        }
                        HoverPart::Thumb => {
                            let grab_offset_y = local_y - th.0;
                            model_down.update(cx, |m, _| {
                                m.interaction = Some(Interaction::Drag { grab_offset_y });
                                m.repeat_task = None;
                                m.state.begin_interaction(now, reduced);
                            });
                        }
                        HoverPart::Track => {
                            let page = (h * 0.85).max(ARROW_STEP);
                            let delta = if local_y < th.0 { page } else { -page };
                            step_scroll(&handle_down, delta);
                            let next_y = handle_down.offset().y.as_f32();
                            model_down.update(cx, |m, _| {
                                m.last_offset = Some(next_y);
                                m.interaction = Some(Interaction::Track);
                                m.repeat_task = None;
                                m.state.begin_interaction(now, reduced);
                            });
                        }
                    }
                    window.refresh();
                },
            )
            .child(bounds_and_drag)
            .when(show_chrome && track_height > 0.0, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(track_top))
                        .h(px(track_height))
                        .rounded(px(TRACK_RADIUS))
                        .bg(p.fly.opacity(snapshot.chrome_opacity * 0.92))
                        .when(p.high_contrast, |this| {
                            this.border_1()
                                .border_color(p.ctrl_stroke.opacity(snapshot.chrome_opacity))
                        })
                        .when_some(track_selector, |this, s| {
                            this.debug_selector(move || s.format_with(".track"))
                        }),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(track_top))
                        .h(px(ARROW_BUTTON_HEIGHT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(snapshot.chrome_opacity)
                        .child(glyph(ARROW_UP, up_size).text_color(up_color)),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(px(track_top + track_height - ARROW_BUTTON_HEIGHT))
                        .h(px(ARROW_BUTTON_HEIGHT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(snapshot.chrome_opacity)
                        .child(glyph(ARROW_DOWN, down_size).text_color(down_color)),
                )
            })
            .when(show_thumb, |this| {
                this.when_some(thumb, |this, (thumb_top, thumb_h)| {
                    this.child(
                        div()
                            .absolute()
                            .right(px(thumb_right))
                            .top(px(thumb_top))
                            .w(px(thumb_w))
                            .h(px(thumb_h))
                            .rounded(px(thumb_radius))
                            .bg(p.strong_fill.opacity(snapshot.visibility))
                            .when_some(thumb_selector, |this, s| {
                                this.debug_selector(move || s.format_with(".thumb"))
                            }),
                    )
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panning_shows_on_scroll_rests_without_frames_and_hides_after_2s() {
        let t0 = Instant::now();
        let mut s = ScrollBarState::new();

        // Completely idle at rest before any scroll.
        let idle = s.sample(t0, false);
        assert_eq!(idle.visibility, 0.0);
        assert_eq!(idle.expand, 0.0);
        assert!(!idle.is_animating);
        assert_eq!(idle.next_deadline, None);

        // Scroll starts 83 ms fade-in as panning indicator (expand stays 0).
        s.on_scroll(t0, false);
        let at0 = s.sample(t0, false);
        assert!(at0.is_animating);
        assert_eq!(at0.expand, 0.0);

        // Once 83 ms fade-in completes, NO animation frames while waiting for 2 s hide timer!
        let at100 = s.sample(t0 + Duration::from_millis(100), false);
        assert_eq!(at100.visibility, 1.0);
        assert_eq!(at100.expand, 0.0);
        assert_eq!(at100.chrome_opacity, 0.0);
        assert!(!at100.is_animating, "zero frames during 2 s hold");
        assert_eq!(at100.next_deadline, Some(t0 + HIDE_DELAY));

        // Still visible at 1999 ms, zero frames.
        let at1999 = s.sample(t0 + Duration::from_millis(1999), false);
        assert_eq!(at1999.visibility, 1.0);
        assert!(!at1999.is_animating);

        // At 2040 ms (mid 83 ms fade-out): fading out and requesting frames.
        let at2040 = s.sample(t0 + Duration::from_millis(2040), false);
        assert!(at2040.visibility > 0.0 && at2040.visibility < 1.0);
        assert!(at2040.is_animating);

        // At 2083 ms: completely hidden and idle again (zero frames, no timers).
        let at2083 = s.sample(t0 + HIDE_DELAY + FADE_DURATION, false);
        assert_eq!(at2083.visibility, 0.0);
        assert!(!at2083.is_animating);
        assert_eq!(at2083.next_deadline, None);
    }

    #[test]
    fn hover_400ms_expand_167ms_leave_500ms_contract_167ms_hide_2s() {
        let t0 = Instant::now();
        let mut s = ScrollBarState::new();

        // Pointer enters: shows indicator, schedules 400 ms expand delay.
        s.set_hovered(true, t0, false);
        let at300 = s.sample(t0 + Duration::from_millis(300), false);
        assert_eq!(at300.visibility, 1.0);
        assert_eq!(at300.expand, 0.0, "not expanded before 400 ms");
        assert_eq!(at300.chrome_opacity, 0.0);
        assert!(!at300.is_animating, "zero frames while waiting on 400 ms");
        assert_eq!(at300.next_deadline, Some(t0 + EXPAND_DELAY));

        // At 450 ms (50 ms into 167 ms expand): expanding on fast-out-slow-in.
        let at450 = s.sample(t0 + Duration::from_millis(450), false);
        assert!(at450.expand > 0.0 && at450.expand < 1.0);
        assert!(at450.chrome_opacity > 0.0 && at450.chrome_opacity < 1.0);
        assert!(at450.is_animating);

        // At 567 ms (400 + 167): fully expanded, zero frames while hovered.
        let at567 = s.sample(t0 + EXPAND_DELAY + EXPAND_DURATION, false);
        assert_eq!(at567.expand, 1.0);
        assert_eq!(at567.chrome_opacity, 1.0);
        assert!(!at567.is_animating);
        assert_eq!(at567.next_deadline, None);

        // Pointer leaves at t1: stays expanded for 500 ms.
        let t1 = t0 + Duration::from_secs(1);
        s.set_hovered(false, t1, false);
        let at_leave_400 = s.sample(t1 + Duration::from_millis(400), false);
        assert_eq!(at_leave_400.expand, 1.0, "still expanded before 500 ms");
        assert!(!at_leave_400.is_animating);
        assert_eq!(at_leave_400.next_deadline, Some(t1 + CONTRACT_DELAY));

        // At 550 ms after leave: contracting.
        let at_leave_550 = s.sample(t1 + Duration::from_millis(550), false);
        assert!(at_leave_550.expand > 0.0 && at_leave_550.expand < 1.0);
        assert!(at_leave_550.is_animating);

        // At 667 ms after leave (500 + 167): back to 2 px panning pill, waiting for 2 s hide.
        let at_leave_667 = s.sample(t1 + CONTRACT_DELAY + EXPAND_DURATION, false);
        assert_eq!(at_leave_667.expand, 0.0);
        assert_eq!(at_leave_667.chrome_opacity, 0.0);
        assert_eq!(at_leave_667.visibility, 1.0);
        assert!(!at_leave_667.is_animating);
        assert_eq!(at_leave_667.next_deadline, Some(t1 + HIDE_DELAY));

        // At 2083 ms after leave: completely hidden and idle.
        let at_done = s.sample(t1 + HIDE_DELAY + FADE_DURATION, false);
        assert_eq!(at_done.visibility, 0.0);
        assert_eq!(at_done.expand, 0.0);
        assert!(!at_done.is_animating);
        assert_eq!(at_done.next_deadline, None);
    }

    #[test]
    fn reduce_motion_snaps_instantly_without_intermediate_frames() {
        let t0 = Instant::now();
        let mut s = ScrollBarState::new();

        s.on_scroll(t0, true);
        let snap = s.sample(t0, true);
        assert_eq!(snap.visibility, 1.0);
        assert!(!snap.is_animating);

        // Hides instantaneously at 2 s with zero fade frames.
        let hidden = s.sample(t0 + HIDE_DELAY, true);
        assert_eq!(hidden.visibility, 0.0);
        assert!(!hidden.is_animating);

        // Hover expands instantaneously at 400 ms and contracts instantaneously at 500 ms.
        let t1 = t0 + Duration::from_secs(3);
        s.set_hovered(true, t1, true);
        let exp = s.sample(t1 + EXPAND_DELAY, true);
        assert_eq!(exp.expand, 1.0);
        assert_eq!(exp.chrome_opacity, 1.0);
        assert!(!exp.is_animating);

        let t2 = t1 + Duration::from_secs(1);
        s.set_hovered(false, t2, true);
        let contracted = s.sample(t2 + CONTRACT_DELAY, true);
        assert_eq!(contracted.expand, 0.0);
        assert_eq!(contracted.chrome_opacity, 0.0);
        assert!(!contracted.is_animating);
    }

    #[test]
    fn thumb_geometry_and_drag_math_round_trip_and_clamp() {
        // Non-scrollable content returns None.
        assert_eq!(thumb_geometry(500.0, 0.0, 0.0, 14.0, 472.0), None);
        assert_eq!(thumb_geometry(500.0, 0.4, 0.0, 14.0, 472.0), None);

        // Min height enforced on very long content.
        let (top0, h_min) = thumb_geometry(400.0, 20_000.0, 0.0, 14.0, 372.0)
            .unwrap_or_else(|| panic!("scrollable"));
        assert_eq!(top0, 14.0);
        assert_eq!(h_min, MIN_THUMB_HEIGHT);

        // Normal scroll: top, middle, bottom, and inverse drag math round-trip.
        let viewport = 500.0;
        let max_scroll = 1000.0;
        let lane_top = 14.0;
        let lane_height = 472.0;

        let (t_top, th) = thumb_geometry(viewport, max_scroll, 0.0, lane_top, lane_height)
            .unwrap_or_else(|| panic!("top"));
        assert!((t_top - lane_top).abs() < 1e-4);

        let (t_mid, th_mid) = thumb_geometry(viewport, max_scroll, -500.0, lane_top, lane_height)
            .unwrap_or_else(|| panic!("mid"));
        assert_eq!(th, th_mid);
        let back_mid = scroll_offset_for_thumb_top(t_mid, lane_top, lane_height, th, max_scroll);
        assert!((back_mid - (-500.0)).abs() < 1e-3, "round-trip: {back_mid}");

        let (t_bot, _) = thumb_geometry(viewport, max_scroll, -max_scroll, lane_top, lane_height)
            .unwrap_or_else(|| panic!("bottom"));
        assert!((t_bot + th - (lane_top + lane_height)).abs() < 1e-4);

        // Dragging past either end clamps cleanly to [0.0, -max_scroll].
        assert_eq!(
            scroll_offset_for_thumb_top(-100.0, lane_top, lane_height, th, max_scroll),
            0.0
        );
        assert_eq!(
            scroll_offset_for_thumb_top(9999.0, lane_top, lane_height, th, max_scroll),
            -max_scroll
        );
    }

    #[test]
    fn thumb_visual_metrics_match_panning_and_expanded_specs() {
        // Panning: 2 px wide, 2 px right inset, 1 px radius.
        assert_eq!(thumb_visual_metrics(0.0), (2.0, 2.0, 1.0));
        // Expanded: 6 px wide centered in 12 px track (3 px right inset), 3 px radius.
        assert_eq!(thumb_visual_metrics(1.0), (6.0, 3.0, 3.0));
    }

    #[gpui::test]
    fn scrollbar_drag_arrow_and_track_clicks_move_scroll_handle(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, Modifiers, Render, VisualTestContext, prelude::*, size};

        struct ScrollHost {
            handle: ScrollHandle,
        }

        impl Render for ScrollHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .relative()
                    .w(px(300.0))
                    .h(px(200.0))
                    .child(
                        div()
                            .id("scroll-host-body")
                            .size_full()
                            .track_scroll(&self.handle)
                            .overflow_y_scroll()
                            .child(div().w_full().h(px(1200.0))),
                    )
                    .child(ScrollBar::vertical("host-sb", &self.handle).test_selector("host-sb"))
            }
        }

        fn draw(cx: &mut VisualTestContext) {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }

        cx.update(|cx| cx.set_reduce_motion(false));
        let (host, cx) = cx.add_window_view(|_, _| ScrollHost {
            handle: ScrollHandle::new(),
        });
        let host_entity = Some(host);
        cx.simulate_resize(size(px(300.0), px(200.0)));
        draw(cx);
        draw(cx);

        let bar = cx.debug_bounds("host-sb").unwrap_or_else(|| panic!("bar"));
        assert_eq!(f32::from(bar.size.width), TRACK_WIDTH);

        // Hover and expand.
        cx.simulate_mouse_move(bar.center(), None, Modifiers::default());
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(600));
        draw(cx);
        let thumb = cx
            .debug_bounds("host-sb.thumb")
            .unwrap_or_else(|| panic!("thumb"));
        assert_eq!(f32::from(thumb.size.width), EXPANDED_THUMB_WIDTH);

        // Click bottom arrow: scrolls down by ARROW_STEP.
        let down_pt = gpui::point(bar.center().x, bar.bottom() - px(6.0));
        cx.simulate_click(down_pt, Modifiers::default());
        draw(cx);
        let y_after_down = cx.read(|cx| {
            host_entity
                .as_ref()
                .map(|h| h.read(cx).handle.offset().y.as_f32())
                .unwrap_or(0.0)
        });
        assert!(
            (y_after_down - (-ARROW_STEP)).abs() < 1.0,
            "down arrow scrolled by ARROW_STEP: {y_after_down}"
        );

        // Click top arrow: scrolls back to top (0.0).
        let up_pt = gpui::point(bar.center().x, bar.top() + px(6.0));
        cx.simulate_click(up_pt, Modifiers::default());
        draw(cx);
        let y_after_up = cx.read(|cx| {
            host_entity
                .as_ref()
                .map(|h| h.read(cx).handle.offset().y.as_f32())
                .unwrap_or(-1.0)
        });
        assert!(
            y_after_up.abs() < 1.0,
            "up arrow returned to top: {y_after_up}"
        );

        // Drag the thumb downward, moving pointer horizontally outside the bar to verify global drag.
        let thumb = cx
            .debug_bounds("host-sb.thumb")
            .unwrap_or_else(|| panic!("thumb before drag"));
        cx.simulate_mouse_down(thumb.center(), MouseButton::Left, Modifiers::default());
        draw(cx);
        cx.simulate_mouse_move(
            gpui::point(bar.left() - px(80.0), thumb.center().y + px(60.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        draw(cx);
        cx.simulate_mouse_up(
            gpui::point(bar.left() - px(80.0), thumb.center().y + px(60.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        draw(cx);
        let y_after_drag = cx.read(|cx| {
            host_entity
                .as_ref()
                .map(|h| h.read(cx).handle.offset().y.as_f32())
                .unwrap_or(0.0)
        });
        assert!(
            y_after_drag < -200.0,
            "thumb drag scrolled significantly: {y_after_drag}"
        );

        // Wait 3 s after leaving: completely idle with zero animation frames.
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.update(|window, cx| {
            let _ = window.simulate_next_frame(cx);
        });
        draw(cx);
        assert_eq!(
            cx.update(|window, cx| window.simulate_next_frame(cx)),
            0,
            "zero frames at rest after drag"
        );
    }
}
