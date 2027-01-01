//! Fullscreen game recording HUD: a Fluent mini-bar anchored to the top-right corner of
//! the recorded monitor that announces recording start with the stop shortcut keycaps,
//! settles either into a quiet 32 × 32 DIP corner tile (`keep_dot = true`, 0 Hz static) or
//! hides completely (`keep_dot = false`, Toast-only mode), and expands into a Fluent outcome
//! toast when recording stops.
//!
//! Layout, motion and state transitions are pure; [`paint_game_hud`] and
//! [`paint_game_hud_with`] paint directly onto a premultiplied DirectComposition `Layer`
//! (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`) without Desktop Acrylic, using Facet's Fluent
//! dark/light surface fills, WinUI 3 top-edge elevation highlight rim, 1 px hairline edge,
//! soft drop shadow, `record_bar` dot/pause tokens, `paint_keycap` flat keycaps with lip,
//! and `Toast` InfoBar status icons.

use std::time::{Duration, Instant};

use snip_geometry::design::{keycap, motion as table};
use snip_geometry::{PointF, Rect, RectF, Size, dip_to_px};

use super::motion::landed_left;
use super::paint::{
    BAR_RADIUS_DIP, SHADOW_REACH_DIP, fade, glyph, keycap_style, keycap_width, paint_keycap,
    shadow_layers, theme,
};
use super::toast::{
    HEIGHT_DIP as TOAST_HEIGHT_DIP, TOAST_ENTER_FADE, TOAST_ENTER_MOTION, TOAST_ENTER_MOVE,
    TOAST_LEAVE, ToastKind,
};
use crate::easing::{decelerate, glide};
use crate::painter::{Backdrop, ICON_FONT, Painter, TextAlign, TextStyle, UI_FONT, measure_width};

/// Distance from the recorded monitor's top and right edges, in DIPs (matches `Toast`).
pub const GAME_HUD_INSET_DIP: f32 = 16.0;
/// Height of the expanded Start and Outcome pills, in DIPs (exact `Toast` height).
pub const GAME_HUD_PILL_HEIGHT_DIP: f32 = TOAST_HEIGHT_DIP;
/// Side length of the collapsed corner indicator tile, in DIPs (32 × 32 DIP, keeping
/// exact `OverlayCornerRadius = 8 DIP` throughout every state without pinched corners).
pub const GAME_HUD_BADGE_DIP: f32 = 32.0;
/// Resting opacity of the collapsed corner indicator tile while recording (`Live`).
pub const GAME_HUD_LIVE_OPACITY: f32 = 0.90;

/// Start pill label.
const START_LABEL: &str = "Recording";

/// Gentle entrance drop-in travel from above, in DIPs, aimed the table's landing past its
/// place and stopping there, as every message that slides in ([`landed_left`]).
const ENTER_TRAVEL_DIP: f32 = 10.0;

/// Horizontal optical rhythm of expanded `40 DIP` pills (Fluent Mini-Bar).
const PAD_LEFT_DIP: f32 = 12.0;
const ICON_DIP: f32 = 16.0;
const GAP_DIP: f32 = 10.0;
const PAD_RIGHT_DIP: f32 = 14.0;
/// Space between `"Recording"` and the first shortcut keycap, and trailing padding after caps.
const CAPS_GAP_DIP: f32 = 10.0;
const PAD_RIGHT_CAPS_DIP: f32 = 12.0;
/// Distance from an expanded pill's left edge to the centre of its dot / status icon.
const EXPANDED_ICON_CENTER_DIP: f32 = PAD_LEFT_DIP + ICON_DIP / 2.0;
/// Body text size, in DIPs (matches `Toast`).
const TEXT_SIZE_DIP: f32 = 14.0;
/// Optical vertical lift for DirectWrite Body text, in DIPs (matches `record_bar.rs` / `paint.rs`).
const TEXT_RAISE_DIP: f32 = 1.0;

/// Recording dot and pause mark geometry, matching `record_bar.rs`.
const DOT_DIP: f32 = 8.0;
const HALO_DIP: f32 = 3.0;
const HALO_ALPHA: f32 = 0.22;
const PAUSED_MARK: char = '\u{F8AE}';
const PAUSED_MARK_DIP: f32 = 12.0;

/// InfoBar status icon glyphs, matching `toast.rs`.
const STATUS_CIRCLE: &str = "\u{F136}";
const STATUS_CHECK: &str = "\u{F13E}";
const STATUS_INFO: &str = "\u{F13F}";
const STATUS_EXCLAMATION: &str = "\u{F13C}";

/// Rich translucent Fluent surface fills without DWM blur (`[b, g, r, a]`, straight alpha).
const SURFACE_DARK: [u8; 4] = [0x2c, 0x2c, 0x2c, 0xeb];
const SURFACE_LIGHT: [u8; 4] = [0xfc, 0xfc, 0xfc, 0xf0];
/// WinUI 3 `ControlElevationBorderBrush` top-edge highlight rim (`[b, g, r, a]`, inset inside
/// the outer 1 px stroke so the surface catches light like native Windows 11 Flyouts).
const TOP_RIM_DARK: [u8; 4] = [0xff, 0xff, 0xff, 0x24];
const TOP_RIM_LIGHT: [u8; 4] = [0xff, 0xff, 0xff, 0xd8];

/// Text and InfoBar status colours matching `toast.rs` (`[b, g, r, a]`).
struct StatusPalette {
    text: [u8; 4],
    success: [u8; 4],
    note: [u8; 4],
    caution: [u8; 4],
    on_status: [u8; 4],
}

const STATUS_DARK: StatusPalette = StatusPalette {
    text: [0xff, 0xff, 0xff, 0xff],
    success: [0x5f, 0xcb, 0x6c, 0xff],
    note: [0xff, 0xcd, 0x60, 0xff],
    caution: [0x00, 0xe1, 0xfc, 0xff],
    on_status: [0x00, 0x00, 0x00, 0xff],
};

const STATUS_LIGHT: StatusPalette = StatusPalette {
    text: [0x00, 0x00, 0x00, 0xe4],
    success: [0x0f, 0x7b, 0x0f, 0xff],
    note: [0xb8, 0x5f, 0x00, 0xff],
    caution: [0x00, 0x5d, 0x9d, 0xff],
    on_status: [0xff, 0xff, 0xff, 0xff],
};

/// Shared motion durations from `snip_geometry::design::motion` and `toast.rs`.
const ENTER_DURATION: Duration = if TOAST_ENTER_MOVE.as_nanos() > TOAST_ENTER_FADE.as_nanos() {
    TOAST_ENTER_MOVE
} else {
    TOAST_ENTER_FADE
};
const START_HOLD: Duration = ToastKind::Done.hold();
const COLLAPSE_DURATION: Duration = Duration::from_millis(table::NORMAL_MS);
const MORPH_DURATION: Duration = Duration::from_millis(table::NORMAL_MS);
const FASTER_DURATION: Duration = Duration::from_millis(table::FASTER_MS);
const LEAVE_DURATION: Duration = TOAST_LEAVE;

/// Outcome text fade-in window (`t` in `0.35..=0.90`) during a morph into an outcome pill.
const OUTCOME_TEXT_IN_START: f32 = 0.35;
const OUTCOME_TEXT_IN_END: f32 = 0.90;

/// Visible outcomes measured up front so the `Layer` window never resizes.
const VISIBLE_OUTCOMES: [GameHudOutcome; 5] = [
    GameHudOutcome::Saved,
    GameHudOutcome::Copied,
    GameHudOutcome::SavedAndCopied,
    GameHudOutcome::TooShort,
    GameHudOutcome::Stopped,
];

/// Outcome shown when a fullscreen game recording ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GameHudOutcome {
    /// The recording was saved to disk (`ToastKind::Done`, `"Recording saved"`).
    Saved,
    /// The recording was copied to the clipboard (`ToastKind::Done`, `"Recording copied"`).
    Copied,
    /// The recording was saved to disk and copied to the clipboard (`ToastKind::Done`,
    /// `"Recording saved and copied"`).
    SavedAndCopied,
    /// The recording was too short (`ToastKind::Note`, `"The recording was too short to save"`).
    TooShort,
    /// The recording stopped with a problem (`ToastKind::Problem`, `"Recording stopped"`).
    Stopped,
    /// The recording was discarded; fades straight out with no outcome message.
    Discarded,
}

impl GameHudOutcome {
    /// The `ToastKind` (status icon and hold duration), or `None` for [`GameHudOutcome::Discarded`].
    pub const fn kind(self) -> Option<ToastKind> {
        match self {
            GameHudOutcome::Saved | GameHudOutcome::Copied | GameHudOutcome::SavedAndCopied => {
                Some(ToastKind::Done)
            }
            GameHudOutcome::TooShort => Some(ToastKind::Note),
            GameHudOutcome::Stopped => Some(ToastKind::Problem),
            GameHudOutcome::Discarded => None,
        }
    }

    /// The outcome line, or `None` for [`GameHudOutcome::Discarded`].
    pub const fn text(self) -> Option<&'static str> {
        match self {
            GameHudOutcome::Saved => Some("Recording saved"),
            GameHudOutcome::Copied => Some("Recording copied"),
            GameHudOutcome::SavedAndCopied => Some("Recording saved and copied"),
            GameHudOutcome::TooShort => Some("The recording was too short to save"),
            GameHudOutcome::Stopped => Some("Recording stopped"),
            GameHudOutcome::Discarded => None,
        }
    }

    /// How long the outcome pill holds fully visible before fading out.
    pub const fn hold(self) -> Duration {
        match self.kind() {
            Some(kind) => kind.hold(),
            None => Duration::ZERO,
        }
    }

    /// Index into [`GameHudMetrics::outcome_widths`], if visible.
    const fn slot(self) -> Option<usize> {
        match self {
            GameHudOutcome::Saved => Some(0),
            GameHudOutcome::Copied => Some(1),
            GameHudOutcome::SavedAndCopied => Some(2),
            GameHudOutcome::TooShort => Some(3),
            GameHudOutcome::Stopped => Some(4),
            GameHudOutcome::Discarded => None,
        }
    }
}

/// Logical phase of [`GameHudClock`] at a given instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GameHudPhase {
    /// Not yet started.
    Idle,
    /// Dropping in and fading in the Start pill (`250 ms` move, `167 ms` fade).
    Enter,
    /// Holding the Start pill statically (`1500 ms`, 0 Hz).
    StartHold,
    /// Morphing the Start pill into the `32 × 32 DIP` corner tile (`250 ms`).
    Collapse,
    /// Fading out the Start pill in Toast-only (`keep_dot = false`) mode (`167 ms`).
    StartLeave,
    /// Resting `32 × 32 DIP` corner tile (`0.90` opacity, 0 Hz static).
    Live,
    /// Hidden while recording in Toast-only (`keep_dot = false`) mode (0 Hz).
    HiddenLive,
    /// Entering the outcome pill directly from [`GameHudPhase::HiddenLive`].
    FinishEnter,
    /// Morphing smoothly from the visible pill/badge into the outcome pill (`250 ms`).
    FinishMorph,
    /// Holding the outcome pill statically (`1500 ms` or `3000 ms`, 0 Hz).
    FinishHold,
    /// Fading out linearly (`167 ms`), either after `FinishHold` or on `Discarded`.
    Leave,
    /// Lifecycle complete; HUD is invisible and ready to tear down.
    Gone,
}

