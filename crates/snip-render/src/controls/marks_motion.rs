//! The selection's marks in motion. The overlay shows two things, kept apart: the truth,
//! what a click or a release captures ([`Selection`]), which changes in the step the pointer
//! changes it and is never eased; and the marks, which tell the eye and may move. Nothing
//! here is read back: hit-testing and the capture use the selection alone.
//!
//! In Window mode the thin solid line over the window under the pointer flies there on a
//! [`Spring`], and the light (the dim's hole, the compositor's bands) flies with it as one
//! piece: both are the spring's rectangle at the same moment, on whole pixels. A highlight
//! that shows where there was none lights its window while its line closes in: the light comes
//! in with the line's fade, and goes with it where it was ([`LightFade`]: the compositor fades
//! a cover of dim over the light, so no frame is painted for it). A highlight that comes
//! back while the last one still fades where it went takes that one on: the same line flies
//! to the window from where it is, its opacity turning back from where it got to, and the
//! light with it, so neither shows twice and nothing fades in beside what fades out. A
//! click opens that line into the selection's dashes, which take one step clockwise, while
//! the handles grow out of the corners; a drag's release takes the same step. What goes
//! fades where it was. A drag, a resize and a nudge are never eased. With Windows'
//! "Animation effects" off, every mark is where the truth is at once.

use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use snip_geometry::design::motion as table;
use snip_geometry::{Rect, RectF, Region, Selection, dip_to_px};

use super::motion::{CLOSE, TOOLBAR_SLIDE, popup_slide};
use crate::easing::{CubicCurve, CubicPiece, decelerate};

/// How long a mark takes to fade in or out, linear; the handles' opacity as they grow, and
/// the dashes closing back into the line when the selection is started over (decelerate).
pub const MARKS_FADE: Duration = Duration::from_millis(table::FASTER_MS);
/// How long the handles take to grow out of the corners, the line to open into dashes and
/// a freeform shape's inside to light up, on decelerate.
pub const MARKS_GROW: Duration = Duration::from_millis(table::FAST_MS);
/// How long the dashes take for their one step after a click or a release, on Windows'
/// popup curve ([`popup_slide`]).
const DASH_STEP: Duration = TOOLBAR_SLIDE;
/// How far outside the window the line starts when a highlight shows where there was none,
/// in DIPs: it closes in on the window as it fades in.
const APPEAR_DIP: f32 = 6.0;
/// The push a spring's edge gets towards a new target, as a share of `ω × distance` a
/// second: the first frame already moves (about 10 % of the way at 240 Hz, with
/// [`table::SPRING_PER_S`] at 48).
const KICK: f32 = 0.5;
/// A spring is seated once every edge is this close to its target, in pixels, and moves
/// less than this far in `1 / ω` seconds.
const SEATED_PX: f32 = 0.5;
/// How far past its target each moving edge of a [`Spring`] aims, in pixels: it stops on
/// the target, which it reaches still moving at some `ω × LAND_PX` a second (about 0.8
/// pixel a refresh at 240 Hz). Drawn on whole pixels, an edge that eased all the way in took its
/// last 1-pixel step some 6 refreshes (25 ms) after the one before, a tick into place; aimed
/// 4 pixels past, its last steps come at most 2 refreshes apart. The path is the same but
/// for the last few pixels, which it covers some 40 ms sooner.
const LAND_PX: f32 = 4.0;

/// Four edges of a rectangle, each on its own critically damped spring of natural frequency
/// `ω` ([`table::SPRING_PER_S`]), worked out in closed form at any moment: the same path at
/// 60, 144 or 240 frames a second. On a new target each edge gets a push towards it of
/// `ω × distance ÷ 2`, added to the speed it has, so a turn in flight keeps its speed; its
/// speed towards the target is then capped at `ω × distance`, so it never passes the target.
/// Each edge aims [`LAND_PX`] past its target and stops on it, so it lands at a steady pace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    omega: f32,
    /// Where each edge was at `since` (left, top, right, bottom), in pixels.
    from: [f32; 4],
    /// How fast each edge moved at `since`, in pixels a second.
    speed: [f32; 4],
    /// Where each edge goes.
    to: [f32; 4],
    /// Where each edge aims: [`LAND_PX`] past `to` on its way, `to` for an edge that stays.
    aim: [f32; 4],
    since: Instant,
}

impl Spring {
    /// A spring of natural frequency `omega` a second at rest at `at` from `now`.
    pub fn new(omega: f32, at: RectF, now: Instant) -> Spring {
        let edges = edges(at);
        Spring {
            omega,
            from: edges,
            speed: [0.0; 4],
            to: edges,
            aim: edges,
            since: now,
        }
    }

    /// Sends it to `to` from `now`, from where it is and with the speed it has.
    pub fn retarget(&mut self, to: RectF, now: Instant) {
        let seated = self.seated(now);
        let to = edges(to);
        for i in 0..4 {
            let (mut x, mut v) = self.edge(i, now);
            if seated {
                (x, v) = (self.to[i], 0.0);
            }
            let d = to[i] - x;
            // Keep momentum when continuing toward the new target, but zero opposing
            // velocity on mid-flight reversals so fast Window-mode sweeps turn immediately
            // instead of continuing away from the hovered window for a refresh or two.
            if v * d < 0.0 {
                v = 0.0;
            }
            let aim = if d == 0.0 {
                to[i]
            } else {
                to[i] + LAND_PX.copysign(d)
            };
            let d = aim - x;
            let most = self.omega * d.abs();
            v += KICK * self.omega * d;
            v = if d >= 0.0 { v.min(most) } else { v.max(-most) };
            self.from[i] = x;
            self.speed[i] = v;
            self.aim[i] = aim;
        }
        self.to = to;
        self.since = now;
    }

    /// Where it is at `now`: on its target once seated.
    pub fn at(&self, now: Instant) -> RectF {
        if self.seated(now) {
            return rect(self.to);
        }
        rect([0, 1, 2, 3].map(|i| self.edge(i, now).0))
    }

    /// Where it goes.
    pub fn target(&self) -> RectF {
        rect(self.to)
    }

    /// Whether it has come to rest on its target by `now`.
    pub fn seated(&self, now: Instant) -> bool {
        (0..4).all(|i| {
            let (x, v) = self.edge(i, now);
            (x - self.to[i]).abs() <= SEATED_PX && v.abs() <= SEATED_PX * self.omega
        })
    }

    /// Edge `i`'s place and speed at `now`: at rest on its target once it got there.
    fn edge(&self, i: usize, now: Instant) -> (f32, f32) {
        let t = now.saturating_duration_since(self.since).as_secs_f32();
        let w = self.omega;
        let (to, aim) = (self.to[i], self.aim[i]);
        let c1 = self.from[i] - aim;
        let c2 = self.speed[i] + w * c1;
        let e = (-w * t).exp();
        let x = aim + (c1 + c2 * t) * e;
        let v = (c2 - w * (c1 + c2 * t)) * e;
        // It nears its aim without passing it, so it reaches its target once and stops there,
        // from half a pixel before: where it is drawn on whole pixels already.
        if aim != to && (x - to) * (aim - to).signum() >= -SEATED_PX {
            return (to, 0.0);
        }
        (x, v)
    }
}

fn edges(r: RectF) -> [f32; 4] {
    [r.left, r.top, r.right, r.bottom]
}

/// `r` on whole pixels: the line and the light are drawn there, so the dim's four bands
/// meet with no seam and the line lies on the light's edge.
fn on_pixels(r: RectF) -> RectF {
    rect(edges(r).map(f32::round))
}

/// `r`, already on whole pixels, as a [`Rect`].
fn whole(r: RectF) -> Rect {
    Rect {
        left: r.left as i32,
        top: r.top as i32,
        right: r.right as i32,
        bottom: r.bottom as i32,
    }
}

fn rect(e: [f32; 4]) -> RectF {
    RectF {
        left: e[0],
        top: e[1],
        right: e[2],
        bottom: e[3],
    }
}

/// What the selection shows the truth as.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Truth {
    None,
    /// The window under the pointer in Window mode, or the zone lit in Rectangle mode.
    Hover(Rect),
    /// A rectangle being dragged.
    Drag(Rect),
    /// A selected rectangle.
    Selected(Rect),
    /// A freeform shape being drawn.
    Drawing,
    /// A selected freeform shape.
    Shape,
}

