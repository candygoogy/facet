//! The magnifier while selecting: a lens centred on the pixel it magnifies ([`snip_render::lens`]), in
//! Rectangle and Freeform modes (the recording zone and keyboard selection included), never
//! in Window or Full screen mode, over the bars, with a menu or flyout open, while the
//! whole selection moves or with the colour picker open. When it shows depends on the
//! setting ([`MagnifierMode`]):
//!
//! - *Ctrl* (the default): while Ctrl is held ([`CtrlHold`]): before the press at the
//!   pointer, while a selection is drawn at its moving corner, while a corner or edge is
//!   dragged at that corner or edge ([`moving_edge`]). A lone tap shows nothing: it shows
//!   after [`CTRL_HOLD`], or at once on a pointer move with Ctrl held; a key pressed with
//!   Ctrl (Ctrl+C, S, Z...) cancels it for that hold. Once a selection stands, Ctrl alone
//!   never shows it: Ctrl is then on its way to a
//!   shortcut, and Ctrl+C must never flash it; only a drag of a corner or edge shows it
//!   ([`State::ctrl_target`]). The first three times a drag rests for [`HINT_REST`]
//!   without it, "Hold Ctrl to look closer" shows beside the pointer.
//! - *Auto*: within a drag that counts, once the pointer slows down near its target, gone
//!   again when it speeds up ([`Pace`]).
//!
//! In both, an arrow key's nudge (`nudge.rs`), and an arrow of keyboard selection or on a
//! standing selection (`keyboard.rs`), shows it at once, for [`NUDGE_LINGER`] after the
//! last key. Its pixels are read from the frozen picture as each frame paints: nothing is
//! read back, and a move repaints only where it was and where it is.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use snip_geometry::{Handle, Layout, Mode, Point, Rect, Region};
use snip_settings::MagnifierMode;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::misclick::press_starts_selection;
use super::{Activation, HINT_SHOWS, LOUPE_TIMER, Press, State, over_controls};
use crate::late_latch::LatchTimer;

/// How long Ctrl is held before the lens shows, unless the pointer moves first: a tap, or
/// Ctrl on its way to a shortcut, shows nothing.
pub(super) const CTRL_HOLD: Duration = Duration::from_millis(90);
/// How long the lens stays after an arrow key's nudge, or an arrow of keyboard selection.
pub(super) const NUDGE_LINGER: Duration = Duration::from_millis(800);
/// How long a drag rests before the hint about Ctrl shows.
pub(super) const HINT_REST: Duration = Duration::from_millis(350);
/// The hint about Ctrl, in the tooltip's look beside the pointer.
pub(super) const CTRL_HINT: &str = "Hold Ctrl to look closer";
/// How many times the hint shows in all (`[screenshots] magnifier_hint_shown`); never
/// again once Ctrl has shown the lens.
pub(super) const HINT_TIMES: u8 = 3;
/// How often Ctrl is read again while it is held over an overlay without the focus
/// ([`Activation::Unfocused`]), which gets no key messages: its release hides the lens.
const UNFOCUSED_CTRL_POLL: Duration = Duration::from_millis(50);

/// Under this speed the pointer is slow: it is placing an edge, not travelling. In DIPs a
/// second, so a monitor's scale does not change the feel. 250 DIP/s is 2 DIP a report of a
/// 125 Hz mouse: a hand homing in on a pixel moves slower than that, a hand on its way
/// anywhere much faster.
pub(super) const SLOW_DIP_S: f32 = 250.0;
/// Over this net speed the magnifier goes again, once the pointer has also travelled
/// [`ESCAPE_DIP`] from where it settled. Well above [`SLOW_DIP_S`] (hysteresis): the small
/// corrections of a hand near its target never make it flicker.
pub(super) const FAST_DIP_S: f32 = 800.0;
/// How long the pointer stays under [`SLOW_DIP_S`] before the magnifier shows: with
/// [`SLOW_SPAN`] (32 ms) a hand decelerating onto a target gets the lens within ~140 ms,
/// while a brief slow moment on a quick drag shows nothing.
pub(super) const DWELL: Duration = Duration::from_millis(110);
/// How long the pointer rests with no move messages after moving fast before the magnifier
/// shows: long enough that a quick sweep ending in a stop-and-release (~80 ms) never
/// flashes the lens, short enough that an intentional pause still shows it promptly.
pub(super) const REST_DWELL: Duration = Duration::from_millis(130);
/// Path-length speed is measured over this span to detect slowing: 4 reports of a 125 Hz
/// mouse, so one late or coalesced move does not read as a jump, while a finite window
/// clears fast sweeps within 32 ms with no long exponential tail.
const SLOW_SPAN: Duration = Duration::from_millis(32);
/// Net-displacement speed is measured over this longer span to hide the lens: 6 reports of
/// a 125 Hz mouse, so back-and-forth jitter near a target cancels out and a brief twitch
/// cannot hide it, while sustained travel hides it within ~32–48 ms.
const FAST_SPAN: Duration = Duration::from_millis(48);
/// Once shown, the pointer must move at least this far in DIPs from where it settled (or
/// last moved slowly) before fast travel hides the lens: about an eighth of the 160 DIP
/// lens, so small corrections around a target pixel never toggle it.
pub(super) const ESCAPE_DIP: f32 = 20.0;
/// Gaps longer than this between two consecutive moves (3 missed reports of a 125 Hz mouse)
/// mean the pointer was resting at the older position rather than gliding between them, so
/// window cutoffs inside the gap hold the older position instead of interpolating.
const PAUSE_GAP: Duration = Duration::from_millis(24);
/// Spans shorter than this give no speed (moves handled together, after a busy moment).
const SPAN_MIN: Duration = Duration::from_millis(1);
/// Cap on buffered positions: covers [`FAST_SPAN`] even on a 1000 Hz mouse while bounding
/// memory if move messages arrive in a burst.
const KEEP: usize = 128;

