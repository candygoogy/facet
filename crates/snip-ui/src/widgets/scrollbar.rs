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
use crate::widgets::motion::{Channel, Easing, FAST, HOVER_FADE, decelerate};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Bounds, Context, DispatchPhase, ElementId, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels,
    RenderOnce, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, canvas, div, px,
};

/// Full width of the expanded scrollbar track and hit target (`ScrollBarSize`).
pub(crate) const TRACK_WIDTH: f32 = 12.0;
/// Corner radius of the expanded track (`ScrollBarCornerRadius * 2`).
pub(crate) const TRACK_RADIUS: f32 = 6.0;
/// Width of the panning indicator pill (scrolling without hover).
pub(crate) const PANNING_WIDTH: f32 = 2.0;
/// Right inset of the panning indicator from the viewport's right edge.
pub(crate) const PANNING_RIGHT_INSET: f32 = 2.0;
/// Visual width of the expanded thumb pill.
pub(crate) const EXPANDED_THUMB_WIDTH: f32 = 6.0;
/// Corner radius of the expanded thumb (`ScrollBarCornerRadius`).
pub(crate) const THUMB_RADIUS: f32 = 3.0;
/// Minimum thumb height (`VerticalPanningThumb.MinHeight`).
pub(crate) const MIN_THUMB_HEIGHT: f32 = 32.0;
/// Height of each top/bottom arrow repeat button (`ScrollBarSize`).
pub(crate) const ARROW_BUTTON_HEIGHT: f32 = 12.0;
/// Font size of the top/bottom arrow glyphs (`ScrollBarButtonArrowIconFontSize`).
pub(crate) const ARROW_GLYPH_SIZE: f32 = 8.0;
/// Scale applied to an arrow glyph while pressed (`ScrollBarButtonArrowScalePressed`).
pub(crate) const ARROW_PRESSED_SCALE: f32 = 0.875;
/// Scroll step per arrow button click, in logical pixels.
pub(crate) const ARROW_STEP: f32 = 48.0;

/// Hover delay before expanding (`ScrollBarExpandBeginTime`).
pub(crate) const EXPAND_DELAY: Duration = Duration::from_millis(400);
/// Duration of thumb expand/contract (`ScrollBarExpandDuration` / `ScrollBarContractDuration`).
pub(crate) const EXPAND_DURATION: Duration = FAST;
/// Delay after pointer leaves before contracting (`ScrollBarContractBeginTime`).
pub(crate) const CONTRACT_DELAY: Duration = Duration::from_millis(500);
/// Delay after scrolling stops (or pointer leaves) before hiding (`ScrollBarContractDelay`).
pub(crate) const HIDE_DELAY: Duration = Duration::from_millis(2_000);
/// Opacity fade duration (`ScrollBarOpacityChangeDuration`).
pub(crate) const FADE_DURATION: Duration = HOVER_FADE;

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