impl Truth {
    /// In the order the overlay paints them.
    fn of(s: &Selection) -> Truth {
        match s.region() {
            Some(Region::Rect(r)) => Truth::Selected(*r),
            Some(Region::Path(_)) => Truth::Shape,
            None => {
                if let Some(r) = s.dragging_rect() {
                    Truth::Drag(r)
                } else if s.drawing_points().is_some() {
                    Truth::Drawing
                } else if let Some(r) = s.hover_rect() {
                    Truth::Hover(r)
                } else {
                    Truth::None
                }
            }
        }
    }
}

/// Marks that went and fade out where they were ([`MARKS_FADE`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MarksGhost {
    /// The line over a window, by its outer edge, where it was.
    Line(RectF),
    /// A selection's corner brackets and side handles; its outline went on as the line.
    Handles(Rect),
    /// A whole selection: its dashed outline and its handles.
    Selection(Rect),
}

impl MarksGhost {
    /// The outer edge of the marks.
    pub fn rect(&self) -> RectF {
        match self {
            MarksGhost::Line(r) => *r,
            MarksGhost::Handles(r) | MarksGhost::Selection(r) => RectF::from(*r),
        }
    }
}

/// The light (the dim's hole) over the window under the pointer coming in or going, with the
/// line's fade: a cover of the dim, laid over the light, whose opacity the compositor runs
/// from `from` to `to`, linear over [`MARKS_FADE`] for the whole way
/// ([`crate::Layers::show_light_cover`]). Coming in, the hole opens at once under a cover at
/// 1.0 that fades to 0.0; going, the hole stays open under a cover that fades from 0.0 to
/// 1.0, then the dim closes on the same picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightFade {
    /// Where the cover lies, in virtual-desktop pixels: the light, on whole pixels.
    pub rect: Rect,
    /// Its opacity at the moment the marks were sampled at (for a picture painted whole;
    /// the compositor runs its own).
    pub opacity: f32,
    /// Its opacity when the fade began.
    pub from: f32,
    /// Its opacity at the end: 0.0 when the light comes in, 1.0 when it goes.
    pub to: f32,
    /// When the fade began; a new fade has a new one.
    pub since: Instant,
}

impl LightFade {
    /// How long it takes: [`MARKS_FADE`] for the whole way from one end to the other.
    pub fn length(&self) -> Duration {
        light_length(self.from, self.to)
    }

    /// Whether the light goes (the cover fades to 1.0, then the dim closes).
    pub fn goes(&self) -> bool {
        self.to > self.from
    }
}

fn light_length(from: f32, to: f32) -> Duration {
    MARKS_FADE.mul_f32((to - from).abs().min(1.0))
}

/// The line over a window that went with nothing else to show, while it fades where it is:
/// a highlight that comes back meanwhile takes it on ([`SelectionAnimations`]).
#[derive(Debug, Clone, Copy)]
struct Gone {
    /// The line as it went: at rest where the marks' ghost of it fades, or the entrance the
    /// compositor goes on running under its fade.
    line: Spring,
    /// Its opacity as it went.
    opacity: f32,
    since: Instant,
}

impl Gone {
    /// Its opacity at `now`, falling at the rate of [`MARKS_FADE`] for the whole way;
    /// `None` once it is gone.
    fn opacity(&self, now: Instant) -> Option<f32> {
        let fallen =
            now.saturating_duration_since(self.since).as_secs_f32() / MARKS_FADE.as_secs_f32();
        Some(self.opacity - fallen).filter(|o| *o > 0.0)
    }
}

/// A fade of the light under way ([`SelectionAnimations`]).
#[derive(Debug, Clone, Copy, PartialEq)]
struct LightRun {
    /// Where a light that goes stays while it fades; `None`: the light coming in, which
    /// follows the light where it is.
    at: Option<Rect>,
    from: f32,
    to: f32,
    since: Instant,
}

impl LightRun {
    fn opacity(&self, now: Instant) -> f32 {
        let length = light_length(self.from, self.to).as_secs_f32();
        let t = now.saturating_duration_since(self.since).as_secs_f32();
        let k = if length > 0.0 {
            (t / length).min(1.0)
        } else {
            1.0
        };
        self.from + (self.to - self.from) * k
    }

    fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= light_length(self.from, self.to)
    }
}

/// The selection's marks at one moment while they move ([`SelectionAnimations::motion`]).
/// [`SelectionMotion::SETTLED`] paints them where the truth is, in full.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionMotion {
    /// Where the line over the window under the pointer is while it flies there, by its
    /// outer edge, on whole pixels; `None`: on the window.
    pub line: Option<RectF>,
    /// Where the light (the dim's hole) over the window under the pointer is while it flies
    /// there with the line: the line's rectangle, but while a highlight appears (the light
    /// is on its window at once); `None`: on the window.
    pub light: Option<Rect>,
    /// The line's opacity while it fades in; `None`: opaque.
    pub line_fade: Option<f32>,
    /// The outline's gaps while they open or close, as a share of the selection's gap
    /// (0.0: a solid line, 1.0: the selection's dashes); `None`: solid over a window,
    /// dashed otherwise.
    pub gap: Option<f32>,
    /// How far the dashes have stepped clockwise, as a share of one dash and gap, while
    /// they step; `None`: at rest.
    pub step: Option<f32>,
    /// The handles while they come in: how far they have grown and their opacity, each
    /// 0.0 to 1.0; `None`: in full.
    pub handles: Option<(f32, f32)>,
    /// The size label's opacity while it fades in; `None`: opaque.
    pub label_fade: Option<f32>,
    /// Marks that went and still fade out, and their opacity.
    pub ghost: Option<(MarksGhost, f32)>,
    /// A freeform shape that was just closed: how far the closing stretch has been drawn
    /// from its last point to its first, and how far its inside has lit up, each 0.0 to
    /// 1.0; `None`: closed and lit.
    pub closing: Option<(f32, f32)>,
    /// The line over the window under the pointer, coming in, is on the compositor's
    /// highlight layer ([`SelectionAnimations::compositor_line`]): the marks leave it out.
    pub line_on_compositor: bool,
    /// The light coming in or going, on the compositor; `None`: as the truth is.
    pub light_fade: Option<LightFade>,
}

impl SelectionMotion {
    /// The marks where the truth is.
    pub const SETTLED: SelectionMotion = SelectionMotion {
        line: None,
        light: None,
        line_fade: None,
        gap: None,
        step: None,
        handles: None,
        label_fade: None,
        ghost: None,
        closing: None,
        line_on_compositor: false,
        light_fade: None,
    };

    /// Everything but the line's place and the ghost, by their bits: what decides how the
    /// marks look where they are.
    /// The size label's fade is left out: it goes with the label.
    pub(crate) fn look(&self) -> [u32; 7] {
        let bits = |v: Option<f32>| v.map_or(u32::MAX, f32::to_bits);
        [
            bits(self.line_fade),
            bits(self.gap),
            bits(self.step),
            bits(self.handles.map(|h| h.0)),
            bits(self.handles.map(|h| h.1)),
            bits(self.closing.map(|c| c.0)),
            bits(self.closing.map(|c| c.1)),
        ]
    }

    /// Hashes everything into `h`, for a frame's key.
    pub fn hash_into(&self, h: &mut impl Hasher) {
        self.look().hash(h);
        self.line_on_compositor.hash(h);
        self.label_fade.map(f32::to_bits).hash(h);
        self.line.map(|r| edges(r).map(f32::to_bits)).hash(h);
        self.light.hash(h);
        // Not its opacity: the compositor runs it, frames do not.
        self.light_fade.map(|f| (f.rect, f.since)).hash(h);
        self.ghost
            .map(|(g, o)| {
                let kind = match g {
                    MarksGhost::Line(_) => 0u8,
                    MarksGhost::Handles(_) => 1,
                    MarksGhost::Selection(_) => 2,
                };
                (kind, edges(g.rect()).map(f32::to_bits), o.to_bits())
            })
            .hash(h);
    }
}