/// When a [`Pace`] reads settled: once the pointer's path speed over [`SLOW_SPAN`] has
/// stayed under `slow_dip_s` for `dwell`, or once it has rested for `rest`; and when it
/// stops: net speed over `fast_dip_s` ([`ESCAPE_DIP`] away).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PaceTune {
    /// DIPs a second.
    pub(super) slow_dip_s: f32,
    pub(super) dwell: Duration,
    pub(super) rest: Duration,
    /// DIPs a second.
    pub(super) fast_dip_s: f32,
}

impl PaceTune {
    /// The lens's measure: [`SLOW_DIP_S`], [`DWELL`], [`REST_DWELL`], [`FAST_DIP_S`].
    pub(super) const SETTLE: PaceTune = PaceTune {
        slow_dip_s: SLOW_DIP_S,
        dwell: DWELL,
        rest: REST_DWELL,
        fast_dip_s: FAST_DIP_S,
    };
}

impl Default for PaceTune {
    fn default() -> PaceTune {
        PaceTune::SETTLE
    }
}

/// A pointer position, when it came, and its distance from the previous one.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(test, derive(PartialEq))]
struct Sample {
    at: Point,
    time: Instant,
    /// Distance in DIPs from the previous sample (0.0 for the first).
    step_dip: f32,
}

/// Whether the magnifier shows, by the pointer's speed during a drag: hidden while it moves
/// fast; shown once its path speed over [`SLOW_SPAN`] stays under [`SLOW_DIP_S`] for
/// [`DWELL`], or once it rests for [`REST_DWELL`] (the overlay's timer looks again then, as
/// no move comes while the mouse rests); hidden again once it has left [`ESCAPE_DIP`] from
/// where it settled at a net speed over [`FAST_DIP_S`] across [`FAST_SPAN`]. Between the
/// two speeds it stays as it is. A pure function of the samples and the times it is given.
/// Those four values are its [`PaceTune`], the lens's unless set ([`Pace::set_tune`]).
#[derive(Debug, Default)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Pace {
    /// The latest positions, oldest first, keeping one anchor at or before `now - FAST_SPAN`.
    samples: VecDeque<Sample>,
    /// Latest index in `samples` with `time <= now - SLOW_SPAN`, maintained in O(1) amortized.
    slow_anchor: usize,
    /// Since when the pointer has been under [`SLOW_DIP_S`]; `None` while it is not.
    slow_since: Option<Instant>,
    /// Where the pointer settled (or last moved slowly) while the lens is shown, for
    /// [`ESCAPE_DIP`] distance hysteresis.
    settled_at: Option<Point>,
    shown: bool,
    tune: PaceTune,
}

impl Pace {
    /// Whether the magnifier shows.
    pub(super) fn shown(&self) -> bool {
        self.shown
    }

    /// From now on it reads settled by `tune`; what it reads now stays.
    pub(super) fn set_tune(&mut self, tune: PaceTune) {
        self.tune = tune;
    }

    /// Makes room for every position it keeps, once, so no later sample allocates: the
    /// buffer then works as a fixed ring of [`KEEP`] positions.
    pub(super) fn reserve(&mut self) {
        self.samples
            .reserve(KEEP.saturating_sub(self.samples.len()));
    }