/// Pre-measured layout metrics for the fullscreen game recording HUD on one monitor.
///
/// Computed once by [`measure_game_hud`] so the DirectComposition `Layer` window never
/// resizes while shown and animation frames do zero text measurement.
#[derive(Debug, Clone, PartialEq)]
pub struct GameHudMetrics {
    /// Fixed window rectangle in physical virtual-desktop pixels.
    pub window_rect: Rect,
    /// Monitor scale in percent (`100` = 96 DPI).
    pub scale_percent: u32,
    /// Pinned right edge of every pill/badge in window-local physical pixels.
    pub anchor_right: f32,
    /// Pinned top edge of every pill/badge at rest in window-local physical pixels.
    pub anchor_top: f32,
    /// Expanded pill height in physical pixels (`40.0 DIP`).
    pub pill_height: f32,
    /// Collapsed corner tile side length in physical pixels (`32.0 DIP`).
    pub badge_size: f32,
    /// Start pill width in physical pixels.
    pub start_width: f32,
    /// Measured width of `"Recording"` in physical pixels.
    pub start_label_width: f32,
    /// Measured width of each shortcut keycap in physical pixels.
    pub cap_widths: Vec<f32>,
    /// Measured widths of `[Saved, Copied, SavedAndCopied, TooShort, Stopped]` outcome pills in physical pixels.
    pub outcome_widths: [f32; 5],
    /// Measured text widths of `[Saved, Copied, SavedAndCopied, TooShort, Stopped]` in physical pixels.
    pub outcome_text_widths: [f32; 5],
    /// Drop-in travel distance in physical pixels (`10.0 DIP`).
    pub enter_travel: f32,
}

impl GameHudMetrics {
    /// Size of the fixed `Layer` window in physical pixels.
    pub fn window_size(&self) -> Size {
        self.window_rect.size()
    }

    /// Pill rectangle of `width × height` pinned to the top-right anchor in window coordinates.
    pub fn pill_rect(&self, width: f32, height: f32) -> RectF {
        RectF {
            left: self.anchor_right - width,
            top: self.anchor_top,
            right: self.anchor_right,
            bottom: self.anchor_top + height,
        }
    }

    /// Resting Start pill rectangle in window coordinates.
    pub fn start_rect(&self) -> RectF {
        self.pill_rect(self.start_width, self.pill_height)
    }

    /// Collapsed `32 × 32 DIP` corner tile rectangle in window coordinates.
    pub fn badge_rect(&self) -> RectF {
        self.pill_rect(self.badge_size, self.badge_size)
    }

    /// Measured width of `outcome`'s pill in physical pixels (`badge_size` for `Discarded`).
    pub fn outcome_width(&self, outcome: GameHudOutcome) -> f32 {
        match outcome.slot() {
            Some(i) => self.outcome_widths[i],
            None => self.badge_size,
        }
    }

    /// Resting rectangle for `outcome` in window coordinates.
    pub fn outcome_rect(&self, outcome: GameHudOutcome) -> RectF {
        self.pill_rect(self.outcome_width(outcome), self.pill_height)
    }

    /// Widest pill width among Start and all visible outcomes, in physical pixels.
    pub fn max_pill_width(&self) -> f32 {
        self.outcome_widths
            .into_iter()
            .fold(self.start_width.max(self.badge_size), f32::max)
    }

    /// Distance from an expanded pill's left edge to the centre of its icon slot, in pixels.
    fn expanded_icon_offset(&self) -> f32 {
        dip_to_px(EXPANDED_ICON_CENTER_DIP, self.scale_percent) as f32
    }

    /// Distance from the collapsed badge's left edge to its centre, in pixels.
    fn badge_icon_offset(&self) -> f32 {
        self.badge_size / 2.0
    }
}

/// Computes fixed window placement and all pill widths for the game recording HUD on
/// `monitor_rect` at `scale_percent`, with stop shortcut keycaps `shortcut_caps`.
///
/// The pill rests `16.0 DIP` from `monitor_rect`'s top and right edges. `window_rect` adds
/// `SHADOW_REACH_DIP` on all four sides plus `10.0 DIP` on top so neither the Fluent
/// drop shadow nor the entrance drop-in ever clips, and its width accommodates the widest
/// of the Start pill and all outcome pills so the `Layer` window never resizes.
pub fn measure_game_hud(
    monitor_rect: Rect,
    scale_percent: u32,
    shortcut_caps: &[String],
) -> GameHudMetrics {
    let px = |dip: f32| dip_to_px(dip, scale_percent);
    let pxf = |dip: f32| px(dip) as f32;

    let inset = px(GAME_HUD_INSET_DIP);
    let shadow = px(SHADOW_REACH_DIP);
    let enter = px(ENTER_TRAVEL_DIP);
    let pill_h = px(GAME_HUD_PILL_HEIGHT_DIP);
    let badge_side = px(GAME_HUD_BADGE_DIP);

    let start_label_width = measure_body_width(START_LABEL, scale_percent);
    let cap_widths: Vec<f32> = shortcut_caps
        .iter()
        .map(|cap| measure_keycap_width(cap, scale_percent))
        .collect();

    let leading_px = pxf(PAD_LEFT_DIP + ICON_DIP + GAP_DIP);
    let start_width = if cap_widths.is_empty() {
        leading_px + start_label_width.ceil() + pxf(PAD_RIGHT_DIP)
    } else {
        let caps_sum: f32 = cap_widths.iter().sum();
        let caps_gaps = pxf(keycap::GAP) * cap_widths.len().saturating_sub(1) as f32;
        leading_px
            + start_label_width.ceil()
            + pxf(CAPS_GAP_DIP)
            + caps_sum
            + caps_gaps
            + pxf(PAD_RIGHT_CAPS_DIP)
    };

    let mut outcome_widths = [0.0f32; 5];
    let mut outcome_text_widths = [0.0f32; 5];
    for (i, outcome) in VISIBLE_OUTCOMES.into_iter().enumerate() {
        let text = outcome.text().unwrap_or("");
        let text_w = measure_body_width(text, scale_percent);
        outcome_text_widths[i] = text_w;
        outcome_widths[i] = leading_px + text_w.ceil() + pxf(PAD_RIGHT_DIP);
    }

    let max_pill_w = outcome_widths
        .into_iter()
        .fold(start_width.max(badge_side as f32), f32::max)
        .ceil() as i32;

    let pill_rest_right = monitor_rect.right - inset;
    let pill_rest_top = monitor_rect.top + inset;
    let pad_top = shadow + enter;

    let window_rect = Rect {
        left: pill_rest_right - max_pill_w - shadow,
        top: pill_rest_top - pad_top,
        right: pill_rest_right + shadow,
        bottom: pill_rest_top + pill_h + shadow,
    };

    GameHudMetrics {
        window_rect,
        scale_percent,
        anchor_right: (pill_rest_right - window_rect.left) as f32,
        anchor_top: (pill_rest_top - window_rect.top) as f32,
        pill_height: pill_h as f32,
        badge_size: badge_side as f32,
        start_width,
        start_label_width,
        cap_widths,
        outcome_widths,
        outcome_text_widths,
        enter_travel: enter as f32,
    }
}

/// One visual frame of the fullscreen game recording HUD, in window-local physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameHudFrame {
    /// Current pill or badge rectangle in window-local physical pixels (top-right pinned).
    pub pill_rect: RectF,
    /// Vertical offset in physical pixels (negative during drop-in, `0.0` at rest).
    pub offset_y: f32,
    /// Overall HUD opacity, `0.0..=1.0` (`0.90` at rest in the collapsed `Live` tile).
    pub opacity: f32,
    /// Recording dot / pause mark alpha, `0.0..=1.0`.
    pub dot_alpha: f32,
    /// Outcome status icon alpha, `0.0..=1.0`.
    pub status_icon_alpha: f32,
    /// Cross-fade between the recording dot (`0.0`) and the amber pause mark (`1.0`).
    pub paused_blend: f32,
    /// Distance from `pill_rect.left` to the centre of the dot / status icon, in pixels.
    pub icon_center_x_offset: f32,
    /// Opacity of the Start pill's `"Recording"` label and shortcut keycaps, `0.0..=1.0`.
    pub start_content_alpha: f32,
    /// Opacity of the outcome pill's text, `0.0..=1.0`.
    pub outcome_content_alpha: f32,
    /// Active outcome once `finish()` has been called with a visible outcome.
    pub outcome: Option<GameHudOutcome>,
    /// True while pill dimensions are interpolating between rest sizes.
    pub morphing: bool,
}

/// Captured geometry state at the instant `finish()` interrupts an active phase, stored
/// independently of DPI/metrics so [`GameHudClock`] remains pure.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ShapeSource {
    /// Full Start pill (`start_width × pill_height`).
    Start,
    /// Collapsed corner badge (`badge_size × badge_size`).
    Badge,
    /// Interpolated between Start (`0.0`) and Badge (`1.0`).
    CollapseBlend(f32),
    /// A visible outcome pill (`outcome_width × pill_height`).
    Outcome(GameHudOutcome),
}

impl ShapeSource {
    fn resolve(self, m: &GameHudMetrics) -> (f32, f32, f32) {
        match self {
            ShapeSource::Start => (m.start_width, m.pill_height, m.expanded_icon_offset()),
            ShapeSource::Badge => (m.badge_size, m.badge_size, m.badge_icon_offset()),
            ShapeSource::CollapseBlend(e) => (
                lerp(m.start_width, m.badge_size, e),
                lerp(m.pill_height, m.badge_size, e),
                lerp(m.expanded_icon_offset(), m.badge_icon_offset(), e),
            ),
            ShapeSource::Outcome(o) => {
                (m.outcome_width(o), m.pill_height, m.expanded_icon_offset())
            }
        }
    }
}

/// Snapshot of the HUD's normalized visual state used to hand off smoothly into `finish()`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CapturedState {
    shape: ShapeSource,
    opacity: f32,
    /// Remaining share of the drop-in travel (`0.0` at rest, `1.0` at `-ENTER_TRAVEL_DIP`).
    offset_share: f32,
    start_content_alpha: f32,
    paused_blend: f32,
}

/// Internal timeline state of [`GameHudClock`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum ClockState {
    Idle,
    Started {
        since: Instant,
    },
    Discarding {
        since: Instant,
        from: CapturedState,
    },
    FinishEnter {
        since: Instant,
        outcome: GameHudOutcome,
    },
    FinishMorph {
        since: Instant,
        outcome: GameHudOutcome,
        from: CapturedState,
    },
    Gone,
}

/// Pure motion and lifecycle state machine for the fullscreen game recording HUD.
///
/// Supports both `Indicator` mode (`keep_dot = true`, collapsing to a 0 Hz `32 × 32 DIP`
/// corner tile at `0.90` opacity) and `Toast` mode (`keep_dot = false`, hiding completely
/// while recording and re-entering on stop), plus Windows' reduced-motion setting
/// (`animate = false`).
#[derive(Debug, Clone, Copy)]
pub struct GameHudClock {
    keep_dot: bool,
    animate: bool,
    state: ClockState,
    paused: bool,
    /// When `paused` last toggled and the `paused_blend` at that instant.
    pause_changed: Option<(Instant, f32)>,
}

impl GameHudClock {
    /// Creates a new HUD clock in [`GameHudPhase::Idle`].
    ///
    /// Pass `keep_dot = true` for `Indicator` mode (keeps the `32 × 32 DIP` corner tile while
    /// recording) or `keep_dot = false` for `Toast` mode (Start & Stop notifications only).
    /// Pass `animate = false` when Windows' "Animation effects" setting is off.
    pub fn new(keep_dot: bool, animate: bool) -> GameHudClock {
        GameHudClock {
            keep_dot,
            animate,
            state: ClockState::Idle,
            paused: false,
            pause_changed: None,
        }
    }