/// The running animations of the selection's marks. Tell it the selection before each frame
/// ([`SelectionAnimations::update`]), then paint [`SelectionAnimations::motion`].
#[derive(Debug, Clone)]
pub struct SelectionAnimations {
    enabled: bool,
    omega: f32,
    truth: Truth,
    /// The line over the window under the pointer, while there is one.
    line: Option<Spring>,
    /// When the line began to fade in, after no window was under the pointer.
    line_in: Option<Instant>,
    /// Whether the line closes in on the window it appeared over: the light is on that
    /// window already. Until the line flies to another.
    appearing: bool,
    /// When the selection's dashes began to close back into the line (started over).
    closing: Option<Instant>,
    /// When a rectangle was selected, and whether by a click on a window (its line opens
    /// into dashes).
    commit: Option<(Instant, bool)>,
    /// When the size label first showed.
    label_in: Option<Instant>,
    /// Marks that went, and when.
    ghost: Option<(MarksGhost, Instant)>,
    /// When a freeform shape was closed.
    closed: Option<Instant>,
    /// Whether a line coming in where there was none goes to the compositor
    /// ([`SelectionAnimations::set_compositor`]).
    compositor: bool,
    /// The window the line came in over, while the compositor runs its entrance and holds
    /// it there ([`SelectionAnimations::compositor_line`]).
    on_compositor: Option<Rect>,
    /// The line held on the compositor that went, leaving there
    /// ([`SelectionAnimations::compositor_leave`]).
    left_compositor: Option<LineLeave>,
    /// Whether the light comes in and goes with the line's fade
    /// ([`SelectionAnimations::set_light_fade`]).
    fade_light: bool,
    /// The light's fade under way.
    light_run: Option<LightRun>,
    /// The line that went with nothing else to show, until anything else shows.
    gone: Option<Gone>,
    /// Whether a highlight that comes back takes that line on
    /// ([`SelectionAnimations::set_fly_on`]).
    fly_on: bool,
}

impl SelectionAnimations {
    /// The marks' animations; `enabled` is Windows' "Animation effects" setting.
    pub fn new(enabled: bool) -> SelectionAnimations {
        SelectionAnimations {
            enabled,
            omega: table::SPRING_PER_S,
            truth: Truth::None,
            line: None,
            line_in: None,
            appearing: false,
            closing: None,
            commit: None,
            label_in: None,
            ghost: None,
            closed: None,
            compositor: false,
            on_compositor: None,
            left_compositor: None,
            fade_light: true,
            light_run: None,
            gone: None,
            fly_on: true,
        }
    }

    /// With `on` (the default), a highlight that comes back while the last one still fades
    /// where it went takes that one on: its line flies on to the window from where it is,
    /// at the opacity it has, and the light with it. Off, the one fades out where it is
    /// while the other comes in as from nothing.
    pub fn set_fly_on(&mut self, on: bool) {
        self.fly_on = on;
    }

    /// With `on` (the default), the light comes in and goes with the line's fade
    /// ([`LightFade`]); off, it opens and closes at once.
    pub fn set_light_fade(&mut self, on: bool) {
        self.fade_light = on;
        if !on {
            self.light_run = None;
        }
    }

    /// With `on`, a line that comes in where there was none (fading in and closing in on
    /// its window) is the compositor's to animate and hold: painted once at its final look
    /// on the highlight layer, which fades and scales it by itself
    /// ([`SelectionAnimations::compositor_line`]). A line held there that goes with nothing
    /// else to show leaves there ([`SelectionAnimations::compositor_leave`]); once the
    /// selection shows anything else, the marks take the line back where it got to, as if
    /// they had drawn it all along.
    pub fn set_compositor(&mut self, on: bool) {
        self.compositor = on;
        if !on {
            self.on_compositor = None;
        }
    }

    /// The window the line came in over and when, while the compositor animates and holds
    /// it ([`SelectionAnimations::set_compositor`]).
    pub fn compositor_line(&self) -> Option<(Rect, Instant)> {
        match (self.on_compositor, self.truth, self.line_in) {
            (Some(r), Truth::Hover(h), Some(since)) if r == h => Some((r, since)),
            _ => None,
        }
    }

    /// The selection is `selection` at `now`, at the bar's `scale_percent`: the marks set
    /// off after any change of what it shows.
    pub fn update(&mut self, selection: &Selection, scale_percent: u32, now: Instant) {
        self.show(Truth::of(selection), scale_percent, now);
    }

    /// The line held on the compositor that went with nothing else to show: where it was,
    /// when it came in and when it went. The compositor fades it out where it is, with the
    /// light's cover, on the same clock ([`line_leave`]); the marks draw no ghost of it.
    /// `None` again once a highlight that came back took that line on: the marks draw it
    /// from then, and it goes from the compositor in the same frame.
    pub fn compositor_leave(&self) -> Option<LineLeave> {
        self.left_compositor
    }

    /// The selection shows `to` from `now`.
    fn show(&mut self, to: Truth, scale_percent: u32, now: Instant) {
        let from = self.truth;
        if to == from {
            return;
        }
        self.truth = to;
        // What goes fades where it is.
        let goes = matches!(to, Truth::None | Truth::Drag(_) | Truth::Drawing);
        // A line the compositor holds that goes leaves there; anything else to show: the
        // marks take the line back from the compositor, from where its entrance got to (its
        // spring and its fade run on the same clock).
        let held = self.on_compositor.take();
        if let (Truth::Hover(r), Some(came_in)) = (from, self.line_in)
            && goes
            && held == Some(r)
        {
            self.left_compositor = Some(LineLeave {
                rect: r,
                came_in,
                since: now,
            });
        }
        if !self.enabled {
            return;
        }
        // The line that went, taken on by a highlight that comes back while it still fades
        // (with the light's fade, which it turns back with).
        let back = self
            .gone
            .take()
            .filter(|_| {
                self.fly_on
                    && self.fade_light
                    && matches!((from, to), (Truth::None, Truth::Hover(_)))
            })
            .and_then(|g| g.opacity(now).map(|opacity| (g.line, opacity)));
        self.fade_the_light(from, to, back.is_some(), now);
        match from {
            Truth::Hover(r) if goes && held == Some(r) => {
                if let (Truth::None, Some(came_in)) = (to, self.line_in) {
                    self.gone = Some(Gone {
                        line: self
                            .line
                            .unwrap_or_else(|| Spring::new(self.omega, RectF::from(r), now)),
                        opacity: line_opacity(came_in, now),
                        since: now,
                    });
                }
            }
            Truth::Hover(r) if goes => {
                let at = self.line.map_or(RectF::from(r), |s| on_pixels(s.at(now)));
                self.ghost = Some((MarksGhost::Line(at), now));
                if to == Truth::None {
                    self.gone = Some(Gone {
                        line: Spring::new(self.omega, at, now),
                        opacity: 1.0,
                        since: now,
                    });
                }
            }
            Truth::Selected(s) if goes => self.ghost = Some((MarksGhost::Selection(s), now)),
            _ => {}
        }
        if !matches!(to, Truth::Hover(_)) {
            self.line = None;
            self.line_in = None;
            self.closing = None;
        }
        self.appearing = false;
        // A highlight back while the last one still fades where it went: that line flies on
        // to the window, from where it is and at the opacity it has, which rises again; the
        // marks draw it from this frame, whichever layer it left on.
        if let (Some((mut line, opacity)), Truth::Hover(r)) = (back, to) {
            line.retarget(RectF::from(r), now);
            self.line = Some(line);
            self.line_in = Some(
                now.checked_sub(MARKS_FADE.mul_f32(opacity.min(1.0)))
                    .unwrap_or(now),
            );
            self.closing = None;
            if matches!(self.ghost, Some((MarksGhost::Line(_), _))) {
                self.ghost = None;
            }
            self.left_compositor = None;
            return;
        }
        match (from, to) {
            // Window to window: the line flies on from where it is.
            (Truth::Hover(_), Truth::Hover(r)) => match &mut self.line {
                Some(line) => line.retarget(RectF::from(r), now),
                None => self.line = Some(Spring::new(self.omega, RectF::from(r), now)),
            },
            // Started over over a window: the handles fade, the dashes close back into
            // the line and it flies to the window.
            (Truth::Selected(s), Truth::Hover(r)) => {
                self.ghost = Some((MarksGhost::Handles(s), now));
                self.closing = Some(now);
                self.line_in = None;
                let mut line = Spring::new(self.omega, RectF::from(s), now);
                line.retarget(RectF::from(r), now);
                self.line = Some(line);
            }
            // A highlight where there was none: it fades in and closes in on the window.
            (_, Truth::Hover(r)) => {
                let out = dip_to_px(APPEAR_DIP, scale_percent) as f32;
                let mut line = Spring::new(self.omega, RectF::from(r).grow(out), now);
                line.retarget(RectF::from(r), now);
                self.line = Some(line);
                self.line_in = Some(now);
                self.appearing = true;
                self.closing = None;
                // The compositor's layer holds one line: while one leaves there, the marks
                // bring this one in.
                let leaving = self.left_compositor.is_some_and(|l| l.running(now));
                if self.compositor && !leaving {
                    self.on_compositor = Some(r);
                }
            }
            // A resize or a nudge of the selection is never eased.
            (Truth::Selected(_), Truth::Selected(_)) => {}
            (_, Truth::Selected(_)) => {
                self.commit = Some((now, matches!(from, Truth::Hover(_))));
                if !matches!(from, Truth::Drag(_)) {
                    self.label_in = Some(now);
                }
            }
            (Truth::Drag(_), Truth::Drag(_)) => {}
            (_, Truth::Drag(_)) => {
                self.commit = None;
                self.label_in = Some(now);
            }
            (Truth::Drawing, Truth::Shape) => self.closed = Some(now),
            _ => {}
        }
    }