    /// The pointer at `at` (physical pixels, on a monitor at `scale_percent`) at `now`.
    pub(super) fn sample(&mut self, at: Point, scale_percent: u32, now: Instant) {
        let step_dip = self
            .samples
            .back()
            .map_or(0.0, |prev| dist_dip(prev.at, at, scale_percent));
        if self.samples.len() == KEEP {
            self.samples.pop_front();
            self.slow_anchor = self.slow_anchor.saturating_sub(1);
        }
        self.samples.push_back(Sample {
            at,
            time: now,
            step_dip,
        });
        // Keep one sample at or before `now - FAST_SPAN` as the window's left anchor, and
        // drop anything strictly older than that anchor.
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|second| now.saturating_duration_since(second.time) >= FAST_SPAN)
        {
            self.samples.pop_front();
            self.slow_anchor = self.slow_anchor.saturating_sub(1);
        }
        if self.shown {
            let anchor = *self.settled_at.get_or_insert(at);
            let escaped = dist_dip(anchor, at, scale_percent) >= ESCAPE_DIP;
            if escaped
                && self
                    .net_speed(FAST_SPAN, scale_percent, now)
                    .is_some_and(|v| v > self.tune.fast_dip_s)
            {
                self.shown = false;
                self.slow_since = None;
                self.settled_at = None;
            } else if self
                .path_speed(SLOW_SPAN, now)
                .is_some_and(|v| v < self.tune.slow_dip_s)
            {
                self.settled_at = Some(at);
            }
        } else {
            match self.path_speed(SLOW_SPAN, now) {
                Some(v) if v < self.tune.slow_dip_s => {
                    self.slow_since.get_or_insert(now);
                }
                Some(_) => self.slow_since = None,
                None => {}
            }
            self.tick(now);
        }
    }

    /// The time is `now`, with no move since the last sample: true when the magnifier shows
    /// from now on.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        if self.due().is_some_and(|due| now >= due) {
            self.shown = true;
            self.settled_at = self.samples.back().map(|s| s.at);
            return true;
        }
        false
    }

    /// When the magnifier shows if the pointer rests from its last sample on; `None` once
    /// it shows, or before any sample.
    pub(super) fn due(&self) -> Option<Instant> {
        if self.shown {
            return None;
        }
        if let Some(since) = self.slow_since {
            return Some(since + self.tune.dwell);
        }
        self.samples.back().map(|s| s.time + self.tune.rest)
    }

    /// The positions it keeps, oldest first.
    #[cfg(test)]
    pub(super) fn points(&self) -> Vec<Point> {
        self.samples.iter().map(|s| s.at).collect()
    }

    /// When the pointer last moved (its last sample); `None` before any.
    pub(super) fn last(&self) -> Option<Instant> {
        self.samples.back().map(|s| s.time)
    }

    /// Forgets everything: the next sample starts afresh, read as not settled (a cursor
    /// trap's moves were no hand's). The tune stays.
    pub(super) fn forget(&mut self) {
        self.samples.clear();
        self.slow_anchor = 0;
        self.slow_since = None;
        self.settled_at = None;
        self.shown = false;
    }

    /// Clears the slow-dwell state before a drag counts (or while the whole selection
    /// moves), keeping the pointer's recent positions so speed is known as soon as the
    /// drag counts.
    pub(super) fn disarm(&mut self) {
        self.shown = false;
        self.slow_since = None;
        self.settled_at = None;
    }

    /// An arrow key nudged the pointer: slow by definition, the magnifier shows at once.
    /// The positions so far are forgotten, so the nudge's own move reads as no speed.
    pub(super) fn nudge(&mut self) {
        self.samples.clear();
        self.slow_anchor = 0;
        self.slow_since = None;
        self.settled_at = None;
        self.shown = true;
    }

    /// Path-length speed in DIPs a second over the last `span` ending at `now`; `None`
    /// with fewer than two positions or too short a span.
    fn path_speed(&mut self, span: Duration, now: Instant) -> Option<f32> {
        let first = self.samples.front()?;
        if self.samples.len() < 2 {
            return None;
        }
        let elapsed = now.saturating_duration_since(first.time);
        if elapsed < SPAN_MIN {
            return None;
        }
        if elapsed <= span {
            // Summed in `f32` in order: a running `f64` total rounds differently and
            // can flip a decision at a threshold.
            let path: f32 = self.samples.iter().skip(1).map(|s| s.step_dip).sum();
            return Some(path / elapsed.as_secs_f32());
        }
        let cutoff = now.checked_sub(span)?;
        if self
            .samples
            .get(self.slow_anchor)
            .is_none_or(|s| s.time > cutoff)
        {
            self.slow_anchor = 0;
            if self.samples.front()?.time > cutoff {
                return None;
            }
        }
        while self
            .samples
            .get(self.slow_anchor + 1)
            .is_some_and(|s| s.time <= cutoff)
        {
            self.slow_anchor += 1;
        }
        let before = self.samples.get(self.slow_anchor)?;
        let after = self.samples.get(self.slow_anchor + 1)?;
        let seg_dt = after.time.saturating_duration_since(before.time);
        let first_part = if seg_dt > PAUSE_GAP || seg_dt.is_zero() {
            after.step_dip
        } else {
            let inside = after.time.saturating_duration_since(cutoff);
            after.step_dip * (inside.as_secs_f32() / seg_dt.as_secs_f32())
        };
        let rest: f32 = self
            .samples
            .iter()
            .skip(self.slow_anchor + 2)
            .map(|s| s.step_dip)
            .sum();
        Some((first_part + rest) / span.as_secs_f32())
    }

    /// Net-displacement speed in DIPs a second over the last `span` ending at `now`, using
    /// `scale_percent`; `None` with fewer than two positions or too short a span.
    fn net_speed(&self, span: Duration, scale_percent: u32, now: Instant) -> Option<f32> {
        let first = self.samples.front()?;
        let last = self.samples.back()?;
        if self.samples.len() < 2 {
            return None;
        }
        let elapsed = now.saturating_duration_since(first.time);
        if elapsed < SPAN_MIN {
            return None;
        }
        if elapsed <= span {
            return Some(dist_dip(first.at, last.at, scale_percent) / elapsed.as_secs_f32());
        }
        let cutoff = now.checked_sub(span)?;
        let anchor = if self.samples.get(1).is_some_and(|s| s.time > cutoff) {
            0
        } else {
            self.samples.iter().rposition(|s| s.time <= cutoff)?
        };
        let before = self.samples.get(anchor)?;
        let after = self.samples.get(anchor + 1)?;
        let seg_dt = after.time.saturating_duration_since(before.time);
        let (sx, sy) = if seg_dt > PAUSE_GAP || seg_dt.is_zero() {
            (before.at.x as f32, before.at.y as f32)
        } else {
            let inside = after.time.saturating_duration_since(cutoff);
            let frac = inside.as_secs_f32() / seg_dt.as_secs_f32();
            (
                after.at.x as f32 - (after.at.x - before.at.x) as f32 * frac,
                after.at.y as f32 - (after.at.y - before.at.y) as f32 * frac,
            )
        };
        let scale = scale_percent.max(1) as f32 / 100.0;
        let dx = f64::from(last.at.x as f32 - sx);
        let dy = f64::from(last.at.y as f32 - sy);
        let dist = (dx * dx + dy * dy).sqrt() as f32 / scale;
        Some(dist / span.as_secs_f32())
    }
}