    /// Whether the HUD stays visible as a corner dot while recording (`Indicator` mode).
    pub fn keep_dot(&self) -> bool {
        self.keep_dot
    }

    /// Whether animations are enabled.
    pub fn animate(&self) -> bool {
        self.animate
    }

    /// End motion immediately when effects turn off, without replaying it on re-enable.
    pub fn set_animate(&mut self, on: bool, now: Instant) {
        if self.animate == on {
            return;
        }
        self.animate = on;
        self.pause_changed = None;
        let (since, enter, hold, exit) = match &mut self.state {
            ClockState::Idle | ClockState::Gone => return,
            ClockState::Discarding { .. } => {
                self.state = ClockState::Gone;
                return;
            }
            ClockState::Started { since } => {
                let exit = if self.keep_dot {
                    COLLAPSE_DURATION
                } else {
                    LEAVE_DURATION
                };
                (since, ENTER_DURATION, START_HOLD, exit)
            }
            ClockState::FinishEnter { since, outcome } => {
                (since, ENTER_DURATION, outcome.hold(), LEAVE_DURATION)
            }
            ClockState::FinishMorph { since, outcome, .. } => {
                (since, MORPH_DURATION, outcome.hold(), LEAVE_DURATION)
            }
        };
        // Only the animated timeline includes the entrance and exit. Keep the time
        // already spent holding, and skip an exit that has already happened.
        if on {
            if now >= *since + hold {
                *since = now - hold - exit;
            }
            *since -= enter;
        } else {
            *since = (*since + enter).min(now);
        }
    }

    /// Starts the recording lifecycle at `now`: enters the Start pill, holds `1500 ms`, then
    /// either collapses to the corner badge (`keep_dot = true`) or fades out (`keep_dot = false`).
    pub fn start(&mut self, now: Instant) {
        self.state = ClockState::Started { since: now };
        self.paused = false;
        self.pause_changed = None;
    }

    /// Updates whether the recording is paused at `now`.
    ///
    /// While visible in recording states (`Live`, `Collapse`, `StartHold`, `Enter`), smoothly
    /// cross-fades between the red recording dot and the amber pause mark over `FASTER_MS`
    /// (`83 ms`), then returns to 0 Hz static. Snaps immediately when `animate` is false.
    pub fn set_paused(&mut self, paused: bool, now: Instant) {
        if self.paused == paused {
            return;
        }
        let from = self.paused_blend(now);
        self.paused = paused;
        self.pause_changed = self.animate.then_some((now, from));
    }

    /// Ends the recording at `now` with `outcome`.
    ///
    /// - [`GameHudOutcome::Discarded`] fades straight out over `167 ms` (or goes straight to
    ///   [`GameHudPhase::Gone`] if already hidden or `!animate`).
    /// - Any visible outcome called from [`GameHudPhase::HiddenLive`] (or [`GameHudPhase::Idle`])
    ///   enters cleanly like `Toast`.
    /// - Any visible outcome called while visible morphs smoothly (`250 ms` on `glide()`) from
    ///   its current rect/opacity into the outcome pill, cross-fading the dot into the `Toast`
    ///   status icon over `83 ms` and fading the outcome text in cleanly.
    pub fn finish(&mut self, outcome: GameHudOutcome, now: Instant) {
        if outcome == GameHudOutcome::Discarded {
            if !self.animate {
                self.state = ClockState::Gone;
                return;
            }
            match self.capture_visible(now) {
                Some(from) => {
                    self.state = ClockState::Discarding { since: now, from };
                }
                None => {
                    self.state = ClockState::Gone;
                }
            }
            return;
        }

        if !self.animate {
            self.state = ClockState::FinishEnter {
                since: now,
                outcome,
            };
            return;
        }

        match self.capture_visible(now) {
            Some(from) => {
                self.state = ClockState::FinishMorph {
                    since: now,
                    outcome,
                    from,
                };
            }
            None => {
                self.state = ClockState::FinishEnter {
                    since: now,
                    outcome,
                };
            }
        }
    }

    /// Current logical phase at `now`.
    pub fn phase(&self, now: Instant) -> GameHudPhase {
        match self.state {
            ClockState::Idle => GameHudPhase::Idle,
            ClockState::Gone => GameHudPhase::Gone,
            ClockState::Started { since } => {
                let elapsed = now.saturating_duration_since(since);
                if !self.animate {
                    if elapsed < START_HOLD {
                        GameHudPhase::StartHold
                    } else if self.keep_dot {
                        GameHudPhase::Live
                    } else {
                        GameHudPhase::HiddenLive
                    }
                } else if elapsed < ENTER_DURATION {
                    GameHudPhase::Enter
                } else if elapsed < ENTER_DURATION + START_HOLD {
                    GameHudPhase::StartHold
                } else if self.keep_dot {
                    if elapsed < ENTER_DURATION + START_HOLD + COLLAPSE_DURATION {
                        GameHudPhase::Collapse
                    } else {
                        GameHudPhase::Live
                    }
                } else if elapsed < ENTER_DURATION + START_HOLD + LEAVE_DURATION {
                    GameHudPhase::StartLeave
                } else {
                    GameHudPhase::HiddenLive
                }
            }
            ClockState::Discarding { since, .. } => {
                let elapsed = now.saturating_duration_since(since);
                if self.animate && elapsed < LEAVE_DURATION {
                    GameHudPhase::Leave
                } else {
                    GameHudPhase::Gone
                }
            }
            ClockState::FinishEnter { since, outcome } => {
                let elapsed = now.saturating_duration_since(since);
                let hold = outcome.hold();
                if !self.animate {
                    if elapsed < hold {
                        GameHudPhase::FinishHold
                    } else {
                        GameHudPhase::Gone
                    }
                } else if elapsed < ENTER_DURATION {
                    GameHudPhase::FinishEnter
                } else if elapsed < ENTER_DURATION + hold {
                    GameHudPhase::FinishHold
                } else if elapsed < ENTER_DURATION + hold + LEAVE_DURATION {
                    GameHudPhase::Leave
                } else {
                    GameHudPhase::Gone
                }
            }
            ClockState::FinishMorph { since, outcome, .. } => {
                let elapsed = now.saturating_duration_since(since);
                let hold = outcome.hold();
                if !self.animate {
                    if elapsed < hold {
                        GameHudPhase::FinishHold
                    } else {
                        GameHudPhase::Gone
                    }
                } else if elapsed < MORPH_DURATION {
                    GameHudPhase::FinishMorph
                } else if elapsed < MORPH_DURATION + hold {
                    GameHudPhase::FinishHold
                } else if elapsed < MORPH_DURATION + hold + LEAVE_DURATION {
                    GameHudPhase::Leave
                } else {
                    GameHudPhase::Gone
                }
            }
        }
    }

    /// Whether the HUD lifecycle is complete at `now` (`Gone`).
    pub fn is_gone(&self, now: Instant) -> bool {
        self.phase(now) == GameHudPhase::Gone
    }

    /// Whether the HUD is actively animating at `now` and needs per-refresh frames.
    ///
    /// Returns `false` (0 Hz) during `StartHold`, `Live`, `HiddenLive`, `FinishHold`, `Idle`,
    /// and `Gone` (except during an `83 ms` pause/resume cross-fade while visible).
    pub fn needs_frame(&self, now: Instant) -> bool {
        let phase = self.phase(now);
        match phase {
            // In place and faded in before the entrance's time is over: nothing moves on.
            GameHudPhase::Enter | GameHudPhase::FinishEnter => {
                self.entering(now) || self.pause_animating(now)
            }
            GameHudPhase::Collapse
            | GameHudPhase::StartLeave
            | GameHudPhase::FinishMorph
            | GameHudPhase::Leave => true,
            GameHudPhase::StartHold | GameHudPhase::Live => self.pause_animating(now),
            GameHudPhase::Idle
            | GameHudPhase::HiddenLive
            | GameHudPhase::FinishHold
            | GameHudPhase::Gone => false,
        }
    }

    /// Whether a message coming in still fades or drops at `now` ([`TOAST_ENTER_MOTION`]).
    fn entering(&self, now: Instant) -> bool {
        match self.state {
            ClockState::Started { since } | ClockState::FinishEnter { since, .. } => {
                now.saturating_duration_since(since) < TOAST_ENTER_MOTION
            }
            _ => false,
        }
    }

    /// Next scheduled wake-up instant when [`GameHudClock::needs_frame`] is `false`.
    ///
    /// Returns `Some(end)` during `StartHold` and `FinishHold`, and `None` when actively
    /// animating, resting indefinitely in `Live` / `HiddenLive`, or `Idle` / `Gone`.
    pub fn next_due(&self, now: Instant) -> Option<Instant> {
        if self.needs_frame(now) {
            return None;
        }
        let (since, enter, hold) = match self.state {
            ClockState::Started { since } => (since, ENTER_DURATION, START_HOLD),
            ClockState::FinishEnter { since, outcome } => (since, ENTER_DURATION, outcome.hold()),
            ClockState::FinishMorph { since, outcome, .. } => {
                (since, MORPH_DURATION, outcome.hold())
            }
            ClockState::Idle | ClockState::Discarding { .. } | ClockState::Gone => return None,
        };
        let hold_end = since + hold + if self.animate { enter } else { Duration::ZERO };
        (now < hold_end).then_some(hold_end)
    }

    /// Computes the frame to paint at `now`, or `None` when hidden (`Idle`, `HiddenLive`,
    /// or `Gone`) so the caller can hide the `Layer` window.
    pub fn snapshot(&self, metrics: &GameHudMetrics, now: Instant) -> Option<GameHudFrame> {
        match self.state {
            ClockState::Idle | ClockState::Gone => None,
            ClockState::Started { since } => self.snapshot_started(metrics, since, now),
            ClockState::Discarding { since, from } => {
                self.snapshot_discarding(metrics, since, from, now)
            }
            ClockState::FinishEnter { since, outcome } => {
                self.snapshot_finish_enter(metrics, since, outcome, now)
            }
            ClockState::FinishMorph {
                since,
                outcome,
                from,
            } => self.snapshot_finish_morph(metrics, since, outcome, from, now),
        }
    }