    /// The light comes in when a highlight shows where the dim was whole, and goes where it
    /// is when the highlight goes with nothing else to show; a fade turned back goes on from
    /// where it got to: over the same window, or (`back`) with the line that went flying on
    /// to another. It keeps following the light while the highlight flies or is
    /// clicked; anything else ends it at once. Called before `show` changes the line.
    fn fade_the_light(&mut self, from: Truth, to: Truth, back: bool, now: Instant) {
        let run = self.light_run.take();
        if !self.fade_light {
            return;
        }
        self.light_run = match (from, to) {
            (Truth::None, Truth::Hover(r)) => {
                let from = match run {
                    Some(l) if l.at == Some(r) || (back && l.at.is_some()) => l.opacity(now),
                    _ => 1.0,
                };
                Some(LightRun {
                    at: None,
                    from,
                    to: 0.0,
                    since: now,
                })
            }
            (Truth::Hover(r), Truth::None) => {
                let at = self
                    .line
                    .filter(|_| !self.appearing)
                    .map_or(r, |s| whole(on_pixels(s.at(now))));
                let from = run.map_or(0.0, |l| l.opacity(now));
                Some(LightRun {
                    at: Some(at),
                    from,
                    to: 1.0,
                    since: now,
                })
            }
            (Truth::Hover(_), Truth::Hover(_) | Truth::Selected(_)) => run,
            _ => None,
        };
    }

    /// The marks at `now`.
    pub fn motion(&self, now: Instant) -> SelectionMotion {
        let mut m = SelectionMotion::SETTLED;
        if !self.enabled {
            return m;
        }
        let ease = |since: Instant, length: Duration, curve: fn(f32) -> f32| {
            let t = now.saturating_duration_since(since).as_secs_f32() / length.as_secs_f32();
            curve(t.clamp(0.0, 1.0))
        };
        let running = |since: Instant, length: Duration, curve: fn(f32) -> f32| {
            Some(ease(since, length, curve)).filter(|k| *k < 1.0)
        };
        match self.truth {
            Truth::Hover(r) if self.on_compositor == Some(r) => m.line_on_compositor = true,
            Truth::Hover(_) => {
                m.line = self
                    .line
                    .filter(|s| !s.seated(now))
                    .map(|s| on_pixels(s.at(now)));
                m.light = m.line.filter(|_| !self.appearing).map(whole);
                m.line_fade = self.line_in.and_then(|t| running(t, MARKS_FADE, linear));
                m.gap = self
                    .closing
                    .and_then(|t| running(t, MARKS_FADE, decelerate))
                    .map(|k| 1.0 - k);
            }
            Truth::Selected(_) => {
                if let Some((t, opens)) = self.commit {
                    if opens {
                        m.gap = running(t, MARKS_GROW, decelerate);
                    }
                    m.step = running(t, DASH_STEP, popup_slide);
                    m.handles = running(t, MARKS_GROW, decelerate)
                        .map(|grow| (grow, ease(t, MARKS_FADE, linear)));
                }
            }
            Truth::Shape => {
                if let Some(t) = self.closed {
                    m.closing = running(t, MARKS_GROW, decelerate)
                        .map(|lit| (ease(t, MARKS_FADE, decelerate), lit));
                }
            }
            Truth::None | Truth::Drag(_) | Truth::Drawing => {}
        }
        if matches!(self.truth, Truth::Drag(_) | Truth::Selected(_)) {
            m.label_fade = self.label_in.and_then(|t| running(t, MARKS_FADE, linear));
        }
        m.ghost = self
            .ghost
            .and_then(|(g, t)| running(t, MARKS_FADE, linear).map(|k| (g, 1.0 - k)));
        m.light_fade = self.light_run.filter(|l| !l.done(now)).and_then(|l| {
            let rect = match (l.at, self.truth) {
                (Some(at), Truth::None) => at,
                (None, Truth::Hover(r)) => m.light.unwrap_or(r),
                (None, Truth::Selected(s)) => s,
                _ => return None,
            };
            Some(LightFade {
                rect,
                opacity: l.opacity(now),
                from: l.from,
                to: l.to,
                since: l.since,
            })
        });
        m
    }

    /// Whether anything still moves at `now`: keep painting until it is false.
    pub fn running(&self, now: Instant) -> bool {
        let mut m = self.motion(now);
        // The compositor runs the line's entrance by itself, and the light's coming in; a
        // light that goes holds the dim open until its end, which a frame closes.
        m.line_on_compositor = false;
        m.light_fade = m.light_fade.filter(LightFade::goes);
        m != SelectionMotion::SETTLED
    }
}

fn linear(t: f32) -> f32 {
    t.clamp(0.0, 1.0)
}

/// How long the dim outside the editor's crop rectangle takes to come in, on decelerate,
/// with the view's glide; it goes over [`CLOSE`], evenly.
const CROP_DIM_IN: Duration = Duration::from_millis(table::FAST_MS);

/// How the editor's crop rectangle looks at one moment while the crop tool comes on or goes
/// ([`CropMotion`]), each part 0.0 to 1.0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropLook {
    /// The dim outside the rectangle, and the part of the picture shown round a crop
    /// applied before.
    pub dim: f32,
    /// How far the corner brackets have grown out of the corners and the side handles come
    /// in.
    pub grow: f32,
    /// The marks' opacity: the dashes, the brackets and the handles.
    pub marks: f32,
}

impl CropLook {
    /// In full.
    pub const IN: CropLook = CropLook {
        dim: 1.0,
        grow: 1.0,
        marks: 1.0,
    };
    /// Gone.
    const OUT: CropLook = CropLook {
        dim: 0.0,
        grow: 0.0,
        marks: 0.0,
    };
}

/// The editor's crop rectangle as the crop tool comes on and goes. Its marks come in as a
/// selected rectangle's do ([`SelectionAnimations`]: the handles grow out of the corners
/// over [`MARKS_GROW`] on decelerate while they fade in over [`MARKS_FADE`]) and go as a
/// selection that went ([`MarksGhost::Selection`]: they fade out where they are over
/// [`MARKS_FADE`]); the dim outside comes in on decelerate with the view's glide and goes
/// evenly over [`CLOSE`]. Turning back halfway starts from where it got to. With Windows'
/// "Animation effects" off it comes and goes at once.
#[derive(Debug, Clone, Copy)]
pub struct CropMotion {
    enabled: bool,
    on: bool,
    /// When it last began to come or go (`None`: settled, or animations are off).
    since: Option<Instant>,
    /// How it looked then.
    from: CropLook,
}

impl CropMotion {
    /// Off, settled. `enabled` is Windows' "Animation effects" setting.
    pub const fn new(enabled: bool) -> CropMotion {
        CropMotion {
            enabled,
            on: false,
            since: None,
            from: CropLook::OUT,
        }
    }