pub(super) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Computes the thumb's `(top, height)` inside the vertical lane `[lane_top, lane_top + lane_height]`.
///
/// Returns `None` when the content does not overflow (`max_scroll <= 0.5`) or the viewport / lane
/// has zero height.
pub(crate) fn thumb_geometry(
    viewport_height: f32,
    max_scroll: f32,
    scroll_offset_y: f32,
    lane_top: f32,
    lane_height: f32,
) -> Option<(f32, f32)> {
    if max_scroll <= SCROLLABLE_EPSILON || viewport_height <= 0.0 || lane_height <= 0.0 {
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
pub(crate) fn scroll_offset_for_thumb_top(
    thumb_top: f32,
    lane_top: f32,
    lane_height: f32,
    thumb_height: f32,
    max_scroll: f32,
) -> f32 {
    if max_scroll <= SCROLLABLE_EPSILON {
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
pub(crate) fn thumb_visual_metrics(expand: f32) -> (f32, f32, f32) {
    let e = expand.clamp(0.0, 1.0);
    let width = lerp(PANNING_WIDTH, EXPANDED_THUMB_WIDTH, e);
    let expanded_right = (TRACK_WIDTH - EXPANDED_THUMB_WIDTH) * 0.5;
    let right_inset = lerp(PANNING_RIGHT_INSET, expanded_right, e);
    let radius = lerp(PANNING_WIDTH * 0.5, THUMB_RADIUS, e);
    (width, right_inset, radius)
}

impl Channel {
    fn animate_to(
        &mut self,
        target: f32,
        full_duration: Duration,
        curve: Easing,
        at: Instant,
        reduce_motion: bool,
    ) {
        let distance = (target - self.value(at)).abs();
        if reduce_motion {
            *self = Channel::at_rest(target);
        } else if (self.target() - target).abs() >= 1e-4 {
            if distance < 1e-4 || full_duration.is_zero() {
                *self = Channel::at_rest(target);
            } else {
                self.go(
                    target,
                    Duration::from_secs_f32(full_duration.as_secs_f32() * distance.min(1.0)),
                    curve,
                    at,
                );
            }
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
    visibility: Channel,
    expand: Channel,
    chrome_opacity: Channel,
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
            visibility: Channel::at_rest(0.0),
            expand: Channel::at_rest(0.0),
            chrome_opacity: Channel::at_rest(0.0),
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
    pub(crate) fn is_hovered(&self) -> bool {
        self.hovered
    }

    /// Whether a thumb drag or arrow/track press is currently active.
    pub(crate) fn is_interacting(&self) -> bool {
        self.interacting
    }

    fn fade(&mut self, to: f32, now: Instant, reduce_motion: bool) {
        self.visibility
            .animate_to(to, FADE_DURATION, Easing::Linear, now, reduce_motion);
    }

    fn expand_to(&mut self, to: f32, now: Instant, reduce_motion: bool) {
        self.expand
            .animate_to(to, EXPAND_DURATION, decelerate(), now, reduce_motion);
        self.chrome_opacity
            .animate_to(to, FADE_DURATION, Easing::Linear, now, reduce_motion);
    }

    /// Records scroll activity (wheel, touchpad, programmatic scroll while on the same page).
    pub(crate) fn on_scroll(&mut self, now: Instant, reduce_motion: bool) {
        self.advance(now, reduce_motion);
        self.fade(1.0, now, reduce_motion);
        if !self.hovered && !self.interacting {
            self.hide_at = Some(now + HIDE_DELAY);
        }
    }

    /// Updates pointer hover over the 12-DIP scrollbar hit zone.
    pub(crate) fn set_hovered(&mut self, over: bool, now: Instant, reduce_motion: bool) {
        self.advance(now, reduce_motion);
        if self.hovered == over {
            return;
        }
        self.hovered = over;
        if over {
            self.fade(1.0, now, reduce_motion);
            self.hide_at = None;
            self.contract_at = None;
            if self.expand.value(now) > 0.001 {
                self.expand_at = None;
                self.expand_to(1.0, now, reduce_motion);
            } else {
                self.expand_at = Some(now + EXPAND_DELAY);
            }
        } else {
            self.expand_at = None;
            if !self.interacting {
                self.hide_at = Some(now + HIDE_DELAY);
                if self.expand.value(now) > 0.001 || self.expand.target() > 0.5 {
                    self.contract_at = Some(now + CONTRACT_DELAY);
                }
            }
        }
    }

    /// Begins a pointer interaction (thumb drag or arrow/track press), expanding immediately.
    pub(crate) fn begin_interaction(&mut self, now: Instant, reduce_motion: bool) {
        self.advance(now, reduce_motion);
        self.interacting = true;
        self.hide_at = None;
        self.contract_at = None;
        self.expand_at = None;
        self.fade(1.0, now, reduce_motion);
        self.expand_to(1.0, now, reduce_motion);
    }

    /// Ends an active pointer interaction.
    pub(crate) fn end_interaction(
        &mut self,
        still_hovered: bool,
        now: Instant,
        reduce_motion: bool,
    ) {
        self.advance(now, reduce_motion);
        self.interacting = false;
        self.hovered = still_hovered;
        if !still_hovered {
            self.expand_at = None;
            if self.expand.value(now) > 0.001 || self.expand.target() > 0.5 {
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
                        self.expand_to(1.0, at, reduce_motion);
                    }
                }
                1 => {
                    self.contract_at = None;
                    if !self.hovered && !self.interacting {
                        self.expand_to(0.0, at, reduce_motion);
                    }
                }
                _ => {
                    self.hide_at = None;
                    if !self.hovered && !self.interacting {
                        self.fade(0.0, at, reduce_motion);
                    }
                }
            }
        }
        for channel in [
            &mut self.visibility,
            &mut self.expand,
            &mut self.chrome_opacity,
        ] {
            if reduce_motion || !channel.running(now) {
                channel.settle();
            }
        }
    }

    /// Evaluates the current frame's visual values, whether animation frames are needed, and
    /// the next timer deadline (if any).
    pub(crate) fn sample(&mut self, now: Instant, reduce_motion: bool) -> ScrollBarSnapshot {
        self.advance(now, reduce_motion);
        let visibility = self.visibility.value(now);
        let expand = self.expand.value(now);
        let chrome_opacity = self.chrome_opacity.value(now);
        let is_animating = self.visibility.running(now)
            || self.expand.running(now)
            || self.chrome_opacity.running(now);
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
        if !self.visibility.resting() || !self.expand.resting() || !self.chrome_opacity.resting() {
            return None;
        }
        let next_deadline = [self.expand_at, self.contract_at, self.hide_at]
            .into_iter()
            .flatten()
            .min();
        Some(ScrollBarSnapshot {
            visibility: self.visibility.target(),
            expand: self.expand.target(),
            chrome_opacity: self.chrome_opacity.target(),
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
    _activation: Subscription,
}

impl ScrollBarModel {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _activation = cx.observe_window_activation(window, |m, window, cx| {
            if !window.is_window_active() {
                let now = cx.background_executor().now();
                let reduced = cx.reduce_motion();
                if m.finish_interaction(false, now, reduced) {
                    window.refresh();
                }
            }
        });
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
            _activation,
        }
    }

    fn finish_interaction(&mut self, inside: bool, now: Instant, reduced: bool) -> bool {
        if self.interaction.is_none() {
            return false;
        }
        self.interaction = None;
        self.repeat_task = None;
        if !inside {
            self.hover_part = None;
        }
        self.state.end_interaction(inside, now, reduced);
        true
    }

    fn release(model: &gpui::Entity<Self>, inside: bool, window: &mut Window, cx: &mut App) {
        let (now, reduced) = (cx.background_executor().now(), cx.reduce_motion());
        if model.update(cx, |m, _| m.finish_interaction(inside, now, reduced)) {
            window.refresh();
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
    pub(crate) fn vertical(id: impl Into<ElementId>, handle: &ScrollHandle) -> Self {
        Self {
            id: id.into(),
            handle: handle.clone(),
            reset_key: 0,
            selector: None,
        }
    }

    /// Resets visibility cleanly whenever `key` changes (e.g. switching settings pages so the
    /// scrollbar does not flash when a new page starts at offset 0).
    pub(crate) fn reset_key(mut self, key: usize) -> Self {
        self.reset_key = key;
        self
    }

    /// Found by tests under `selector` (and `<selector>.thumb`, `<selector>.track`).
    pub(crate) fn test_selector(mut self, selector: impl Into<SharedString>) -> Self {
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
            ScrollBarModel::new,
        );

        let max_scroll = self.handle.max_offset().y.as_f32().max(0.0);
        let offset_y = self.handle.offset().y.as_f32().clamp(-max_scroll, 0.0);
        if max_scroll <= SCROLLABLE_EPSILON {
            let m = model.read(cx);
            let needs_reset = m.epoch != self.reset_key
                || m.state.is_hovered()
                || m.state.is_interacting()
                || m.timer_task.is_some()
                || m.repeat_task.is_some();
            if needs_reset || m.last_offset != Some(offset_y) {
                model.update(cx, |m, _| {
                    if needs_reset {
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
                        Some((
                            snap,
                            f32::from(m.bounds.size.height),
                            m.hover_part,
                            m.interaction,
                        ))
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        };

        let (snapshot, measured_h, hover_part, interaction) = match fast {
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

                    (
                        snap,
                        f32::from(m.bounds.size.height),
                        m.hover_part,
                        m.interaction,
                    )
                })
            }
        };
        let bounds_h = if measured_h > 0.0 {
            measured_h
        } else {
            handle_h
        };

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
            move |bounds, window, cx| {
                let prev = model_bounds.read(cx).bounds;
                if prev != bounds {
                    model_bounds.update(cx, |m, _| m.bounds = bounds);
                    if prev.size.height != bounds.size.height {
                        window.request_animation_frame();
                    }
                }
            },
            move |bounds, _, window, _| {
                // Always: a quick release can come before the press is drawn.
                let model_up = model_global.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                        return;
                    }
                    ScrollBarModel::release(
                        &model_up,
                        bounds.contains(&event.position),
                        window,
                        cx,
                    );
                });
                if !active_interaction {
                    return;
                }
                let model_move = model_global.clone();
                let handle_move = handle_drag.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    if event.pressed_button != Some(MouseButton::Left) {
                        ScrollBarModel::release(
                            &model_move,
                            bounds.contains(&event.position),
                            window,
                            cx,
                        );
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

        let arrow = |code, top, part, pressed: bool| {
            let color = if pressed || hover_part == Some(part) {
                p.text_secondary
            } else {
                p.strong_fill
            };
            let size = if pressed {
                ARROW_GLYPH_SIZE * ARROW_PRESSED_SCALE
            } else {
                ARROW_GLYPH_SIZE
            };
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(top))
                .h(px(ARROW_BUTTON_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .opacity(snapshot.chrome_opacity)
                .child(glyph(code, size).text_color(color))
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
                .child(arrow(
                    ARROW_UP,
                    track_top,
                    HoverPart::UpArrow,
                    matches!(interaction, Some(Interaction::UpArrow)),
                ))
                .child(arrow(
                    ARROW_DOWN,
                    track_top + track_height - ARROW_BUTTON_HEIGHT,
                    HoverPart::DownArrow,
                    matches!(interaction, Some(Interaction::DownArrow)),
                ))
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
    use crate::widgets::draw;
    use gpui::{Context, Modifiers, Render, size};

    struct ScrollHost {
        handle: ScrollHandle,
    }

    impl Render for ScrollHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .w(px(300.0))
                .h_full()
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

    #[gpui::test]
    fn scrollbar_drag_arrow_and_track_clicks_move_scroll_handle(cx: &mut gpui::TestAppContext) {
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

    #[gpui::test]
    fn scrollbar_releases_interaction_on_deactivation_and_buttonless_move(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx) = cx.add_window_view(|_, _| ScrollHost {
            handle: ScrollHandle::new(),
        });
        let y = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| host.read(cx).handle.offset().y.as_f32())
        };
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(size(px(300.0), px(200.0)));
        draw(cx);
        draw(cx);

        let bar = cx.debug_bounds("host-sb").expect("bar");
        cx.simulate_mouse_move(bar.center(), None, Modifiers::default());
        draw(cx);
        // Hold down-arrow, deactivate without MouseUp: 50 ms repeat must stop.
        let down_pt = gpui::point(bar.center().x, bar.bottom() - px(6.0));
        cx.simulate_mouse_down(down_pt, MouseButton::Left, Modifiers::default());
        draw(cx);
        let after_click = y(cx);
        assert!(after_click < 0.0, "initial arrow step ran");
        cx.deactivate_window();
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        draw(cx);
        assert_eq!(y(cx), after_click, "arrow repeat must stop on deactivation");

        // A click whose release comes before the press was drawn.
        cx.update(|window, _| window.activate_window());
        cx.update(|window, cx| {
            let (position, button) = (down_pt, MouseButton::Left);
            let down = MouseDownEvent {
                position,
                button,
                click_count: 1,
                ..Default::default()
            };
            let up = MouseUpEvent {
                position,
                button,
                click_count: 1,
                ..Default::default()
            };
            window.dispatch_event(gpui::PlatformInput::MouseDown(down), cx);
            window.dispatch_event(gpui::PlatformInput::MouseUp(up), cx);
        });
        let after_click = y(cx);
        cx.executor().advance_clock(Duration::from_millis(650));
        draw(cx);
        assert_eq!(y(cx), after_click, "arrow repeat must stop on release");

        // Hold thumb, then either deactivate or stay active before moving without a button.
        cx.update(|window, _| window.activate_window());
        draw(cx);
        for deactivate in [true, false] {
            let thumb = cx.debug_bounds("host-sb.thumb").expect("thumb");
            cx.simulate_mouse_down(thumb.center(), MouseButton::Left, Modifiers::default());
            draw(cx);
            if deactivate {
                cx.deactivate_window();
                cx.update(|window, _| window.activate_window());
                draw(cx);
            }
            let before = y(cx);
            cx.simulate_mouse_move(
                gpui::point(bar.center().x, thumb.center().y + px(80.0)),
                None,
                Modifiers::default(),
            );
            draw(cx);
            assert_eq!(
                y(cx),
                before,
                "deactivate={deactivate}: buttonless move dragged thumb"
            );
        }
    }

    #[gpui::test]
    fn scrollbar_updates_track_and_thumb_after_one_step_vertical_resize(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx) = cx.add_window_view(|_, _| ScrollHost {
            handle: ScrollHandle::new(),
        });
        cx.simulate_resize(size(px(300.0), px(200.0)));
        draw(cx);
        draw(cx);
        host.update(cx, |h, cx| {
            h.handle.set_offset(gpui::point(px(0.0), px(-40.0)));
            cx.notify();
        });
        draw(cx);
        while cx.update(|window, cx| window.simulate_next_frame(cx)) > 0 {
            draw(cx);
        }

        // Resize vertically in one step and process only frames the app itself schedules.
        cx.simulate_resize(size(px(300.0), px(400.0)));
        while cx.update(|window, cx| window.simulate_next_frame(cx)) > 0 {
            draw(cx);
        }
        let (_, _, lane_top, lane_h) = track_layout(400.0);
        let (_, expected) = thumb_geometry(400.0, 800.0, -40.0, lane_top, lane_h).expect("thumb");
        let thumb_h = f32::from(cx.debug_bounds("host-sb.thumb").expect("thumb").size.height);
        assert!(
            (thumb_h - expected).abs() < 1.0,
            "thumb {thumb_h} != {expected}"
        );
        assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
    }
}