    fn snapshot_started(
        &self,
        metrics: &GameHudMetrics,
        since: Instant,
        now: Instant,
    ) -> Option<GameHudFrame> {
        let elapsed = now.saturating_duration_since(since);
        let paused_blend = self.paused_blend(now);

        if !self.animate {
            if elapsed < START_HOLD {
                return Some(GameHudFrame {
                    pill_rect: metrics.start_rect(),
                    offset_y: 0.0,
                    opacity: 1.0,
                    dot_alpha: 1.0,
                    status_icon_alpha: 0.0,
                    paused_blend,
                    icon_center_x_offset: metrics.expanded_icon_offset(),
                    start_content_alpha: 1.0,
                    outcome_content_alpha: 0.0,
                    outcome: None,
                    morphing: false,
                });
            }
            return self.keep_dot.then(|| GameHudFrame {
                pill_rect: metrics.badge_rect(),
                offset_y: 0.0,
                opacity: GAME_HUD_LIVE_OPACITY,
                dot_alpha: 1.0,
                status_icon_alpha: 0.0,
                paused_blend,
                icon_center_x_offset: metrics.badge_icon_offset(),
                start_content_alpha: 0.0,
                outcome_content_alpha: 0.0,
                outcome: None,
                morphing: false,
            });
        }

        if elapsed < ENTER_DURATION {
            let fade_t = share(elapsed, TOAST_ENTER_FADE);
            let move_t = decelerate(share(elapsed, TOAST_ENTER_MOVE));
            return Some(GameHudFrame {
                pill_rect: metrics.start_rect(),
                offset_y: -metrics.enter_travel * landed_left(move_t, ENTER_TRAVEL_DIP),
                opacity: fade_t,
                dot_alpha: 1.0,
                status_icon_alpha: 0.0,
                paused_blend,
                icon_center_x_offset: metrics.expanded_icon_offset(),
                start_content_alpha: 1.0,
                outcome_content_alpha: 0.0,
                outcome: None,
                morphing: false,
            });
        }

        let after_enter = elapsed - ENTER_DURATION;
        if after_enter < START_HOLD {
            return Some(GameHudFrame {
                pill_rect: metrics.start_rect(),
                offset_y: 0.0,
                opacity: 1.0,
                dot_alpha: 1.0,
                status_icon_alpha: 0.0,
                paused_blend,
                icon_center_x_offset: metrics.expanded_icon_offset(),
                start_content_alpha: 1.0,
                outcome_content_alpha: 0.0,
                outcome: None,
                morphing: false,
            });
        }

        let after_hold = after_enter - START_HOLD;
        if self.keep_dot {
            if after_hold < COLLAPSE_DURATION {
                let t = share(after_hold, COLLAPSE_DURATION);
                let e = glide(t);
                let w = lerp(metrics.start_width, metrics.badge_size, e);
                let h = lerp(metrics.pill_height, metrics.badge_size, e);
                let content_alpha = (1.0 - share(after_hold, FASTER_DURATION)).clamp(0.0, 1.0);
                return Some(GameHudFrame {
                    pill_rect: metrics.pill_rect(w, h),
                    offset_y: 0.0,
                    opacity: lerp(1.0, GAME_HUD_LIVE_OPACITY, e),
                    dot_alpha: 1.0,
                    status_icon_alpha: 0.0,
                    paused_blend,
                    icon_center_x_offset: lerp(
                        metrics.expanded_icon_offset(),
                        metrics.badge_icon_offset(),
                        e,
                    ),
                    start_content_alpha: content_alpha,
                    outcome_content_alpha: 0.0,
                    outcome: None,
                    morphing: true,
                });
            }
            Some(GameHudFrame {
                pill_rect: metrics.badge_rect(),
                offset_y: 0.0,
                opacity: GAME_HUD_LIVE_OPACITY,
                dot_alpha: 1.0,
                status_icon_alpha: 0.0,
                paused_blend,
                icon_center_x_offset: metrics.badge_icon_offset(),
                start_content_alpha: 0.0,
                outcome_content_alpha: 0.0,
                outcome: None,
                morphing: false,
            })
        } else if after_hold < LEAVE_DURATION {
            let t = share(after_hold, LEAVE_DURATION);
            Some(GameHudFrame {
                pill_rect: metrics.start_rect(),
                offset_y: 0.0,
                opacity: (1.0 - t).clamp(0.0, 1.0),
                dot_alpha: 1.0,
                status_icon_alpha: 0.0,
                paused_blend,
                icon_center_x_offset: metrics.expanded_icon_offset(),
                start_content_alpha: 1.0,
                outcome_content_alpha: 0.0,
                outcome: None,
                morphing: false,
            })
        } else {
            None
        }
    }

    fn snapshot_discarding(
        &self,
        metrics: &GameHudMetrics,
        since: Instant,
        from: CapturedState,
        now: Instant,
    ) -> Option<GameHudFrame> {
        if !self.animate {
            return None;
        }
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= LEAVE_DURATION {
            return None;
        }
        let t = share(elapsed, LEAVE_DURATION);
        let (w, h, icon_x) = from.shape.resolve(metrics);
        Some(GameHudFrame {
            pill_rect: metrics.pill_rect(w, h),
            offset_y: -metrics.enter_travel * from.offset_share,
            opacity: from.opacity * (1.0 - t),
            dot_alpha: 1.0,
            status_icon_alpha: 0.0,
            paused_blend: from.paused_blend,
            icon_center_x_offset: icon_x,
            start_content_alpha: from.start_content_alpha,
            outcome_content_alpha: 0.0,
            outcome: None,
            morphing: matches!(from.shape, ShapeSource::CollapseBlend(_)),
        })
    }

    fn snapshot_finish_enter(
        &self,
        metrics: &GameHudMetrics,
        since: Instant,
        outcome: GameHudOutcome,
        now: Instant,
    ) -> Option<GameHudFrame> {
        let elapsed = now.saturating_duration_since(since);
        let hold = outcome.hold();

        if !self.animate {
            return (elapsed < hold).then(|| outcome_rest_frame(metrics, outcome, 1.0));
        }

        if elapsed < ENTER_DURATION {
            let fade_t = share(elapsed, TOAST_ENTER_FADE);
            let move_t = decelerate(share(elapsed, TOAST_ENTER_MOVE));
            return Some(GameHudFrame {
                pill_rect: metrics.outcome_rect(outcome),
                offset_y: -metrics.enter_travel * landed_left(move_t, ENTER_TRAVEL_DIP),
                opacity: fade_t,
                dot_alpha: 0.0,
                status_icon_alpha: 1.0,
                paused_blend: 0.0,
                icon_center_x_offset: metrics.expanded_icon_offset(),
                start_content_alpha: 0.0,
                outcome_content_alpha: 1.0,
                outcome: Some(outcome),
                morphing: false,
            });
        }

        let after_enter = elapsed - ENTER_DURATION;
        if after_enter < hold {
            return Some(outcome_rest_frame(metrics, outcome, 1.0));
        }

        let after_hold = after_enter - hold;
        if after_hold < LEAVE_DURATION {
            let opacity = (1.0 - share(after_hold, LEAVE_DURATION)).clamp(0.0, 1.0);
            return Some(outcome_rest_frame(metrics, outcome, opacity));
        }

        None
    }

    fn snapshot_finish_morph(
        &self,
        metrics: &GameHudMetrics,
        since: Instant,
        outcome: GameHudOutcome,
        from: CapturedState,
        now: Instant,
    ) -> Option<GameHudFrame> {
        let elapsed = now.saturating_duration_since(since);
        let hold = outcome.hold();

        if !self.animate {
            return (elapsed < hold).then(|| outcome_rest_frame(metrics, outcome, 1.0));
        }

        if elapsed < MORPH_DURATION {
            let t = share(elapsed, MORPH_DURATION);
            let e = glide(t);
            let (from_w, from_h, from_icon_x) = from.shape.resolve(metrics);
            let to_w = metrics.outcome_width(outcome);
            let to_h = metrics.pill_height;
            let to_icon_x = metrics.expanded_icon_offset();

            let icon_t = share(elapsed, FASTER_DURATION);
            let outcome_text_alpha = ((t - OUTCOME_TEXT_IN_START)
                / (OUTCOME_TEXT_IN_END - OUTCOME_TEXT_IN_START))
                .clamp(0.0, 1.0);

            return Some(GameHudFrame {
                pill_rect: metrics.pill_rect(lerp(from_w, to_w, e), lerp(from_h, to_h, e)),
                offset_y: -metrics.enter_travel * from.offset_share * (1.0 - e),
                opacity: lerp(from.opacity, 1.0, e),
                dot_alpha: (1.0 - icon_t).clamp(0.0, 1.0),
                status_icon_alpha: icon_t,
                paused_blend: from.paused_blend,
                icon_center_x_offset: lerp(from_icon_x, to_icon_x, e),
                start_content_alpha: from.start_content_alpha * (1.0 - icon_t).clamp(0.0, 1.0),
                outcome_content_alpha: outcome_text_alpha,
                outcome: Some(outcome),
                morphing: true,
            });
        }

        let after_morph = elapsed - MORPH_DURATION;
        if after_morph < hold {
            return Some(outcome_rest_frame(metrics, outcome, 1.0));
        }

        let after_hold = after_morph - hold;
        if after_hold < LEAVE_DURATION {
            let opacity = (1.0 - share(after_hold, LEAVE_DURATION)).clamp(0.0, 1.0);
            return Some(outcome_rest_frame(metrics, outcome, opacity));
        }

        None
    }