    /// The crop tool comes on (`true`) or goes at `now`.
    pub fn set(&mut self, on: bool, now: Instant) {
        if on == self.on {
            return;
        }
        let settled = if self.on { CropLook::IN } else { CropLook::OUT };
        self.from = self.look(now).unwrap_or(settled);
        self.on = on;
        self.since = self.enabled.then_some(now);
    }

    /// How it looks at `now` while it comes or goes; `None` once settled (in full when on,
    /// gone when off).
    pub fn look(&self, now: Instant) -> Option<CropLook> {
        let since = self.since?;
        let elapsed = now.saturating_duration_since(since).as_secs_f32();
        let ease = |length: Duration, curve: fn(f32) -> f32| {
            curve((elapsed / length.as_secs_f32()).clamp(0.0, 1.0))
        };
        let f = self.from;
        if self.on {
            let look = CropLook {
                dim: f.dim + (1.0 - f.dim) * ease(CROP_DIM_IN, decelerate),
                grow: f.grow + (1.0 - f.grow) * ease(MARKS_GROW, decelerate),
                marks: f.marks + (1.0 - f.marks) * ease(MARKS_FADE, linear),
            };
            (look != CropLook::IN).then_some(look)
        } else {
            let look = CropLook {
                dim: f.dim * (1.0 - ease(CLOSE, linear)),
                grow: f.grow,
                marks: f.marks * (1.0 - ease(MARKS_FADE, linear)),
            };
            (look.dim > 0.0 || look.marks > 0.0).then_some(look)
        }
    }

    /// Whether it still moves at `now`: keep painting until it is false.
    pub fn running(&self, now: Instant) -> bool {
        self.look(now).is_some()
    }

    /// Its state for a `diag:` log line: animations on, coming on or going, whether it
    /// plays (not settled at once), and how long its longest part takes.
    pub fn diag(&self) -> String {
        let ms = if self.on {
            CROP_DIM_IN.max(MARKS_GROW).max(MARKS_FADE)
        } else {
            CLOSE.max(MARKS_FADE)
        };
        format!(
            "motion_enabled={} motion_on={} motion_plays={} motion_ms={}",
            self.enabled,
            self.on,
            self.since.is_some(),
            ms.as_millis()
        )
    }
}

/// A line the compositor held leaving there ([`SelectionAnimations::compositor_leave`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineLeave {
    /// The window it was over, in virtual-desktop pixels.
    pub rect: Rect,
    /// When it began to come in.
    pub came_in: Instant,
    /// When it went.
    pub since: Instant,
}

impl LineLeave {
    /// Its fade out ([`line_leave`]).
    pub fn curve(&self) -> CubicCurve {
        line_leave(self.came_in, self.since)
    }

    /// Whether it still fades at `now`.
    pub fn running(&self, now: Instant) -> bool {
        now < self.since + MARKS_FADE.mul_f32(line_opacity(self.came_in, self.since))
    }
}

/// The opacity of a line on the compositor that `came_in` at `now`, linear from 0 to 1 over
/// [`MARKS_FADE`] ([`appear_curves`]).
fn line_opacity(came_in: Instant, now: Instant) -> f32 {
    (now.saturating_duration_since(came_in).as_secs_f32() / MARKS_FADE.as_secs_f32()).min(1.0)
}

/// A line on the compositor that `came_in` leaving at `now`, as the marks' line goes (a
/// [`MarksGhost::Line`]): its opacity linear from where its entrance got to down to 0, at
/// the rate of [`MARKS_FADE`] for the whole way.
pub fn line_leave(came_in: Instant, now: Instant) -> CubicCurve {
    leave_from(line_opacity(came_in, now))
}

/// The marks leaving as marks that go fade where they are ([`MarksGhost`]): their opacity
/// linear from 1 to 0 over [`MARKS_FADE`], for the compositor to run.
pub fn marks_leave() -> CubicCurve {
    leave_from(1.0)
}

/// Opacity linear from `from` down to 0, at the rate of [`MARKS_FADE`] for the whole way.
fn leave_from(from: f32) -> CubicCurve {
    CubicCurve {
        pieces: vec![CubicPiece {
            begin: 0.0,
            constant: from,
            linear: -1.0 / MARKS_FADE.as_secs_f32(),
            quadratic: 0.0,
            cubic: 0.0,
        }],
        duration: MARKS_FADE.as_secs_f64() * f64::from(from),
        end: 0.0,
    }
}

/// How far outside its window, in pixels at `scale_percent`, a line coming in starts.
pub fn appear_out_px(scale_percent: u32) -> f32 {
    dip_to_px(APPEAR_DIP, scale_percent) as f32
}