/// Straight-line distance between `a` and `b` (physical pixels) in DIPs at `scale_percent`.
#[inline]
fn dist_dip(a: Point, b: Point, scale_percent: u32) -> f32 {
    let dx = f64::from(b.x) - f64::from(a.x);
    let dy = f64::from(b.y) - f64::from(a.y);
    let scale = scale_percent.max(1) as f32 / 100.0;
    (dx * dx + dy * dy).sqrt() as f32 / scale
}

/// Ctrl as the lens reads it: held, since when, and whether it shows the lens.
/// A pure function of the events and times it is given.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CtrlHold {
    held: bool,
    /// When this hold began.
    since: Option<Instant>,
    /// Another key was pressed with it, before it showed the lens: this hold shows nothing.
    chorded: bool,
    /// This hold shows the lens (after [`CTRL_HOLD`], or a move).
    shown: bool,
}

impl CtrlHold {
    /// Ctrl as the overlay opens: held (`down`) for the shortcut that opened it, perhaps;
    /// such a hold shows nothing, as one that went with a shortcut.
    pub(super) fn opened(down: bool, now: Instant) -> CtrlHold {
        CtrlHold {
            held: down,
            since: down.then_some(now),
            chorded: down,
            shown: false,
        }
    }

    /// Ctrl went down (`true`) or up at `now`, by a key message or read again
    /// ([`State::sync_ctrl`]); an auto-repeat changes nothing. True when it changed.
    pub(super) fn set(&mut self, down: bool, now: Instant) -> bool {
        if down == self.held {
            return false;
        }
        *self = if down {
            CtrlHold {
                held: true,
                since: Some(now),
                chorded: false,
                shown: false,
            }
        } else {
            CtrlHold::default()
        };
        true
    }

    /// Another key was pressed with Ctrl: a lens not shown yet stays hidden for this hold.
    pub(super) fn chord(&mut self) {
        if self.held && !self.shown {
            self.chorded = true;
        }
    }

    /// The pointer moved with Ctrl held: the lens shows at once. True when it begins to.
    pub(super) fn moved(&mut self) -> bool {
        if !self.held || self.chorded || self.shown {
            return false;
        }
        self.shown = true;
        true
    }

    /// The time is `now`: the lens shows once Ctrl has been held for [`CTRL_HOLD`]. True
    /// when it begins to.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        if self.due().is_some_and(|due| now >= due) {
            self.shown = true;
            return true;
        }
        false
    }

    /// When the lens shows if Ctrl stays held; `None` when it shows already or will not.
    pub(super) fn due(&self) -> Option<Instant> {
        if !self.held || self.chorded || self.shown {
            return None;
        }
        self.since.map(|t| t + CTRL_HOLD)
    }

    /// Whether this hold shows the lens.
    pub(super) fn shown(&self) -> bool {
        self.shown
    }

    /// Whether Ctrl is held.
    pub(super) fn held(&self) -> bool {
        self.held
    }
}

/// The corner of keyboard selection's rectangle its arrows move: the whole rectangle (the
/// top-left pixel, where it is placed) or, with Shift, its bottom-right pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum KeyCorner {
    #[default]
    TopLeft,
    BottomRight,
}

impl State {
    /// Where the lens shows now; `None` where it does not ([`State::lens_at_time`]).
    pub(super) fn lens_at(&self) -> Option<Point> {
        self.lens_at_time(Instant::now())
    }