    /// Captures the currently visible shape/opacity/offset at `now` for a seamless hand-off
    /// into `finish()`. Returns `None` if hidden (`Idle`, `HiddenLive`, or `Gone`).
    fn capture_visible(&self, now: Instant) -> Option<CapturedState> {
        let paused_blend = self.paused_blend(now);
        match self.state {
            ClockState::Idle | ClockState::Gone => None,
            ClockState::Started { since } => {
                let elapsed = now.saturating_duration_since(since);
                if !self.animate {
                    if elapsed < START_HOLD {
                        return Some(CapturedState {
                            shape: ShapeSource::Start,
                            opacity: 1.0,
                            offset_share: 0.0,
                            start_content_alpha: 1.0,
                            paused_blend,
                        });
                    }
                    return self.keep_dot.then_some(CapturedState {
                        shape: ShapeSource::Badge,
                        opacity: GAME_HUD_LIVE_OPACITY,
                        offset_share: 0.0,
                        start_content_alpha: 0.0,
                        paused_blend,
                    });
                }

                if elapsed < ENTER_DURATION {
                    let fade_t = share(elapsed, TOAST_ENTER_FADE);
                    let move_t = decelerate(share(elapsed, TOAST_ENTER_MOVE));
                    return Some(CapturedState {
                        shape: ShapeSource::Start,
                        opacity: fade_t,
                        offset_share: landed_left(move_t, ENTER_TRAVEL_DIP),
                        start_content_alpha: 1.0,
                        paused_blend,
                    });
                }

                let after_enter = elapsed - ENTER_DURATION;
                if after_enter < START_HOLD {
                    return Some(CapturedState {
                        shape: ShapeSource::Start,
                        opacity: 1.0,
                        offset_share: 0.0,
                        start_content_alpha: 1.0,
                        paused_blend,
                    });
                }

                let after_hold = after_enter - START_HOLD;
                if self.keep_dot {
                    if after_hold < COLLAPSE_DURATION {
                        let e = glide(share(after_hold, COLLAPSE_DURATION));
                        let content_alpha =
                            (1.0 - share(after_hold, FASTER_DURATION)).clamp(0.0, 1.0);
                        Some(CapturedState {
                            shape: ShapeSource::CollapseBlend(e),
                            opacity: lerp(1.0, GAME_HUD_LIVE_OPACITY, e),
                            offset_share: 0.0,
                            start_content_alpha: content_alpha,
                            paused_blend,
                        })
                    } else {
                        Some(CapturedState {
                            shape: ShapeSource::Badge,
                            opacity: GAME_HUD_LIVE_OPACITY,
                            offset_share: 0.0,
                            start_content_alpha: 0.0,
                            paused_blend,
                        })
                    }
                } else if after_hold < LEAVE_DURATION {
                    let t = share(after_hold, LEAVE_DURATION);
                    Some(CapturedState {
                        shape: ShapeSource::Start,
                        opacity: (1.0 - t).clamp(0.0, 1.0),
                        offset_share: 0.0,
                        start_content_alpha: 1.0,
                        paused_blend,
                    })
                } else {
                    None
                }
            }
            ClockState::Discarding { since, from } => {
                let elapsed = now.saturating_duration_since(since);
                if !self.animate || elapsed >= LEAVE_DURATION {
                    return None;
                }
                let t = share(elapsed, LEAVE_DURATION);
                Some(CapturedState {
                    opacity: from.opacity * (1.0 - t),
                    ..from
                })
            }
            ClockState::FinishEnter { since, outcome } => {
                let elapsed = now.saturating_duration_since(since);
                let hold = outcome.hold();
                if !self.animate {
                    return (elapsed < hold).then_some(CapturedState {
                        shape: ShapeSource::Outcome(outcome),
                        opacity: 1.0,
                        offset_share: 0.0,
                        start_content_alpha: 0.0,
                        paused_blend: 0.0,
                    });
                }
                let total = ENTER_DURATION + hold + LEAVE_DURATION;
                if elapsed >= total {
                    return None;
                }
                let (opacity, offset_share) = if elapsed < ENTER_DURATION {
                    (
                        share(elapsed, TOAST_ENTER_FADE),
                        landed_left(
                            decelerate(share(elapsed, TOAST_ENTER_MOVE)),
                            ENTER_TRAVEL_DIP,
                        ),
                    )
                } else if elapsed < ENTER_DURATION + hold {
                    (1.0, 0.0)
                } else {
                    (
                        (1.0 - share(elapsed - ENTER_DURATION - hold, LEAVE_DURATION))
                            .clamp(0.0, 1.0),
                        0.0,
                    )
                };
                Some(CapturedState {
                    shape: ShapeSource::Outcome(outcome),
                    opacity,
                    offset_share,
                    start_content_alpha: 0.0,
                    paused_blend: 0.0,
                })
            }
            ClockState::FinishMorph {
                since,
                outcome,
                from,
            } => {
                let elapsed = now.saturating_duration_since(since);
                let hold = outcome.hold();
                if !self.animate {
                    return (elapsed < hold).then_some(CapturedState {
                        shape: ShapeSource::Outcome(outcome),
                        opacity: 1.0,
                        offset_share: 0.0,
                        start_content_alpha: 0.0,
                        paused_blend: 0.0,
                    });
                }
                let total = MORPH_DURATION + hold + LEAVE_DURATION;
                if elapsed >= total {
                    return None;
                }
                if elapsed < MORPH_DURATION {
                    let e = glide(share(elapsed, MORPH_DURATION));
                    let icon_t = share(elapsed, FASTER_DURATION);
                    Some(CapturedState {
                        shape: ShapeSource::Outcome(outcome),
                        opacity: lerp(from.opacity, 1.0, e),
                        offset_share: from.offset_share * (1.0 - e),
                        start_content_alpha: from.start_content_alpha * (1.0 - icon_t),
                        paused_blend: from.paused_blend,
                    })
                } else if elapsed < MORPH_DURATION + hold {
                    Some(CapturedState {
                        shape: ShapeSource::Outcome(outcome),
                        opacity: 1.0,
                        offset_share: 0.0,
                        start_content_alpha: 0.0,
                        paused_blend: 0.0,
                    })
                } else {
                    Some(CapturedState {
                        shape: ShapeSource::Outcome(outcome),
                        opacity: (1.0 - share(elapsed - MORPH_DURATION - hold, LEAVE_DURATION))
                            .clamp(0.0, 1.0),
                        offset_share: 0.0,
                        start_content_alpha: 0.0,
                        paused_blend: 0.0,
                    })
                }
            }
        }
    }

    /// Current dot <-> pause mark cross-fade (`0.0` = recording dot, `1.0` = amber pause mark).
    fn paused_blend(&self, now: Instant) -> f32 {
        let target = if self.paused { 1.0 } else { 0.0 };
        match self.pause_changed {
            Some((since, from)) if self.animate => {
                let t = share(now.saturating_duration_since(since), FASTER_DURATION);
                if t >= 1.0 {
                    target
                } else {
                    lerp(from, target, decelerate(t))
                }
            }
            _ => target,
        }
    }

    /// Whether the `FASTER_MS` pause/resume cross-fade is still running at `now`.
    fn pause_animating(&self, now: Instant) -> bool {
        self.animate
            && self
                .pause_changed
                .is_some_and(|(since, _)| now.saturating_duration_since(since) < FASTER_DURATION)
    }
}

/// Paints `frame` of the fullscreen game recording HUD onto `p` (window-local coordinates),
/// using Facet's Fluent surface, soft drop shadow, `1 px` hairline edge, recording dot /
/// pause mark / `Toast` status icon, `"Recording"` + `keycap::SMALL` caps, or outcome text.
pub fn paint_game_hud(
    p: &mut Painter<'_>,
    metrics: &GameHudMetrics,
    frame: &GameHudFrame,
    shortcut_caps: &[String],
    dark: bool,
) {
    let backdrop = Backdrop::new(0.0);
    paint_game_hud_with(p, metrics, frame, shortcut_caps, dark, &backdrop);
}

/// [`paint_game_hud`] reusing `backdrop` across frames so soft drop shadow bitmaps are
/// cached once per steady size (and once for the morph reference shadow) with zero churn.
pub fn paint_game_hud_with(
    p: &mut Painter<'_>,
    metrics: &GameHudMetrics,
    frame: &GameHudFrame,
    shortcut_caps: &[String],
    dark: bool,
    backdrop: &Backdrop,
) {
    if frame.opacity <= 0.0 {
        return;
    }

    let size = metrics.window_size();
    let window_bounds = RectF {
        left: 0.0,
        top: 0.0,
        right: size.w as f32,
        bottom: size.h as f32,
    };
    let dy = frame.offset_y.round();

    let draw_translated = |p: &mut Painter<'_>| {
        if dy.abs() >= 0.5 {
            p.translate(0.0, dy, |p| {
                paint_pill(p, metrics, frame, shortcut_caps, dark, backdrop);
            });
        } else {
            paint_pill(p, metrics, frame, shortcut_caps, dark, backdrop);
        }
    };

    if frame.opacity < 1.0 {
        p.opacity_within(
            window_bounds,
            frame.opacity.clamp(0.0, 1.0),
            draw_translated,
        );
    } else {
        draw_translated(p);
    }
}

/// Paints the pill shadow, translucent Fluent surface, hairline stroke, and clipped contents.
fn paint_pill(
    p: &mut Painter<'_>,
    metrics: &GameHudMetrics,
    frame: &GameHudFrame,
    shortcut_caps: &[String],
    dark: bool,
    backdrop: &Backdrop,
) {
    let scale = metrics.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let t = theme(dark);
    // A contrast theme: everything in WindowText on Window, status glyphs in Window.
    let contrast = t.contrast.map(|c| StatusPalette {
        text: c.text,
        success: c.text,
        note: c.text,
        caution: c.text,
        on_status: c.window,
    });
    let palette = match &contrast {
        Some(c) => c,
        None if dark => &STATUS_DARK,
        None => &STATUS_LIGHT,
    };

    let pill = RectF {
        left: frame.pill_rect.left.round(),
        top: frame.pill_rect.top.round(),
        right: frame.pill_rect.right.round(),
        bottom: frame.pill_rect.bottom.round(),
    };
    let pill_w = (pill.right - pill.left).max(0.0);
    let pill_h = (pill.bottom - pill.top).max(0.0);
    if pill_w < 1.0 || pill_h < 1.0 {
        return;
    }

    let radius = px(BAR_RADIUS_DIP).min(pill_w / 2.0).min(pill_h / 2.0);
    let layers = shadow_layers(t.shadow, scale);

    if frame.morphing {
        let ref_w = metrics.max_pill_width().round().max(pill_w);
        let ref_h = metrics.pill_height.round().max(pill_h);
        paint_morphing_shadow(
            p,
            backdrop,
            pill,
            ref_w,
            ref_h,
            radius,
            px(SHADOW_REACH_DIP),
            &layers,
        );
    } else {
        p.soft_shadow(backdrop, pill, radius, &layers, 1.0);
    }

    let surface_fill = match t.contrast {
        Some(c) => c.window,
        None if dark => SURFACE_DARK,
        None => SURFACE_LIGHT,
    };
    p.fill_round_rect(pill, radius, surface_fill);

    let inner = pill.grow(-1.0);
    if inner.right > inner.left && inner.bottom > inner.top {
        p.clip(inner, |p| {
            paint_icon_slot(p, pill, frame, scale, dark, palette);
            paint_start_content(p, pill, metrics, frame, shortcut_caps, dark, palette);
            paint_outcome_content(p, pill, metrics, frame, palette);
        });

        // Subtle WinUI 3 `ControlElevationBorderBrush` top-edge highlight rim, inset
        // inside the outer 1 px perimeter stroke so the surface catches light like native
        // Windows 11 Flyouts without allocating per-frame geometries during morphs.
        let rim_color = match t.contrast {
            Some(_) => [0, 0, 0, 0],
            None if dark => TOP_RIM_DARK,
            None => TOP_RIM_LIGHT,
        };
        let inner_radius = (radius - 1.0).max(0.0);
        let rim_w = (scale as f32 / 100.0).clamp(1.0, 1.5);
        let top_band = RectF {
            left: inner.left,
            top: inner.top,
            right: inner.right,
            bottom: (inner.top + rim_w.ceil()).min(inner.bottom),
        };
        p.clip(top_band, |p| {
            p.stroke_round_rect(
                inner.grow(-rim_w / 2.0),
                (inner_radius - rim_w / 2.0).max(0.0),
                rim_w,
                rim_color,
            );
        });
    }

    // 1 px, as the board has it; 2 DIPs in a contrast theme.
    let w = if t.contrast.is_some() {
        super::paint::edge_px(t, scale)
    } else {
        1.0
    };
    p.stroke_round_rect(
        pill.grow(-w / 2.0),
        (radius - w / 2.0).max(0.0),
        w,
        t.stroke,
    );
}

/// Paints a soft shadow for a morphing pill by slicing a single cached reference shadow
/// (`ref_w × ref_h`) into four corner quadrants so morph frames allocate zero blur bitmaps.
#[allow(
    clippy::too_many_arguments,
    reason = "shadow geometry and cached layers"
)]
fn paint_morphing_shadow(
    p: &mut Painter<'_>,
    backdrop: &Backdrop,
    pill: RectF,
    ref_w: f32,
    ref_h: f32,
    radius: f32,
    reach: f32,
    layers: &[crate::painter::ShadowLayer],
) {
    let mid_x = ((pill.left + pill.right) / 2.0).round();
    let mid_y = ((pill.top + pill.bottom) / 2.0).round();

    let quadrants = [
        (
            RectF {
                left: pill.left - reach,
                top: pill.top - reach,
                right: mid_x,
                bottom: mid_y,
            },
            RectF {
                left: pill.left,
                top: pill.top,
                right: pill.left + ref_w,
                bottom: pill.top + ref_h,
            },
        ),
        (
            RectF {
                left: mid_x,
                top: pill.top - reach,
                right: pill.right + reach,
                bottom: mid_y,
            },
            RectF {
                left: pill.right - ref_w,
                top: pill.top,
                right: pill.right,
                bottom: pill.top + ref_h,
            },
        ),
        (
            RectF {
                left: pill.left - reach,
                top: mid_y,
                right: mid_x,
                bottom: pill.bottom + reach,
            },
            RectF {
                left: pill.left,
                top: pill.bottom - ref_h,
                right: pill.left + ref_w,
                bottom: pill.bottom,
            },
        ),
        (
            RectF {
                left: mid_x,
                top: mid_y,
                right: pill.right + reach,
                bottom: pill.bottom + reach,
            },
            RectF {
                left: pill.right - ref_w,
                top: pill.bottom - ref_h,
                right: pill.right,
                bottom: pill.bottom,
            },
        ),
    ];

    for (clip_rect, shadow_rect) in quadrants {
        p.clip(clip_rect, |p| {
            p.soft_shadow(backdrop, shadow_rect, radius, layers, 1.0);
        });
    }
}