/// The compositor's curves for a line coming in over `window` (pixels), `out` pixels
/// outside it at first: its opacity, linear from 0 to 1 over [`MARKS_FADE`]; and its scale
/// about the window's centre across and down, which keep the line's outer edge where
/// [`Spring`] puts it when the marks draw it (each edge on its own spring, the same path
/// for all four as they start equally far out and at rest, aiming [`LAND_PX`] past the
/// window): `1 + 2·r(t)/size`, `r(t) = (out + LAND_PX)·f(t) − LAND_PX` the pixels still to
/// go, `f(t) = (1 + ω(1 − KICK)t)·e^(−ωt)`, in cubic pieces, then 1 once on the window.
pub fn appear_curves(window: Rect, out: f32) -> (CubicCurve, CubicCurve, CubicCurve) {
    let fade = MARKS_FADE.as_secs_f64();
    let opacity = CubicCurve {
        pieces: vec![CubicPiece {
            begin: 0.0,
            constant: 0.0,
            linear: (1.0 / fade) as f32,
            quadratic: 0.0,
            cubic: 0.0,
        }],
        duration: fade,
        end: 1.0,
    };
    let w = f64::from(table::SPRING_PER_S);
    let kick = f64::from(KICK);
    let f = move |t: f64| (1.0 + w * (1.0 - kick) * t) * (-w * t).exp();
    let df = move |t: f64| (w * (1.0 - kick) - w * (1.0 + w * (1.0 - kick) * t)) * (-w * t).exp();
    let out = f64::from(out.max(0.0));
    let land = f64::from(LAND_PX);
    let reach = out + land;
    // On the window when what is left of the way to its aim is `LAND_PX` (the marks' spring,
    // drawn on whole pixels, stops half a pixel sooner): `f` falls from 1 to 0, so halve the
    // bracket.
    let mut end = 0.0;
    if out > 0.0 {
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..40 {
            let mid = (lo + hi) / 2.0;
            if reach * f(mid) > land {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        end = hi;
    }
    let scale = |size: u32| {
        let k = 2.0 / f64::from(size.max(1));
        hermite(
            end,
            12,
            |t| 1.0 + k * (reach * f(t) - land).max(0.0),
            |t| k * reach * df(t),
        )
    };
    (opacity, scale(window.width()), scale(window.height()))
}

/// `value` from 0 to `duration` seconds in `n` cubic pieces matching it and its slope
/// `slope` at each piece's ends, then 1.
fn hermite(
    duration: f64,
    n: usize,
    value: impl Fn(f64) -> f64,
    slope: impl Fn(f64) -> f64,
) -> CubicCurve {
    let n = n.max(1);
    let h = duration / n as f64;
    let pieces = if duration > 0.0 {
        (0..n)
            .map(|i| {
                let t0 = i as f64 * h;
                let (p0, p1) = (value(t0), value(t0 + h));
                let (m0, m1) = (slope(t0), slope(t0 + h));
                CubicPiece {
                    begin: t0,
                    constant: p0 as f32,
                    linear: m0 as f32,
                    quadratic: ((3.0 * (p1 - p0) / h - 2.0 * m0 - m1) / h) as f32,
                    cubic: ((2.0 * (p0 - p1) / h + m0 + m1) / (h * h)) as f32,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    CubicCurve {
        pieces,
        duration,
        end: 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 240);

    fn r(left: f32, top: f32, right: f32, bottom: f32) -> RectF {
        RectF {
            left,
            top,
            right,
            bottom,
        }
    }

    /// The share of the way edge 0 has gone from 0 to 1000 after `t`, from rest.
    fn share_after(t: Duration) -> f32 {
        let now = Instant::now();
        let mut s = Spring::new(table::SPRING_PER_S, r(0.0, 0.0, 10.0, 10.0), now);
        s.retarget(r(1000.0, 0.0, 1010.0, 10.0), now);
        s.edge(0, now + t).0 / 1000.0
    }

    #[test]
    fn the_spring_is_the_mockup_s_slowed_by_two_and_a_half() {
        assert_eq!(table::SPRING_PER_S, 48.0);
        // The table for the original ω = 120 at 240 Hz, from rest: 24, 45, 73, 88, 95 and 99 %
        // after 1, 2, 4, 6, 8 and 12 refreshes; at ω = 48 the same shares come 2.5 times later.
        for (frames, percent) in [
            (1.0, 24.0),
            (2.0, 45.0),
            (4.0, 73.0),
            (6.0, 88.0),
            (8.0, 95.0),
            (12.0, 99.0),
        ] {
            let got = share_after(Duration::from_secs_f64(frames * 2.5 / 240.0)) * 100.0;
            assert!((got - percent).abs() < 0.6, "{frames} refreshes: {got} %");
        }
        // 95 % of the way after 85 ms; on the target of a 1000-pixel jump after 144 ms, aimed
        // past it (eased all the way in, it crept within a pixel of it after 180).
        let at95 = (0..800u64)
            .map(|ms| Duration::from_micros(ms * 250))
            .find(|t| share_after(*t) >= 0.95)
            .unwrap_or_default();
        assert!(
            (83.5..87.5).contains(&(at95.as_secs_f32() * 1000.0)),
            "{at95:?}"
        );
        let on = (0..1200u64)
            .map(|ms| Duration::from_micros(ms * 250))
            .find(|t| share_after(*t) >= 1.0)
            .unwrap_or_default();
        let ms = on.as_secs_f32() * 1000.0;
        assert!((142.0..146.0).contains(&ms), "{ms} ms");
    }

    #[test]
    fn the_spring_moves_monotonically_never_overshoots_and_seats() {
        let now = Instant::now();
        let mut s = Spring::new(table::SPRING_PER_S, r(0.0, 0.0, 400.0, 300.0), now);
        let to = r(900.0, 500.0, 1300.0, 700.0);
        s.retarget(to, now);
        let mut last = s.at(now);
        let mut seated_at = None;
        for n in 1..240u32 {
            let at = s.at(now + FRAME * n);
            // Every edge moves towards its target, never past it.
            for (a, b, goal) in [
                (last.left, at.left, to.left),
                (last.top, at.top, to.top),
                (last.right, at.right, to.right),
                (last.bottom, at.bottom, to.bottom),
            ] {
                assert!(b >= a && b <= goal, "frame {n}: {a} to {b}, target {goal}");
            }
            if seated_at.is_none() && s.seated(now + FRAME * n) {
                seated_at = Some(n);
                assert_eq!(at, to);
            }
            last = at;
        }
        // Seated within 12 / ω (100 ms at 120, 200 ms at 60), and it stays there.
        let n = seated_at.unwrap_or(u32::MAX);
        let most = Duration::from_secs_f32(12.0 / table::SPRING_PER_S);
        assert!(FRAME * n <= most, "seated after {n} refreshes");
        assert_eq!(s.at(now + Duration::from_secs(1)), to);
    }

    #[test]
    fn a_turn_in_flight_keeps_its_speed_and_still_never_overshoots() {
        let now = Instant::now();
        let mut s = Spring::new(table::SPRING_PER_S, r(0.0, 0.0, 100.0, 100.0), now);
        s.retarget(r(500.0, 0.0, 600.0, 100.0), now);
        // 1.5 / ω in, the left edge is past 200 at any ω (about 305): the turn is back.
        let w = table::SPRING_PER_S;
        let turn = now + Duration::from_secs_f32(1.5 / w);
        let before = s.edge(0, turn);
        assert!(before.0 > 200.0 && before.1 > 0.0, "{before:?}");
        // Back the other way: from where it is, with the speed it had capped.
        s.retarget(r(200.0, 0.0, 300.0, 100.0), turn);
        assert_eq!(s.edge(0, turn).0, before.0);
        let mut last = before.0;
        for n in 1..400u32 {
            let t = FRAME * n;
            let x = s.at(turn + t).left;
            assert!(x >= 200.0 - 1e-3, "passed its target: {x}");
            // It carries on its way for a moment, then only comes back.
            if t.as_secs_f32() * w > 1.0 {
                assert!(x <= last + 1e-3, "frame {n}: went back up to {x}");
            }
            last = x;
        }
        // Whenever it turns, from any place and speed, no edge crosses its target.
        let mut s = Spring::new(w, r(0.0, 0.0, 100.0, 100.0), now);
        let targets = [700.0, 50.0, 400.0, 380.0, -200.0, 0.0];
        let mut at = now;
        for (k, goal) in targets.into_iter().enumerate() {
            s.retarget(r(goal, 0.0, goal + 100.0, 100.0), at);
            let side = (s.edge(0, at).0 - goal).signum();
            for n in 1..200u32 {
                let x = s.edge(0, at + FRAME * n).0;
                assert!(
                    (x - goal) * side >= -1e-3,
                    "turn {k}, frame {n}: {x} past {goal}"
                );
            }
            at += FRAME * (2 + 3 * k as u32);
        }
        // At the same frame rate or any other: the path is a function of time alone.
        let t = turn + Duration::from_millis(9);
        assert_eq!(s.at(t), s.at(t));
    }

    /// The crop's marks grow and fade in as a selected rectangle's handles, the dim on
    /// the glide's curve; they go evenly, the marks first; turning back starts from where
    /// they got to. At once without "Animation effects".
    #[test]
    fn the_crop_s_marks_come_in_and_go_from_where_they_are() {
        let now = Instant::now();
        let mut c = CropMotion::new(true);
        c.set(true, now);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        let half = c.look(now + MARKS_FADE / 2).unwrap();
        let t = (MARKS_FADE / 2).as_secs_f32() / MARKS_GROW.as_secs_f32();
        assert!(close(half.marks, 0.5), "{half:?}");
        assert!(close(half.grow, decelerate(t)) && close(half.dim, decelerate(t)));
        assert!(c.running(now + MARKS_GROW - Duration::from_millis(1)));
        assert_eq!(c.look(now + MARKS_GROW), None);
        let gone = now + MARKS_GROW;
        c.set(false, gone);
        let out = c.look(gone + MARKS_FADE / 2).unwrap();
        assert!(close(out.marks, 0.5) && out.grow == 1.0, "{out:?}");
        assert!(close(out.dim, 1.0 - t), "{out:?}");
        // Back on halfway out: from where it got to.
        let back = gone + MARKS_FADE / 2;
        c.set(true, back);
        assert_eq!(c.look(back), Some(out));
        assert!(c.look(back + MARKS_FADE / 4).unwrap().marks > 0.5);

        let mut c = CropMotion::new(false);
        c.set(true, now);
        assert_eq!(c.look(now), None);
        c.set(false, now);
        assert_eq!(c.look(now), None);
    }

    const LEFT: Rect = Rect {
        left: 0,
        top: 0,
        right: 600,
        bottom: 400,
    };
    const RIGHT: Rect = Rect {
        left: 700,
        top: 100,
        right: 1300,
        bottom: 500,
    };

    #[test]
    fn a_highlight_fades_in_and_closes_in_then_rests() {
        let now = Instant::now();
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Hover(LEFT), 150, now);
        let m = a.motion(now);
        // 6 DIPs out at 150 %: 9 pixels, fading in from nothing.
        assert_eq!(m.line, Some(RectF::from(LEFT).grow(9.0)));
        assert_eq!(m.line_fade, Some(0.0));
        assert!(a.running(now + MARKS_FADE / 2));
        assert!(!a.running(now + Duration::from_millis(100)));
    }

    #[test]
    fn a_click_opens_the_line_steps_the_dashes_and_grows_the_handles() {
        let now = Instant::now();
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Hover(LEFT), 100, now);
        a.show(Truth::Hover(RIGHT), 100, now + Duration::from_millis(200));
        let click = now + Duration::from_millis(220);
        a.show(Truth::Selected(RIGHT), 100, click);
        let m = a.motion(click);
        // On the window at once, solid, the handles not grown yet.
        assert_eq!(m.line, None);
        assert_eq!(
            (m.gap, m.step, m.handles),
            (Some(0.0), Some(0.0), Some((0.0, 0.0)))
        );
        assert_eq!(m.label_fade, Some(0.0));
        let later = a.motion(click + MARKS_GROW);
        assert_eq!((later.gap, later.handles), (None, None));
        assert!(later.step.is_some_and(|s| s > 0.9 && s < 1.0));
        assert!(!a.running(click + DASH_STEP));
        // A drag's release only steps the dashes: they were dashes already.
        a.show(Truth::Drag(LEFT), 100, click + DASH_STEP);
        let release = click + Duration::from_secs(1);
        a.show(Truth::Selected(LEFT), 100, release);
        let m = a.motion(release);
        assert_eq!((m.gap, m.label_fade), (None, None));
        assert!(m.step.is_some() && m.handles.is_some());
        // Resizing it is never eased.
        let resized = release + Duration::from_secs(1);
        a.show(Truth::Selected(RIGHT), 100, resized);
        assert_eq!(a.motion(resized), SelectionMotion::SETTLED);
    }

    #[test]
    fn what_goes_fades_where_it_was() {
        let now = Instant::now();
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Selected(LEFT), 100, now);
        // Started over over a window: the handles fade, the dashes close into the line,
        // and it flies from the selection to the window.
        let over = now + Duration::from_secs(1);
        a.show(Truth::Hover(RIGHT), 100, over);
        let m = a.motion(over);
        assert_eq!(m.ghost, Some((MarksGhost::Handles(LEFT), 1.0)));
        assert_eq!(m.gap, Some(1.0));
        assert_eq!(m.line, Some(RectF::from(LEFT)));
        // The pointer leaves the last window: its line fades where it is.
        let gone = over + FRAME * 2;
        let at = a.motion(gone).line;
        a.show(Truth::None, 100, gone);
        assert_eq!(a.motion(gone).ghost.map(|g| g.0), at.map(MarksGhost::Line));
        assert_eq!(a.motion(gone + MARKS_FADE).ghost, None);
    }

    #[test]
    fn the_light_flies_with_the_line_on_whole_pixels_and_lands_on_the_window() {
        let now = Instant::now();
        let mut a = SelectionAnimations::new(true);
        // Appearing: the light is on the window at once while the line closes in.
        a.show(Truth::Hover(LEFT), 150, now);
        assert!(a.motion(now).line.is_some());
        assert_eq!(a.motion(now).light, None);
        let moved = now + Duration::from_secs(1);
        a.show(Truth::Hover(RIGHT), 150, moved);
        let mut seated = None;
        for n in 0..240u32 {
            let m = a.motion(moved + FRAME * n);
            match (m.line, m.light) {
                // One piece: the light is the line's rectangle, on whole pixels.
                (Some(line), Some(light)) => {
                    assert_eq!(RectF::from(light), line, "frame {n}");
                    assert_eq!(on_pixels(line), line, "frame {n}");
                }
                (None, None) => {
                    seated = Some(n);
                    break;
                }
                other => panic!("frame {n}: {other:?}"),
            }
        }
        // In the change's frame both are still on the window left; mid-flight between them.
        assert_eq!(a.motion(moved).light, Some(LEFT));
        let mid = a
            .motion(moved + Duration::from_secs_f32(1.0 / a.omega))
            .light;
        assert!(mid.is_some_and(|m| m.left > LEFT.left && m.left < RIGHT.left));
        // Seated: on the window (`None` paints both at the selection's window).
        assert!(seated.is_some());
        assert!(!a.running(moved + Duration::from_secs(1)));
    }

    #[test]
    fn a_glide_lands_on_whole_pixels_without_a_late_last_step() {
        // The refreshes (240 Hz) at which the line, drawn on whole pixels, shows somewhere
        // new, until it rests: `None` paints it on its window.
        fn steps(a: &SelectionAnimations, window: Rect, from: Instant) -> Vec<u32> {
            let mut shown = None;
            let mut steps = Vec::new();
            for n in 0..240u32 {
                let now = from + FRAME * n;
                let at = a.motion(now).line.unwrap_or(RectF::from(window));
                if shown != Some(at) {
                    steps.push(n);
                    shown = Some(at);
                }
                if !a.running(now) {
                    return steps;
                }
            }
            panic!("still moving after a second: {steps:?}");
        }
        let now = Instant::now();
        let far = Rect {
            left: 2900,
            top: 40,
            right: 3500,
            bottom: 1400,
        };
        let near = Rect {
            left: 2,
            top: 0,
            right: 603,
            bottom: 400,
        };
        for (to, phase) in [(RIGHT, 0), (far, 1), (near, 2), (RIGHT, 3)] {
            let mut a = SelectionAnimations::new(true);
            a.show(Truth::Hover(LEFT), 150, now);
            // Off the refreshes' beat by a quarter of one at a time.
            let moved = now + Duration::from_secs(1) + FRAME * phase / 4;
            a.show(Truth::Hover(to), 150, moved);
            let steps = steps(&a, to, moved);
            let gaps: Vec<u32> = steps.windows(2).map(|w| w[1] - w[0]).collect();
            // Its last two steps come at most two refreshes apart, and it rests with its
            // last one: no frame after it.
            assert!(
                gaps.len() >= 2 && gaps[gaps.len() - 2..].iter().all(|g| *g <= 2),
                "to {to:?}: steps at {steps:?}"
            );
            assert!(
                !a.running(moved + FRAME * steps[steps.len() - 1]),
                "{steps:?}"
            );
        }
        // A line coming in where there was none (by the marks: no compositor) lands the same.
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Hover(LEFT), 150, now);
        let steps = steps(&a, LEFT, now);
        let gaps: Vec<u32> = steps.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps[gaps.len() - 2..].iter().all(|g| *g <= 2), "{steps:?}");
    }

    #[test]
    fn a_mid_flight_reversal_turns_towards_the_new_target_immediately() {
        let now = Instant::now();
        let mut s = Spring::new(table::SPRING_PER_S, r(0.0, 0.0, 100.0, 100.0), now);
        s.retarget(r(1000.0, 0.0, 1100.0, 100.0), now);
        let turn = now + Duration::from_millis(25);
        let at_turn = s.edge(0, turn).0;
        assert!(at_turn > 300.0, "moving right before reversal: {at_turn}");
        s.retarget(r(200.0, 0.0, 300.0, 100.0), turn);
        let next = s.at(turn + FRAME).left;
        assert!(
            next < at_turn - 10.0 && next >= 200.0,
            "first frame after reversal must move immediately toward 200 (at_turn={at_turn}, next={next})"
        );
    }

    #[test]
    fn with_animation_effects_off_nothing_moves() {
        let now = Instant::now();
        let mut a = SelectionAnimations::new(false);
        a.show(Truth::Hover(LEFT), 100, now);
        a.show(Truth::Hover(RIGHT), 100, now);
        assert_eq!(a.motion(now), SelectionMotion::SETTLED);
        a.show(Truth::Selected(RIGHT), 100, now);
        a.show(Truth::None, 100, now);
        assert_eq!(a.motion(now), SelectionMotion::SETTLED);
        assert!(!a.running(now));
    }

    #[test]
    fn a_line_coming_in_is_the_compositors_and_handed_back_where_it_got_to() {
        let now = Instant::now();
        let ms = |n: u64| now + Duration::from_millis(n);
        let mut on = SelectionAnimations::new(true);
        on.set_compositor(true);
        let mut off = SelectionAnimations::new(true);
        for a in [&mut on, &mut off] {
            a.show(Truth::Hover(LEFT), 150, now);
        }
        // Held on the compositor: no frame of the marks is asked for.
        assert_eq!(on.compositor_line(), Some((LEFT, now)));
        assert!(on.motion(ms(20)).line_on_compositor);
        assert!(!on.running(ms(20)) && off.running(ms(20)));
        // The pointer goes to another window mid-way: the marks take the line back and go on
        // exactly as if they had drawn it from the start (its fade not restarted).
        for a in [&mut on, &mut off] {
            a.show(Truth::Hover(RIGHT), 150, ms(30));
        }
        assert_eq!(on.compositor_line(), None);
        for t in [30, 34, 50, 90, 200] {
            assert_eq!(on.motion(ms(t)), off.motion(ms(t)), "at {t} ms");
        }
        let fade = on.motion(ms(34)).line_fade.unwrap();
        assert!((fade - 34.0 / 83.0).abs() < 0.01, "{fade}");
    }

    #[test]
    fn the_light_comes_in_and_goes_with_the_lines_fade_on_the_compositor() {
        let now = Instant::now();
        let ms = |n: u64| now + Duration::from_millis(n);
        let mut a = SelectionAnimations::new(true);
        a.set_compositor(true);
        // Coming in: its cover fades from the dim to nothing over the line's fade, on the
        // compositor, which asks for no frame.
        a.show(Truth::Hover(LEFT), 100, now);
        let f = a.motion(now).light_fade.expect("comes in");
        assert_eq!(
            (f.rect, f.from, f.to, f.length()),
            (LEFT, 1.0, 0.0, MARKS_FADE)
        );
        assert!(!a.running(ms(20)));
        assert!((a.motion(ms(40)).light_fade.unwrap().opacity - (1.0 - 40.0 / 83.0)).abs() < 0.01);
        assert_eq!(a.motion(now + MARKS_FADE).light_fade, None);
        // Going, it stays where it was under a cover fading back to the dim; frames close the
        // dim at its end.
        let gone = ms(500);
        a.show(Truth::None, 100, gone);
        let f = a.motion(gone).light_fade.expect("goes");
        assert_eq!((f.rect, f.from, f.to), (LEFT, 0.0, 1.0));
        assert!(a.running(gone));
        assert_eq!(a.motion(gone + MARKS_FADE).light_fade, None);
        assert!(!a.running(gone + MARKS_FADE));
        // Turned back a quarter of the way, it comes in again from there.
        a.show(Truth::Hover(LEFT), 100, ms(1000));
        let back = ms(1100);
        a.show(Truth::None, 100, back);
        a.show(Truth::Hover(LEFT), 100, back + MARKS_FADE / 4);
        let f = a.motion(back + MARKS_FADE / 4).light_fade.unwrap();
        assert!((f.from - 0.25).abs() < 0.01 && f.to == 0.0, "{f:?}");
        // With the switch off, or Windows' animations off, the light opens and closes at once.
        let mut off = SelectionAnimations::new(true);
        off.set_light_fade(false);
        let mut still = SelectionAnimations::new(false);
        for a in [&mut off, &mut still] {
            a.show(Truth::Hover(LEFT), 100, now);
            assert_eq!(a.motion(now).light_fade, None);
            a.show(Truth::None, 100, ms(500));
            assert_eq!(a.motion(ms(500)).light_fade, None);
        }
    }

    #[test]
    fn a_highlight_back_while_the_last_one_fades_flies_on_from_it() {
        let now = Instant::now();
        let ms = |n: u64| now + Duration::from_millis(n);
        // Whichever layer held the line that went: the compositor's, or the marks'.
        for compositor in [true, false] {
            let mut a = SelectionAnimations::new(true);
            a.set_compositor(compositor);
            a.show(Truth::Hover(LEFT), 100, now);
            let went = ms(500);
            a.show(Truth::None, 100, went);
            assert_eq!(a.compositor_leave().is_some(), compositor);
            // Another window lights a quarter of the way into its fade.
            let back = went + MARKS_FADE / 4;
            a.show(Truth::Hover(RIGHT), 100, back);
            let m = a.motion(back);
            // One line, the one that went: where it was, at the opacity it had, drawn by the
            // marks; no ghost of it, none left on the compositor, no entrance.
            assert_eq!(m.line, Some(RectF::from(LEFT)), "compositor {compositor}");
            assert_eq!(m.light, Some(LEFT));
            let fade = m.line_fade.expect("still rising");
            assert!((fade - 0.75).abs() < 0.01, "{fade}");
            assert_eq!(m.ghost, None);
            assert!(!m.line_on_compositor);
            assert_eq!((a.compositor_leave(), a.compositor_line()), (None, None));
            // The light's cover turns back from where it got to, over the light as it flies.
            let f = m.light_fade.expect("turns back");
            assert!((f.from - 0.25).abs() < 0.01 && f.to == 0.0, "{f:?}");
            assert_eq!(f.rect, LEFT);
            // It flies to the other window, line and light as one, the opacity only rising.
            let (mut left, mut opacity) = (LEFT.left as f32, fade);
            for t in 1..=60 {
                let at = back + FRAME * t;
                let m = a.motion(at);
                let line = m.line.unwrap_or(RectF::from(RIGHT));
                assert!(
                    line.left >= left && line.left <= RIGHT.left as f32,
                    "{line:?}"
                );
                assert_eq!(m.light.unwrap_or(RIGHT), whole(line));
                if let Some(f) = m.light_fade {
                    assert_eq!(f.rect, whole(line), "the cover lies on the light");
                }
                let o = m.line_fade.unwrap_or(1.0);
                assert!(o >= opacity, "{o} after {opacity}");
                assert_eq!(m.ghost, None);
                (left, opacity) = (line.left, o);
            }
            assert_eq!(a.motion(ms(1200)), SelectionMotion::SETTLED);
            assert!(!a.running(ms(1200)));
            // The same window again, mid-fade: the line turns back where it is.
            a.show(Truth::None, 100, ms(2000));
            a.show(Truth::Hover(RIGHT), 100, ms(2000) + MARKS_FADE / 2);
            let m = a.motion(ms(2000) + MARKS_FADE / 2);
            assert_eq!((m.line, m.light, m.ghost), (None, None, None));
            assert!((m.line_fade.unwrap() - 0.5).abs() < 0.01);
            // Once its fade is over, a highlight comes in as from nothing.
            a.show(Truth::None, 100, ms(3000));
            let later = ms(3000) + MARKS_FADE + FRAME;
            a.show(Truth::Hover(LEFT), 100, later);
            let m = a.motion(later);
            assert_eq!(m.light_fade.map(|f| (f.rect, f.from)), Some((LEFT, 1.0)));
            assert_eq!(m.light, None, "the light is on its window at once");
            assert_eq!(m.line_on_compositor, compositor);
        }
        // Switched off: the one that went fades on where it is, the other comes in.
        let mut off = SelectionAnimations::new(true);
        off.set_fly_on(false);
        off.show(Truth::Hover(LEFT), 100, now);
        off.show(Truth::None, 100, ms(500));
        off.show(Truth::Hover(RIGHT), 100, ms(500) + MARKS_FADE / 4);
        let m = off.motion(ms(500) + MARKS_FADE / 4);
        assert!(matches!(m.ghost, Some((MarksGhost::Line(_), _))), "{m:?}");
        assert_eq!(m.light_fade.map(|f| (f.rect, f.from)), Some((RIGHT, 1.0)));
    }

    #[test]
    fn the_compositors_scale_keeps_the_lines_outer_edge_where_the_spring_has_it() {
        let now = Instant::now();
        let out = appear_out_px(150);
        let (opacity, sx, sy) = appear_curves(LEFT, out);
        let mut spring = Spring::new(table::SPRING_PER_S, RectF::from(LEFT).grow(out), now);
        spring.retarget(RectF::from(LEFT), now);
        let (cx, cy) = (300.0, 200.0);
        for t in (0..=120).step_by(4) {
            let at = spring.at(now + Duration::from_millis(t));
            let s = t as f64 / 1000.0;
            let left = cx - (cx - 0.0) * sx.at(s);
            let top = cy - (cy - 0.0) * sy.at(s);
            // On the way within a twentieth of a pixel; the marks' spring stops on the window
            // half a pixel early, where the line is drawn on whole pixels already.
            let near = if at == RectF::from(LEFT) { 0.5 } else { 0.05 };
            assert!(
                (left - at.left).abs() < near,
                "{t} ms: {left} against {}",
                at.left
            );
            assert!(
                (top - at.top).abs() < near,
                "{t} ms: {top} against {}",
                at.top
            );
            let fade = (s / MARKS_FADE.as_secs_f64()).min(1.0) as f32;
            assert!((opacity.at(s) - fade).abs() < 1e-4, "{t} ms");
        }
        assert_eq!(sx.at(1.0), 1.0);
    }
}