    /// Where the lens shows at `now`, by the setting: with *Ctrl*, while Ctrl shows it;
    /// with *Auto*, while the pointer's pace does during a drag that counts; with either,
    /// for [`NUDGE_LINGER`] after an arrow key. `None` where it does not show.
    pub(super) fn lens_at_time(&self, now: Instant) -> Option<Point> {
        let s = self.session.as_ref()?;
        let nudged = s.nudged_until.is_some_and(|until| now < until);
        match self.selection_magnifier {
            MagnifierMode::Off => None,
            MagnifierMode::Ctrl if nudged => self.lens_target(),
            MagnifierMode::Ctrl if s.ctrl.shown() => self.ctrl_target(),
            MagnifierMode::Ctrl => None,
            MagnifierMode::Auto if nudged => self.lens_target(),
            MagnifierMode::Auto => self.paced_target().filter(|_| s.loupe_pace.shown()),
        }
    }

    /// Where the lens would show, whatever the setting: during keyboard selection, or with
    /// no button held on a standing rectangle, the corner the arrows move; during a press
    /// of the selection, the corner or edge that moves (none while the whole selection
    /// moves); with nothing selected and no button held, the pointer's pixel, where a press
    /// starts a selection. Only in Rectangle and Freeform modes, never with the colour picker
    /// open, a menu or flyout open, or over the bars.
    pub(super) fn lens_target(&self) -> Option<Point> {
        let s = self.session.as_ref()?;
        if s.is_picker()
            || !matches!(s.selection.mode(), Mode::Rectangle | Mode::Freeform)
            || s.bar.menu_open()
            || s.markup.flyout.is_some()
        {
            return None;
        }
        let keyed = match s.press {
            None => s.selection.arrow_rect(),
            Some(_) => s.selection.keyboard_rect(),
        };
        if let Some(r) = keyed {
            return Some(match s.keyboard_corner {
                KeyCorner::TopLeft => Point {
                    x: r.left,
                    y: r.top,
                },
                KeyCorner::BottomRight => Point {
                    x: r.right.saturating_sub(1),
                    y: r.bottom.saturating_sub(1),
                },
            });
        }
        match s.press {
            Some(Press::Selection) => self.dragged_at(),
            // A standing freeform shape: the arrows do not move it.
            None if s.selection.region().is_some() => None,
            None => {
                let p = s.lens_pointer?;
                if over_controls(s, p) {
                    return None;
                }
                press_starts_selection(s, p).then(|| on_desktop(p, &self.layout))
            }
            Some(_) => None,
        }
    }

    /// Where Ctrl shows the lens ([`State::lens_target`]), and the slow pointer with it:
    /// with nothing selected yet, while a selection is drawn, while a corner or edge of a
    /// standing one is dragged. With a selection standing and no button held, nowhere: Ctrl
    /// alone is then on its way to a shortcut (Ctrl+C, S, Z...) and never flashes it.
    pub(super) fn ctrl_target(&self) -> Option<Point> {
        let s = self.session.as_ref()?;
        if s.selection.region().is_some() && s.press != Some(Press::Selection) {
            return None;
        }
        self.lens_target()
    }

    /// During a press of the selection: the corner or edge that moves, wherever on its
    /// handle the pointer grabbed it; the pointer's pixel while a new selection is drawn;
    /// `None` while the whole selection moves (`moving_edge` of the body).
    fn dragged_at(&self) -> Option<Point> {
        let s = self.session.as_ref()?;
        match s.selection.adjusting() {
            Some(handle) => {
                let Some(Region::Rect(r)) = s.selection.region() else {
                    return None;
                };
                moving_edge(handle, *r, s.selection.pointer()?)
            }
            None => s.selection.pointer().map(|p| on_desktop(p, &self.layout)),
        }
    }

    /// Where the lens shows at the pointer's pace (*Auto*), whatever the speed: only while
    /// a drag of the selection counts ([`snip_geometry::Selection::drag_counts`]), drawing
    /// a new selection or resizing the one shown: never for a click, a drag short of the
    /// minimum size, or while the whole selection moves.
    fn paced_target(&self) -> Option<Point> {
        let s = self.session.as_ref()?;
        if s.press != Some(Press::Selection) || !s.selection.drag_counts() {
            return None;
        }
        self.lens_target()
    }

    /// The hint about Ctrl is due at this time, if the drag rests till then: *Ctrl* only,
    /// while it has shown fewer than [`HINT_TIMES`] times and not yet in this capture,
    /// during a drag that counts where the lens could show and does not, with no other hint
    /// shown.
    fn hint_due(&self) -> Option<Instant> {
        let s = self.session.as_ref()?;
        if self.selection_magnifier != MagnifierMode::Ctrl
            || self.magnifier_hint_shown >= HINT_TIMES
            || s.ctrl_hint_shown
            || s.hint.is_some()
            || s.ctrl.shown()
            || self.paced_target().is_none()
        {
            return None;
        }
        s.loupe_pace.last().map(|t| t + HINT_REST)
    }
}

/// Keep an earlier wake-up. A move can push the deadline out many times per frame.
pub(super) fn schedule_lens(armed: &mut Option<Instant>, due: Instant, arm: impl FnOnce() -> bool) {
    if armed.is_some_and(|set| set <= due) {
        return;
    }
    // If both clocks failed, the next move must be able to try again.
    *armed = arm().then_some(due);
}