/// Paints the recording dot / amber pause mark and/or the `Toast` InfoBar status icon.
fn paint_icon_slot(
    p: &mut Painter<'_>,
    pill: RectF,
    frame: &GameHudFrame,
    scale: u32,
    dark: bool,
    palette: &StatusPalette,
) {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let t = theme(dark);
    let cx = pill.left + frame.icon_center_x_offset;
    let cy = (pill.top + pill.bottom) / 2.0;

    if frame.dot_alpha > 0.0 {
        let dot_base = frame.dot_alpha.clamp(0.0, 1.0);
        let pause_blend = frame.paused_blend.clamp(0.0, 1.0);
        let dot_a = dot_base * (1.0 - pause_blend);
        let pause_a = dot_base * pause_blend;

        if dot_a > 0.0 {
            let centre = PointF { x: cx, y: cy };
            let halo = px(DOT_DIP / 2.0 + HALO_DIP);
            p.fill_ellipse(centre, halo, halo, fade(t.critical, dot_a * HALO_ALPHA));
            let d = px(DOT_DIP / 2.0);
            p.fill_ellipse(centre, d, d, fade(t.critical, dot_a));
        }

        if pause_a > 0.0 {
            let side = px(PAUSED_MARK_DIP);
            let mark = RectF {
                left: cx - side / 2.0,
                top: cy - side / 2.0,
                right: cx + side / 2.0,
                bottom: cy + side / 2.0,
            };
            let style = TextStyle {
                family: ICON_FONT,
                size: side,
                weight: 400,
                align: TextAlign::Center,
            };
            glyph(p, PAUSED_MARK, mark, &style, fade(t.caution, pause_a));
        }
    }

    if frame.status_icon_alpha > 0.0
        && let Some(kind) = frame.outcome.and_then(GameHudOutcome::kind)
    {
        let a = frame.status_icon_alpha.clamp(0.0, 1.0);
        let side = px(ICON_DIP);
        let icon = RectF {
            left: (cx - side / 2.0).round(),
            top: (cy - side / 2.0).round(),
            right: (cx - side / 2.0).round() + side,
            bottom: (cy - side / 2.0).round() + side,
        };
        let (circle, glyph_str) = match kind {
            ToastKind::Done | ToastKind::Colour(_) | ToastKind::Pinned => {
                (palette.success, STATUS_CHECK)
            }
            ToastKind::Note => (palette.note, STATUS_INFO),
            ToastKind::Problem => (palette.caution, STATUS_EXCLAMATION),
        };
        let style = TextStyle {
            family: ICON_FONT,
            size: side,
            weight: 400,
            align: TextAlign::Center,
        };
        let paint_status = |p: &mut Painter<'_>| {
            p.text(STATUS_CIRCLE, icon, &style, circle);
            p.text(glyph_str, icon, &style, palette.on_status);
        };
        if a < 1.0 {
            p.opacity_within(icon.grow(2.0), a, paint_status);
        } else {
            paint_status(p);
        }
    }
}

/// Paints `"Recording"` and the stop shortcut keycaps (`keycap::SMALL`), laid out at their
/// full uncollapsed widths so morphing never squishes text or keycaps.
fn paint_start_content(
    p: &mut Painter<'_>,
    pill: RectF,
    metrics: &GameHudMetrics,
    frame: &GameHudFrame,
    shortcut_caps: &[String],
    dark: bool,
    palette: &StatusPalette,
) {
    let alpha = frame.start_content_alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }

    let scale = metrics.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let raise = px(TEXT_RAISE_DIP);
    let row_top = pill.top;
    let row_bottom = pill.top + metrics.pill_height;
    let text_left = pill.left + px(PAD_LEFT_DIP + ICON_DIP + GAP_DIP);
    let label_w = metrics.start_label_width.ceil();
    let label_rect = RectF {
        left: text_left,
        top: row_top - raise,
        right: text_left + label_w + px(2.0),
        bottom: row_bottom - raise,
    };

    let draw = |p: &mut Painter<'_>| {
        let style = text_style(scale);
        p.text(START_LABEL, label_rect, &style, palette.text);

        if !shortcut_caps.is_empty() {
            let k = &keycap::SMALL;
            let cap_h = px(k.height);
            let cap_top = (row_top + (metrics.pill_height - cap_h) / 2.0).round();
            let cap_gap = px(keycap::GAP);
            let mut x = text_left + label_w + px(CAPS_GAP_DIP);

            for (i, cap) in shortcut_caps.iter().enumerate() {
                let cap_w = metrics
                    .cap_widths
                    .get(i)
                    .copied()
                    .unwrap_or_else(|| keycap_width(p, cap, k, scale));
                let left = x.round();
                let cap_rect = RectF {
                    left,
                    top: cap_top,
                    right: (x + cap_w).round(),
                    bottom: cap_top + cap_h,
                };
                paint_keycap(p, cap, cap_rect, k, dark, scale);
                x += cap_w + cap_gap;
            }
        }
    };

    if alpha < 1.0 {
        let bounds = RectF {
            left: text_left,
            top: row_top - raise,
            right: pill.left + metrics.start_width,
            bottom: row_bottom,
        };
        p.opacity_within(bounds, alpha, draw);
    } else {
        draw(p);
    }
}

/// Paints the outcome pill's message text, laid out at its full measured width so it never
/// squishes while the pill finishes morphing.
fn paint_outcome_content(
    p: &mut Painter<'_>,
    pill: RectF,
    metrics: &GameHudMetrics,
    frame: &GameHudFrame,
    palette: &StatusPalette,
) {
    let alpha = frame.outcome_content_alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let Some(outcome) = frame.outcome else {
        return;
    };
    let Some(text) = outcome.text() else {
        return;
    };

    let scale = metrics.scale_percent;
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let raise = px(TEXT_RAISE_DIP);
    let text_left = pill.left + px(PAD_LEFT_DIP + ICON_DIP + GAP_DIP);
    let text_w = outcome
        .slot()
        .map_or(0.0, |i| metrics.outcome_text_widths[i].ceil());
    let text_rect = RectF {
        left: text_left,
        top: pill.top - raise,
        right: text_left + text_w + px(4.0),
        bottom: pill.top + metrics.pill_height - raise,
    };
    let style = text_style(scale);
    p.text(text, text_rect, &style, fade(palette.text, alpha));
}

/// Resting outcome pill frame at `opacity`.
fn outcome_rest_frame(
    metrics: &GameHudMetrics,
    outcome: GameHudOutcome,
    opacity: f32,
) -> GameHudFrame {
    GameHudFrame {
        pill_rect: metrics.outcome_rect(outcome),
        offset_y: 0.0,
        opacity,
        dot_alpha: 0.0,
        status_icon_alpha: 1.0,
        paused_blend: 0.0,
        icon_center_x_offset: metrics.expanded_icon_offset(),
        start_content_alpha: 0.0,
        outcome_content_alpha: 1.0,
        outcome: Some(outcome),
        morphing: false,
    }
}

/// Body text style at `scale_percent` (`UI_FONT`, `14 DIP` regular, matching `toast.rs`).
fn text_style(scale_percent: u32) -> TextStyle {
    TextStyle {
        family: UI_FONT,
        size: dip_to_px(TEXT_SIZE_DIP, scale_percent) as f32,
        weight: 400,
        align: TextAlign::Start,
    }
}

/// Measures single-line Body text width via DirectWrite, with a conservative fallback.
fn measure_body_width(text: &str, scale_percent: u32) -> f32 {
    let style = text_style(scale_percent);
    measure_width(text, &style).unwrap_or_else(|| {
        text.chars().count() as f32 * dip_to_px(TEXT_SIZE_DIP, scale_percent) as f32 * 0.55
    })
}

/// Measures one `keycap::SMALL` width via DirectWrite, matching `paint::keycap_width`.
fn measure_keycap_width(key: &str, scale_percent: u32) -> f32 {
    let k = &keycap::SMALL;
    let px = |dip: f32| dip_to_px(dip, scale_percent) as f32;
    let text_w = measure_width(key, &keycap_style(k, scale_percent))
        .unwrap_or_else(|| key.chars().count() as f32 * px(k.text) * 0.65);
    (text_w.ceil() + 2.0 * px(k.pad)).max(px(k.min_width))
}

/// Linear fraction of `elapsed` within `span`, clamped to `0.0..=1.0`.
fn share(elapsed: Duration, span: Duration) -> f32 {
    if span.is_zero() {
        return 1.0;
    }
    (elapsed.as_secs_f32() / span.as_secs_f32()).clamp(0.0, 1.0)
}