impl State {
    /// A move to `p`, the pointer's last position for the lens: during a press of the
    /// selection the pace takes it (*Auto* shows the lens by it, *Ctrl* its hint), and the
    /// lens's timer is set for what comes next. With Ctrl held, a move shows the lens at
    /// once.
    pub(super) fn pace_loupe(&mut self, p: Point) {
        if self.selection_magnifier == MagnifierMode::Off {
            return;
        }
        let now = self.move_at.unwrap_or_else(Instant::now);
        let scale = self.layout.nearest(p).scale_percent;
        let paced = self.paced_target().is_some();
        let warped = self.move_warped;
        let Some(s) = &mut self.session else { return };
        let moved = s.lens_pointer != Some(p);
        s.lens_pointer = Some(p);
        if s.press == Some(Press::Selection) {
            // A game's snap-back of the pointer is no move of the hand.
            if !warped {
                s.loupe_pace.sample(p, scale, now);
            }
            if !paced {
                s.loupe_pace.disarm();
            }
        }
        // Ctrl begins to show the lens, or showed it where it could not show (over a bar)
        // and the hint's end is still to be recorded.
        let newly = moved && s.ctrl.moved();
        if newly || (s.ctrl.shown() && self.magnifier_hint_shown < HINT_TIMES) {
            self.ctrl_showed();
        }
        self.arm_lens_timer(now);
    }

    /// A press of the selection at `p`: its drag's pace starts there.
    pub(super) fn start_loupe_pace(&mut self, p: Point) {
        let scale = self.layout.nearest(p).scale_percent;
        let on = self.selection_magnifier != MagnifierMode::Off;
        let Some(s) = &mut self.session else { return };
        s.loupe_pace.forget();
        s.lens_pointer = Some(p);
        if on {
            s.loupe_pace.sample(p, scale, Instant::now());
        }
    }

    /// An arrow key nudged the pointer to `to`, or moved keyboard selection: the lens shows
    /// at once and stays [`NUDGE_LINGER`] after it (*Auto*'s pace shows it from then on, as
    /// a slow pointer).
    pub(super) fn lens_nudged(&mut self, to: Option<Point>) {
        if self.selection_magnifier == MagnifierMode::Off {
            return;
        }
        let now = Instant::now();
        let Some(s) = &mut self.session else { return };
        s.nudged_until = Some(now + NUDGE_LINGER);
        if let Some(p) = to {
            s.lens_pointer = Some(p);
        }
        if s.press == Some(Press::Selection) {
            s.loupe_pace.nudge();
        }
        self.arm_lens_timer(now);
        self.redraw();
    }

    /// Ctrl went down (`true`) or up, by its key message. The hint about Ctrl fades out as
    /// it is pressed (any other key hides a hint at once).
    pub(super) fn on_ctrl(&mut self, down: bool) {
        if down {
            if !self.mouse_ctrl && !self.key_from_hook {
                self.hold_zone_shortcut();
            }
            self.drag_ended();
        } else if let Some(s) = &mut self.session {
            s.zones.ctrl_at = None;
        }
        // The hook forwards Ctrl with each key but never its release: only a Ctrl the
        // overlay's own messages report counts as held by hand.
        if !self.key_from_hook {
            self.mouse_ctrl = down;
        }
        self.set_ctrl(down, Instant::now());
        self.refresh_magnetic_drag();
        // A stationary Ctrl hold keeps the painted zone until a command or a move.
        self.refresh_zone();
    }

    /// Reads Ctrl again ([`State::ctrl_now`]): a release while the overlay had no key
    /// messages (a focus loss, or no focus at all) is never seen otherwise.
    pub(super) fn sync_ctrl(&mut self) {
        self.sync_ctrl_from(super::Taker::Input);
    }

    fn sync_ctrl_from(&mut self, taker: super::Taker) {
        if self.selection_magnifier == MagnifierMode::Off || self.session.is_none() {
            return;
        }
        let down = (self.ctrl_now)();
        self.set_ctrl_from(down, Instant::now(), taker);
    }

    pub(super) fn set_ctrl(&mut self, down: bool, now: Instant) {
        self.set_ctrl_from(down, now, super::Taker::Input);
    }

    fn set_ctrl_from(&mut self, down: bool, now: Instant, taker: super::Taker) {
        if self.selection_magnifier == MagnifierMode::Off {
            return;
        }
        let Some(s) = &mut self.session else { return };
        if !s.ctrl.set(down, now) {
            return;
        }
        self.arm_lens_timer(now);
        self.redraw_from(taker);
    }

    /// Another key was pressed with Ctrl (a shortcut): no lens for this hold.
    pub(super) fn ctrl_chord(&mut self) {
        if let Some(s) = &mut self.session {
            s.ctrl.chord();
        }
    }

    /// Ctrl began to show the lens: in *Ctrl* mode, where it shows, the hint about it is
    /// done with for good (its count becomes [`HINT_TIMES`], for Core to write) and fades out
    /// if it shows.
    fn ctrl_showed(&mut self) -> bool {
        self.ctrl_showed_from(super::Taker::Input)
    }