/// Linear interpolation from `a` to `b` at `t`.
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::renderer::{Backend, Renderer};

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    fn monitor_1080p() -> Rect {
        Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    }

    fn caps(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn indicator_full_lifecycle_and_zero_hz_holds_and_live() {
        let shortcut = caps(&["Win", "Shift", "R"]);
        let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
        let t0 = Instant::now();
        let mut clock = GameHudClock::new(true, true);

        assert_eq!(clock.phase(t0), GameHudPhase::Idle);
        assert!(clock.snapshot(&m, t0).is_none());
        assert!(!clock.needs_frame(t0));
        assert_eq!(clock.next_due(t0), None);
        assert!(!clock.is_gone(t0));

        // Start -> Enter (its 250 ms, in place and faded in after 83).
        clock.start(t0);
        assert_eq!(clock.phase(t0), GameHudPhase::Enter);
        assert!(clock.needs_frame(t0));
        assert_eq!(clock.next_due(t0), None);
        let f0 = clock.snapshot(&m, t0).unwrap();
        assert_eq!(f0.opacity, 0.0);
        assert!((f0.offset_y + m.enter_travel).abs() < 1e-4);
        assert_eq!(f0.pill_rect, m.start_rect());
        assert_eq!(f0.start_content_alpha, 1.0);

        let half = clock.snapshot(&m, t0 + ms(41)).unwrap();
        assert!((half.opacity - 0.5).abs() < 0.01, "{half:?}");
        let f_mid_enter = clock.snapshot(&m, t0 + ms(75)).unwrap();
        assert!(f_mid_enter.opacity > 0.85 && f_mid_enter.opacity < 1.0);
        // All there from the fade's end: no frames until the hold's end wakes it.
        assert!(clock.needs_frame(t0 + ms(82)) && !clock.needs_frame(t0 + ms(83)));
        assert_eq!(
            clock.snapshot(&m, t0 + ms(83)),
            clock.snapshot(&m, t0 + ENTER_DURATION)
        );
        assert_eq!(
            clock.next_due(t0 + ms(83)),
            Some(t0 + ENTER_DURATION + START_HOLD)
        );
        // The drop lands like the bars': aimed 5 DIPs past, in place by 70 ms at 60 and
        // 240 Hz, never back up, and still there while the fade goes on.
        assert_eq!(f_mid_enter.offset_y, 0.0);
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            let mut last = -m.enter_travel;
            let mut landed = None;
            for n in 0..=(hz as u32 / 6) {
                let y = clock.snapshot(&m, t0 + frame * n).unwrap().offset_y;
                assert!(y >= last && y <= 0.0, "{hz} Hz frame {n}: {last} then {y}");
                if y == 0.0 && landed.is_none() {
                    landed = Some(frame * n);
                }
                last = y;
            }
            assert!(
                landed.is_some_and(|d| d <= ms(70)),
                "{hz} Hz: in place at {landed:?}"
            );
        }

        // StartHold (250..1750 ms): 0 Hz static with exact wake-up timer.
        let t_hold = t0 + ms(250);
        assert_eq!(clock.phase(t_hold), GameHudPhase::StartHold);
        assert!(!clock.needs_frame(t_hold));
        assert_eq!(clock.next_due(t_hold), Some(t0 + ms(1750)));
        let f_hold = clock.snapshot(&m, t_hold).unwrap();
        assert_eq!(f_hold.opacity, 1.0);
        assert_eq!(f_hold.offset_y, 0.0);
        assert_eq!(f_hold.pill_rect, m.start_rect());

        // Collapse (1750..2000 ms): pill shrinks to 32x32, content fades over first 83 ms.
        let t_col = t0 + ms(1750);
        assert_eq!(clock.phase(t_col), GameHudPhase::Collapse);
        assert!(clock.needs_frame(t_col));
        let f_col_early = clock.snapshot(&m, t_col + ms(40)).unwrap();
        assert!(f_col_early.start_content_alpha > 0.0 && f_col_early.start_content_alpha < 1.0);
        assert!(f_col_early.morphing);
        let f_col_late = clock.snapshot(&m, t_col + ms(100)).unwrap();
        assert_eq!(f_col_late.start_content_alpha, 0.0);
        assert!(f_col_late.opacity < 1.0 && f_col_late.opacity > GAME_HUD_LIVE_OPACITY);

        // Live (>= 2000 ms): 0 Hz static 32x32 tile at 0.90 opacity with centered dot.
        let t_live = t0 + ms(2000);
        assert_eq!(clock.phase(t_live), GameHudPhase::Live);
        assert!(!clock.needs_frame(t_live));
        assert_eq!(clock.next_due(t_live), None);
        let f_live = clock.snapshot(&m, t_live).unwrap();
        assert_eq!(f_live.pill_rect, m.badge_rect());
        assert_eq!(f_live.pill_rect.right - f_live.pill_rect.left, 32.0);
        assert_eq!(f_live.pill_rect.bottom - f_live.pill_rect.top, 32.0);
        assert_eq!(f_live.icon_center_x_offset, 16.0);
        assert!((f_live.opacity - 0.90).abs() < 1e-5);
        assert!((f_live.opacity - GAME_HUD_LIVE_OPACITY).abs() < 1e-5);
        assert_eq!(f_live.dot_alpha, 1.0);
        assert_eq!(f_live.paused_blend, 0.0);
        assert!(!f_live.morphing);

        // Pause cross-fade in Live: animates for 83 ms, then returns to 0 Hz static.
        let t_pause = t_live + ms(500);
        clock.set_paused(true, t_pause);
        assert!(clock.needs_frame(t_pause + ms(30)));
        let f_p_mid = clock.snapshot(&m, t_pause + ms(30)).unwrap();
        assert!(f_p_mid.paused_blend > 0.0 && f_p_mid.paused_blend < 1.0);
        assert!(!clock.needs_frame(t_pause + ms(83)));
        assert_eq!(clock.next_due(t_pause + ms(83)), None);
        assert_eq!(
            clock.snapshot(&m, t_pause + ms(83)).unwrap().paused_blend,
            1.0
        );

        // Finish(Saved): morphs 250 ms -> FinishHold 1500 ms (0 Hz) -> Leave 167 ms -> Gone.
        let t_fin = t_pause + ms(200);
        clock.finish(GameHudOutcome::Saved, t_fin);
        assert_eq!(clock.phase(t_fin), GameHudPhase::FinishMorph);
        assert!(clock.needs_frame(t_fin));

        let f_m40 = clock.snapshot(&m, t_fin + ms(40)).unwrap();
        assert!(f_m40.dot_alpha > 0.0 && f_m40.dot_alpha < 1.0);
        assert!(f_m40.status_icon_alpha > 0.0 && f_m40.status_icon_alpha < 1.0);
        assert_eq!(f_m40.outcome_content_alpha, 0.0);
        assert!(f_m40.morphing);

        let f_m150 = clock.snapshot(&m, t_fin + ms(150)).unwrap();
        assert_eq!(f_m150.dot_alpha, 0.0);
        assert_eq!(f_m150.status_icon_alpha, 1.0);
        assert!(f_m150.outcome_content_alpha > 0.0 && f_m150.outcome_content_alpha < 1.0);

        let t_fin_hold = t_fin + ms(250);
        assert_eq!(clock.phase(t_fin_hold), GameHudPhase::FinishHold);
        assert!(!clock.needs_frame(t_fin_hold));
        assert_eq!(clock.next_due(t_fin_hold), Some(t_fin_hold + ms(1500)));
        let f_fin_hold = clock.snapshot(&m, t_fin_hold).unwrap();
        assert_eq!(f_fin_hold.pill_rect, m.outcome_rect(GameHudOutcome::Saved));
        assert_eq!(f_fin_hold.opacity, 1.0);
        assert_eq!(f_fin_hold.status_icon_alpha, 1.0);
        assert_eq!(f_fin_hold.outcome_content_alpha, 1.0);
        assert!(!f_fin_hold.morphing);

        let t_leave = t_fin_hold + ms(1500);
        assert_eq!(clock.phase(t_leave), GameHudPhase::Leave);
        assert!(clock.needs_frame(t_leave));
        let f_leave_mid = clock.snapshot(&m, t_leave + ms(83)).unwrap();
        assert!(f_leave_mid.opacity > 0.4 && f_leave_mid.opacity < 0.6);

        let t_gone = t_leave + ms(167);
        assert_eq!(clock.phase(t_gone), GameHudPhase::Gone);
        assert!(clock.is_gone(t_gone));
        assert!(!clock.needs_frame(t_gone));
        assert_eq!(clock.next_due(t_gone), None);
        assert!(clock.snapshot(&m, t_gone).is_none());
    }

    #[test]
    fn toast_only_mode_hides_during_live_and_reenters_on_finish() {
        let shortcut = caps(&["Alt", "F9"]);
        let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
        let t0 = Instant::now();
        let mut clock = GameHudClock::new(false, true);
        clock.start(t0);

        // StartHold ends at 1750 ms -> StartLeave for 167 ms -> HiddenLive at 1917 ms.
        assert_eq!(clock.phase(t0 + ms(1750)), GameHudPhase::StartLeave);
        assert!(clock.needs_frame(t0 + ms(1750)));
        let f_leaving = clock.snapshot(&m, t0 + ms(1833)).unwrap();
        assert!(f_leaving.opacity > 0.4 && f_leaving.opacity < 0.6);

        let t_hidden = t0 + ms(1917);
        assert_eq!(clock.phase(t_hidden), GameHudPhase::HiddenLive);
        assert!(!clock.is_gone(t_hidden));
        assert!(!clock.needs_frame(t_hidden));
        assert_eq!(clock.next_due(t_hidden), None);
        assert!(clock.snapshot(&m, t_hidden).is_none());

        // Pausing while hidden keeps the layer hidden at 0 Hz.
        clock.set_paused(true, t_hidden + ms(100));
        assert!(!clock.needs_frame(t_hidden + ms(110)));
        assert!(clock.snapshot(&m, t_hidden + ms(110)).is_none());

        // Finishing from HiddenLive enters cleanly like Toast (drop-in + linear fade).
        let t_fin = t_hidden + ms(1000);
        clock.finish(GameHudOutcome::Copied, t_fin);
        assert_eq!(clock.phase(t_fin), GameHudPhase::FinishEnter);
        assert!(clock.needs_frame(t_fin));
        let f_re0 = clock.snapshot(&m, t_fin).unwrap();
        assert_eq!(f_re0.opacity, 0.0);
        assert!((f_re0.offset_y + m.enter_travel).abs() < 1e-4);
        assert_eq!(f_re0.pill_rect, m.outcome_rect(GameHudOutcome::Copied));
        assert_eq!(f_re0.dot_alpha, 0.0);
        assert_eq!(f_re0.status_icon_alpha, 1.0);
        assert_eq!(f_re0.outcome_content_alpha, 1.0);

        let t_hold = t_fin + ms(250);
        assert_eq!(clock.phase(t_hold), GameHudPhase::FinishHold);
        assert!(!clock.needs_frame(t_hold));
        assert_eq!(clock.next_due(t_hold), Some(t_hold + ms(1500)));

        let t_gone = t_hold + ms(1500) + ms(167);
        assert!(clock.is_gone(t_gone));
        assert!(clock.snapshot(&m, t_gone).is_none());
    }

    #[test]
    fn early_finish_and_discarded_transitions() {
        let shortcut = caps(&["Win", "Shift", "R"]);
        let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
        let t0 = Instant::now();

        // Finished at any frame of the entrance (60 and 240 Hz): the morph starts from the
        // place and opacity shown, never from where the unlanded slide would be.
        for hz in [60u64, 240] {
            for n in 0..=hz as u32 / 4 {
                let mut c = GameHudClock::new(true, true);
                c.start(t0);
                let at = t0 + Duration::from_nanos(1_000_000_000 / hz) * n;
                let before = c.snapshot(&m, at).unwrap();
                c.finish(GameHudOutcome::Copied, at);
                let after = c.snapshot(&m, at).unwrap();
                assert!(
                    (after.offset_y - before.offset_y).abs() < 1e-3
                        && (after.opacity - before.opacity).abs() < 1e-3,
                    "{hz} Hz frame {n}: {before:?} then {after:?}"
                );
            }
        }

        // 1. Early finish(TooShort) mid-Enter -> morphs smoothly, holds 3000 ms.
        let mut c1 = GameHudClock::new(true, true);
        c1.start(t0);
        let t_early = t0 + ms(30);
        let before = c1.snapshot(&m, t_early).unwrap();
        c1.finish(GameHudOutcome::TooShort, t_early);
        assert_eq!(c1.phase(t_early), GameHudPhase::FinishMorph);
        let at_handover = c1.snapshot(&m, t_early).unwrap();
        assert!((at_handover.opacity - before.opacity).abs() < 1e-5);
        assert!((at_handover.offset_y - before.offset_y).abs() < 1e-4);
        assert_eq!(at_handover.pill_rect, before.pill_rect);
        // Settles to TooShort rect at 250 ms and holds 3000 ms (ToastKind::Note).
        let t_hold = t_early + ms(250);
        assert_eq!(c1.phase(t_hold), GameHudPhase::FinishHold);
        assert_eq!(c1.next_due(t_hold), Some(t_hold + ms(3000)));
        assert_eq!(
            c1.snapshot(&m, t_hold).unwrap().pill_rect,
            m.outcome_rect(GameHudOutcome::TooShort)
        );
        assert!(c1.is_gone(t_hold + ms(3000) + ms(167)));

        // 2. Discarded from Live -> fades straight out over 167 ms -> Gone.
        let mut c2 = GameHudClock::new(true, true);
        c2.start(t0);
        let t_disc = t0 + ms(2500);
        c2.finish(GameHudOutcome::Discarded, t_disc);
        assert_eq!(c2.phase(t_disc), GameHudPhase::Leave);
        let f_d0 = c2.snapshot(&m, t_disc).unwrap();
        assert!((f_d0.opacity - GAME_HUD_LIVE_OPACITY).abs() < 1e-5);
        assert_eq!(f_d0.pill_rect, m.badge_rect());
        assert!(c2.is_gone(t_disc + ms(167)));
        assert!(c2.snapshot(&m, t_disc + ms(167)).is_none());

        // 3. Discarded from HiddenLive -> immediately Gone.
        let mut c3 = GameHudClock::new(false, true);
        c3.start(t0);
        let t_hidden = t0 + ms(2200);
        assert_eq!(c3.phase(t_hidden), GameHudPhase::HiddenLive);
        c3.finish(GameHudOutcome::Discarded, t_hidden);
        assert!(c3.is_gone(t_hidden));
        assert!(!c3.needs_frame(t_hidden));
        assert!(c3.snapshot(&m, t_hidden).is_none());
    }

    #[test]
    fn reduced_motion_snaps_transitions_and_preserves_holds() {
        let shortcut = caps(&["Win", "Shift", "R"]);
        let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
        let t0 = Instant::now();

        // Indicator mode with animate = false.
        let mut c = GameHudClock::new(true, false);
        c.start(t0);
        assert_eq!(c.phase(t0), GameHudPhase::StartHold);
        assert!(!c.needs_frame(t0));
        assert_eq!(c.next_due(t0), Some(t0 + ms(1500)));
        let f_start = c.snapshot(&m, t0).unwrap();
        assert_eq!(f_start.opacity, 1.0);
        assert_eq!(f_start.offset_y, 0.0);
        assert_eq!(f_start.pill_rect, m.start_rect());

        // Snaps directly to Live at 1500 ms.
        assert_eq!(c.phase(t0 + ms(1500)), GameHudPhase::Live);
        assert!(!c.needs_frame(t0 + ms(1500)));
        assert_eq!(c.next_due(t0 + ms(1500)), None);
        let f_live = c.snapshot(&m, t0 + ms(1500)).unwrap();
        assert_eq!(f_live.pill_rect, m.badge_rect());
        assert!((f_live.opacity - GAME_HUD_LIVE_OPACITY).abs() < 1e-5);

        // Pause snaps immediately at 0 Hz.
        c.set_paused(true, t0 + ms(2000));
        assert!(!c.needs_frame(t0 + ms(2000)));
        assert_eq!(c.snapshot(&m, t0 + ms(2000)).unwrap().paused_blend, 1.0);

        // Finish(Stopped) holds exact 3000 ms then snaps to Gone.
        let t_fin = t0 + ms(3000);
        c.finish(GameHudOutcome::Stopped, t_fin);
        assert_eq!(c.phase(t_fin), GameHudPhase::FinishHold);
        assert!(!c.needs_frame(t_fin));
        assert_eq!(c.next_due(t_fin), Some(t_fin + ms(3000)));
        assert_eq!(
            c.snapshot(&m, t_fin).unwrap().pill_rect,
            m.outcome_rect(GameHudOutcome::Stopped)
        );
        assert!(c.is_gone(t_fin + ms(3000)));
        assert!(c.snapshot(&m, t_fin + ms(3000)).is_none());

        // Toast-only mode with animate = false snaps to HiddenLive at 1500 ms.
        let mut toast_only = GameHudClock::new(false, false);
        toast_only.start(t0);
        assert_eq!(toast_only.phase(t0 + ms(1499)), GameHudPhase::StartHold);
        assert_eq!(toast_only.phase(t0 + ms(1500)), GameHudPhase::HiddenLive);
        assert!(toast_only.snapshot(&m, t0 + ms(1500)).is_none());
    }

    #[test]
    fn top_right_pinning_invariant_at_100_and_150_dpi() {
        let shortcut = caps(&["Win", "Shift", "R"]);
        let monitors = [
            (
                100u32,
                Rect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
            ),
            (
                150u32,
                Rect {
                    left: 1920,
                    top: 100,
                    right: 5760,
                    bottom: 2260,
                },
            ),
        ];

        for (scale, mon) in monitors {
            let m = measure_game_hud(mon, scale, &shortcut);
            let inset = dip_to_px(GAME_HUD_INSET_DIP, scale);
            let shadow = dip_to_px(SHADOW_REACH_DIP, scale);
            let enter = dip_to_px(ENTER_TRAVEL_DIP, scale);
            let expected_badge = dip_to_px(32.0, scale) as f32;
            let expected_pill_h = dip_to_px(40.0, scale) as f32;

            // Fluent Mini-Bar proportions: 32x32 DIP tile, 40 DIP pill, 10 DIP drop-in.
            assert_eq!(m.badge_size, expected_badge, "scale={scale}");
            assert_eq!(m.pill_height, expected_pill_h, "scale={scale}");
            assert_eq!(m.enter_travel, enter as f32, "scale={scale}");
            let badge = m.badge_rect();
            assert_eq!(badge.right - badge.left, expected_badge, "scale={scale}");
            assert_eq!(badge.bottom - badge.top, expected_badge, "scale={scale}");

            // Screen-space anchor is pinned exactly 16 DIP from monitor top and right edges.
            assert_eq!(
                m.window_rect.left + m.anchor_right.round() as i32,
                mon.right - inset,
                "scale={scale}"
            );
            assert_eq!(
                m.window_rect.top + m.anchor_top.round() as i32,
                mon.top + inset,
                "scale={scale}"
            );
            // Window has full shadow + enter clearance on all sides.
            assert_eq!(m.anchor_top as i32, shadow + enter, "scale={scale}");
            assert_eq!(
                m.window_rect.right - (m.window_rect.left + m.anchor_right.round() as i32),
                shadow,
                "scale={scale}"
            );
            assert_eq!(
                m.window_rect.bottom
                    - (m.window_rect.top + m.anchor_top.round() as i32 + m.pill_height as i32),
                shadow,
                "scale={scale}"
            );

            // Sample every phase and confirm top-right corner stays pinned & inside window.
            let t0 = Instant::now();
            let mut clock = GameHudClock::new(true, true);
            clock.start(t0);
            for dt in [0, 80, 250, 1750, 1800, 1880, 2000] {
                let f = clock.snapshot(&m, t0 + ms(dt)).unwrap();
                assert!((f.pill_rect.right - m.anchor_right).abs() < 1e-4);
                assert!((f.pill_rect.top - m.anchor_top).abs() < 1e-4);
                assert!(f.pill_rect.left >= shadow as f32 - 1.0);
                assert!(f.pill_rect.top + f.offset_y >= shadow as f32 - 1.0);
            }
            let f_live = clock.snapshot(&m, t0 + ms(2000)).unwrap();
            assert_eq!(f_live.icon_center_x_offset, expected_badge / 2.0);

            let t_fin = t0 + ms(2200);
            clock.finish(GameHudOutcome::TooShort, t_fin);
            for dt in [0, 40, 120, 200, 250, 3250, 3330] {
                let f = clock.snapshot(&m, t_fin + ms(dt)).unwrap();
                assert!((f.pill_rect.right - m.anchor_right).abs() < 1e-4);
                assert!((f.pill_rect.top - m.anchor_top).abs() < 1e-4);
                assert!(f.pill_rect.left >= shadow as f32 - 1.0);
            }
        }
    }

    #[test]
    fn software_renderer_smoke_paint_start_live_and_saved_frames() {
        let shortcut = caps(&["Win", "Shift", "R"]);
        let m = measure_game_hud(monitor_1080p(), 100, &shortcut);
        let renderer = Renderer::new(Backend::Software).unwrap();
        let mut target = renderer.offscreen(m.window_size()).unwrap();
        let backdrop = Backdrop::new(0.0);

        let t0 = Instant::now();
        let mut clock = GameHudClock::new(true, true);
        clock.start(t0);

        let f_start = clock.snapshot(&m, t0 + ms(300)).unwrap();
        let f_collapse = clock.snapshot(&m, t0 + ms(1820)).unwrap();
        let f_live = clock.snapshot(&m, t0 + ms(2100)).unwrap();
        clock.set_paused(true, t0 + ms(2200));
        let f_paused = clock.snapshot(&m, t0 + ms(2400)).unwrap();
        clock.finish(GameHudOutcome::Saved, t0 + ms(2500));
        let f_saved = clock.snapshot(&m, t0 + ms(2800)).unwrap();
        let mut clock_short = GameHudClock::new(true, true);
        clock_short.start(t0);
        clock_short.finish(GameHudOutcome::TooShort, t0 + ms(2100));
        let f_too_short = clock_short.snapshot(&m, t0 + ms(2400)).unwrap();
        let mut clock_stopped = GameHudClock::new(true, true);
        clock_stopped.start(t0);
        clock_stopped.finish(GameHudOutcome::Stopped, t0 + ms(2100));
        let f_stopped = clock_stopped.snapshot(&m, t0 + ms(2400)).unwrap();

        let pixel_at = |bitmap: &snip_geometry::Bitmap, x: usize, y: usize| -> [u8; 4] {
            let idx = (y * bitmap.size.w as usize + x) * 4;
            [
                bitmap.bgra[idx],
                bitmap.bgra[idx + 1],
                bitmap.bgra[idx + 2],
                bitmap.bgra[idx + 3],
            ]
        };

        for (label, frame, dark) in [
            ("start_dark", f_start, true),
            ("start_light", f_start, false),
            ("collapse_dark", f_collapse, true),
            ("collapse_light", f_collapse, false),
            ("live_dark", f_live, true),
            ("live_light", f_live, false),
            ("paused_dark", f_paused, true),
            ("paused_light", f_paused, false),
            ("saved_dark", f_saved, true),
            ("saved_light", f_saved, false),
            ("too_short_dark", f_too_short, true),
            ("too_short_light", f_too_short, false),
            ("stopped_dark", f_stopped, true),
            ("stopped_light", f_stopped, false),
        ] {
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 0]);
            paint_game_hud_with(&mut p, &m, &frame, &shortcut, dark, &backdrop);
            p.finish().unwrap();

            let bitmap = target.read_back().unwrap();
            let painted_pixels = bitmap
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count();
            assert!(
                painted_pixels > 100,
                "{label}: expected painted HUD pixels, got {painted_pixels}"
            );

            // Verify theme surface tone and subtle top-edge elevation highlight rim on steady Start.
            if label == "start_dark" || label == "start_light" {
                let sample_x =
                    ((frame.pill_rect.left + frame.pill_rect.right) / 2.0).round() as usize;
                let rim_y = frame.pill_rect.top.round() as usize + 1;
                let body_y = frame.pill_rect.top.round() as usize + 4;
                let rim_px = pixel_at(&bitmap, sample_x, rim_y);
                let body_px = pixel_at(&bitmap, sample_x, body_y);
                if dark {
                    assert!(
                        body_px[2] < 0x60 && body_px[3] >= 0xe0,
                        "start_dark body pixel should be dark translucent Fluent surface: {body_px:?}"
                    );
                    assert!(
                        rim_px[2] > body_px[2],
                        "start_dark top rim should brighten over surface: rim={rim_px:?}, body={body_px:?}"
                    );
                } else {
                    assert!(
                        body_px[2] > 0xd0 && body_px[3] >= 0xe0,
                        "start_light body pixel should be light translucent Fluent surface: {body_px:?}"
                    );
                    assert!(
                        rim_px[2] >= body_px[2],
                        "start_light top rim should stay bright: rim={rim_px:?}, body={body_px:?}"
                    );
                }
            }
        }

        // Also exercise the convenience entry point `paint_game_hud` in both themes.
        for dark in [true, false] {
            let mut p = target.begin().unwrap();
            p.clear([0, 0, 0, 0]);
            paint_game_hud(&mut p, &m, &f_start, &shortcut, dark);
            p.finish().unwrap();
        }
    }
}