    fn ctrl_showed_from(&mut self, taker: super::Taker) -> bool {
        if self.selection_magnifier != MagnifierMode::Ctrl || self.ctrl_target().is_none() {
            return false;
        }
        if self.magnifier_hint_shown < HINT_TIMES {
            self.magnifier_hint_shown = HINT_TIMES;
            self.magnifier_hint_changed = Some(HINT_TIMES);
        }
        let ours = self.session.as_ref().is_some_and(|s| {
            s.hint
                .as_ref()
                .is_some_and(|(t, _)| t.text.as_ref() == CTRL_HINT)
        });
        if ours {
            self.end_hint_from(true, taker);
        }
        self.redraw_from(taker);
        true
    }

    /// Ctrl+wheel (`delta` in Windows' wheel units, up positive) while the lens shows:
    /// its zoom steps through x4, x6 and x10, one step per notch, remembered while Facet
    /// runs. False when the lens does not show (the wheel is not the overlay's then).
    pub(super) fn lens_wheel(&mut self, delta: i32) -> bool {
        /// One notch of a wheel (Windows' `WHEEL_DELTA`).
        const NOTCH: i32 = 120;
        let Some(at) = self.lens_at() else {
            return false;
        };
        let scale = self.layout.nearest(at).scale_percent;
        let now = Instant::now();
        let Some(s) = &mut self.session else {
            return false;
        };
        // A smooth wheel reports parts of a notch: they add up, and a turn back starts over.
        if (s.wheel_part > 0) != (delta > 0) {
            s.wheel_part = 0;
        }
        s.wheel_part += delta;
        let mut zoom = s.lens.zoom();
        while s.wheel_part.abs() >= NOTCH {
            zoom = zoom.step(s.wheel_part > 0);
            s.wheel_part -= NOTCH * s.wheel_part.signum();
        }
        if zoom != s.lens.zoom() {
            s.lens.set_zoom(zoom, scale, now);
            self.lens_zoom = zoom;
            self.redraw();
        }
        true
    }

    /// Sets the lens's clock ([`State::lens_clock`], or [`LOUPE_TIMER`] without one) for
    /// the lens's next moment ([`State::lens_due`]), unless it is set for that or earlier
    /// already (it then fires early and is set again, [`State::on_lens_clock`]): so a move
    /// only moves the deadline in memory, and a drag's or a hover's moves do not set it
    /// again and again. The clock fires at the moment itself, and the frame it brings
    /// presents at once ([`State::redraw`]): the compositor shows it at its first frame
    /// after the moment.
    pub(super) fn arm_lens_timer(&mut self, now: Instant) {
        let Some(due) = self.lens_due(now) else {
            return;
        };
        let Some(s) = &mut self.session else { return };
        schedule_lens(&mut s.lens_timer, due, || {
            // It needs no window: a test that gives the overlay one reads it.
            if let Some(clock) = &mut self.lens_clock {
                clock.arm(due);
                if clock.armed().is_some() {
                    return true;
                }
            }
            if self.test_mode {
                return true;
            }
            let ms = u32::try_from(due.saturating_duration_since(now).as_millis())
                .unwrap_or(u32::MAX)
                .max(1);
            self.windows.first().is_some_and(|first| {
                // SAFETY: our own window. No callback, so WM_TIMER is posted to it.
                // Setting it again replaces it.
                unsafe { SetTimer(Some(first.hwnd), LOUPE_TIMER, ms, None) != 0 }
            })
        });
    }

    /// When something about the lens is next due at `now`: *Auto*'s pace showing it after a
    /// rest, Ctrl's hold showing it, a nudge's linger ending, the hint about Ctrl showing,
    /// or Ctrl read again over an overlay without the focus; or the hint about the wheel
    /// over zones showing ([`State::zones_hint_due`]), a zone lighting under a pointer
    /// that came to rest ([`State::zones_light_due`]), or a held step up to a parent
    /// lighting ([`State::zones_hold_due`]). `None` for nothing.
    pub(super) fn lens_due(&self, now: Instant) -> Option<Instant> {
        let s = self.session.as_ref()?;
        let paced = match self.selection_magnifier {
            MagnifierMode::Auto if self.paced_target().is_some() => s.loupe_pace.due(),
            _ => None,
        };
        let ctrl = s.ctrl.due();
        let linger = s.nudged_until.filter(|until| *until > now);
        let poll = (s.ctrl.held() && s.activation == Activation::Unfocused)
            .then_some(now + UNFOCUSED_CTRL_POLL);
        [
            paced,
            ctrl,
            linger,
            self.hint_due(),
            poll,
            self.zones_hint_due(),
            self.zones_light_due(),
            self.zones_hold_due(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The lens's clock while it is set, to wait on ([`State::arm_lens_timer`]).
    pub(super) fn lens_clock_wait(&self) -> Option<HANDLE> {
        self.lens_clock
            .as_ref()
            .filter(|c| c.armed().is_some())
            .map(LatchTimer::handle)
    }

    /// The lens's clock signalled at `now` (the loop's wait took the signal): the lens's
    /// moment ([`State::lens_moment`]).
    pub(super) fn on_lens_clock(&mut self, now: Instant) {
        if let Some(clock) = &mut self.lens_clock {
            clock.fired();
        }
        self.lens_moment(now);
    }

    /// [`LOUPE_TIMER`] at `now`, where the lens has no clock: the lens's moment
    /// ([`State::lens_moment`]).
    pub(super) fn on_loupe_timer(&mut self, now: Instant) {
        if let Some(first) = self.windows.first() {
            // SAFETY: our own window; killing a timer it does not have fails harmlessly.
            let _ = unsafe { KillTimer(Some(first.hwnd), LOUPE_TIMER) };
        }
        self.lens_moment(now);
    }

    /// The lens's clock (or [`LOUPE_TIMER`]) at `now`: the pace, Ctrl's hold, a nudge's
    /// linger, the hint about Ctrl and the zones' light look again; the frame shows the
    /// lens as it is now, and the clock is set for what comes next.
    fn lens_moment(&mut self, now: Instant) {
        let unfocused = self
            .session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused && s.ctrl.held());
        if unfocused {
            self.sync_ctrl_from(super::Taker::Timer);
        }
        let paced = self.paced_target().is_some();
        let lens_before = self.lens_at_time(now);
        let Some(s) = &mut self.session else { return };
        s.lens_timer = None;
        let mut need_redraw = false;
        if paced && self.selection_magnifier == MagnifierMode::Auto {
            need_redraw |= s.loupe_pace.tick(now);
        }
        if s.nudged_until.is_some_and(|until| now >= until) {
            s.nudged_until = None;
            need_redraw = true;
        }
        if s.ctrl.tick(now) && self.ctrl_showed_from(super::Taker::Timer) {
            need_redraw = false;
        }
        if self.lens_at_time(now) != lens_before {
            need_redraw = true;
        }
        if self.hint_due().is_some_and(|due| now >= due)
            && self.show_ctrl_hint_from(super::Taker::Timer)
        {
            need_redraw = false;
        }
        if self.zones_light_due().is_some_and(|due| now >= due) {
            need_redraw |= self.settle_zone(now);
        }
        if self.zones_hold_due().is_some_and(|due| now >= due) {
            need_redraw |= self.end_step_up_hold(now);
        }
        if self.zones_hint_due().is_some_and(|due| now >= due)
            && self.show_zones_hint_from(super::Taker::Timer)
        {
            need_redraw = false;
        }
        if need_redraw {
            self.redraw_timer();
        }
        self.arm_lens_timer(now);
    }

    /// The hint about Ctrl shows beside the pointer, once in this capture; its count goes
    /// up by one, for Core to write.
    fn show_ctrl_hint_from(&mut self, taker: super::Taker) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        let Some(p) = s.selection.pointer() else {
            return false;
        };
        s.ctrl_hint_shown = true;
        self.magnifier_hint_shown = self.magnifier_hint_shown.saturating_add(1);
        self.magnifier_hint_changed = Some(self.magnifier_hint_shown);
        self.show_hint_from(CTRL_HINT.into(), p, HINT_SHOWS, taker)
    }

    /// The hint about Ctrl, if it shows, fades out: Ctrl was pressed, or the drag it was
    /// about ended.
    pub(super) fn drag_ended(&mut self) {
        let ours = self.session.as_ref().is_some_and(|s| {
            s.hint
                .as_ref()
                .is_some_and(|(t, _)| t.text.as_ref() == CTRL_HINT)
        });
        if ours {
            self.end_hint(true);
        }
    }
}
/// The pixel of `r` (right and bottom exclusive) that a drag of `handle` moves, the pointer
/// at `p`: a corner's own pixel; on an edge, the pixel of that edge nearest the pointer.
/// `None` for [`Handle::Body`].
pub(super) fn moving_edge(handle: Handle, r: Rect, p: Point) -> Option<Point> {
    let (last_x, last_y) = (r.right.saturating_sub(1), r.bottom.saturating_sub(1));
    let x = match handle {
        Handle::W | Handle::NW | Handle::SW => r.left,
        Handle::E | Handle::NE | Handle::SE => last_x,
        Handle::N | Handle::S => p.x.min(last_x).max(r.left),
        Handle::Body => return None,
    };
    let y = match handle {
        Handle::N | Handle::NW | Handle::NE => r.top,
        Handle::S | Handle::SW | Handle::SE => last_y,
        _ => p.y.min(last_y).max(r.top),
    };
    Some(Point { x, y })
}

/// `p` moved to the nearest pixel of the virtual desktop: where a drag's corner stops.
fn on_desktop(p: Point, layout: &Layout) -> Point {
    let vb = layout.virtual_bounds();
    Point {
        x: p.x.min(vb.right.saturating_sub(1)).max(vb.left),
        y: p.y.min(vb.bottom.saturating_sub(1)).max(vb.top),
    }
}

/// What the magnifier reads for the pointer at `at`: its pixel in the frozen picture of
/// the whole desktop, counted from the desktop's top-left (physical pixels).
pub(super) fn readout(at: Point, layout: &Layout) -> Point {
    let vb = layout.virtual_bounds();
    Point {
        x: at.x - vb.left,
        y: at.y - vb.top,
    }
}
