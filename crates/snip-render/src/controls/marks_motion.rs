//! The selection's marks in motion. The overlay shows two things, kept apart: the truth,
//! what a click or a release captures ([`Selection`]), which changes in the step the pointer
//! changes it and is never eased; and the marks, which tell the eye and may move. Nothing
//! here is read back: hit-testing and the capture use the selection alone.
//!
//! In Window mode (and over Rectangle mode's zones) the thin solid line over the window
//! under the pointer, the zone line, has one drawer: the compositor's zone line
//! ([`crate::ZoneLine`]), which [`SelectionAnimations::zone_line`] tells where it is and how
//! opaque at each moment; the marks never draw it, so it cannot show twice. It flies from one
//! window to another on a [`Spring`], and the light (the dim's hole, the compositor's bands)
//! flies with it as one piece: both are the spring's rectangle at the same moment, on whole
//! pixels, committed together. A line that shows where there was none lights its window
//! while it closes in: the compositor fades it in and closes it in by itself, and the light
//! comes in with its fade, and goes with it where it was ([`LightFade`]: the compositor fades
//! a cover of dim over the light, so no frame is painted for it). A highlight that comes back
//! while the last one still fades where it went takes that one on: the same line flies to
//! the window from where it is, its opacity turning back from where it got to, and the light
//! with it. A click opens that line into the selection's dashes, which take one step
//! clockwise, while the handles grow out of the corners; a drag's release takes the same
//! step. What goes fades where it was. A drag, a resize and a nudge are never eased. With
//! Windows' "Animation effects" off, every mark is where the truth is at once.

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use snip_geometry::design::motion as table;
use snip_geometry::{Rect, RectF, Region, Selection, Zone, ZoneKind, dip_to_px};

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

/// A pair of edges travelling together. The front stops gaining at the
/// size limit and travels at the back's speed for as long as it binds.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reach {
    forward: bool,
    stretch: bool,
    min_span: f32,
    max_span: f32,
}

impl Reach {
    fn limit(self, edges: &mut [(f32, f32); 4], axis: usize) {
        let (lead, trail, sign) = if self.forward {
            (axis + 2, axis, 1.)
        } else {
            (axis, axis + 2, -1.)
        };
        let (back, speed) = edges[trail];
        let span = (edges[lead].0 - back) * sign;
        if span > self.max_span {
            edges[lead] = (back + sign * self.max_span, speed);
        } else if span < self.min_span {
            edges[trail] = (edges[lead].0 - sign * self.min_span, edges[lead].1);
        }
    }
}

/// Four edges on separate springs, worked out in closed form at any moment
/// for the same path at 60, 144 or 240 frames a second. The ordinary spring
/// is critically damped at `ω` ([`table::SPRING_PER_S`]). A new target adds
/// `ω × distance ÷ 2` to the speed towards it, capped at `ω × distance`.
/// A peer already passing that speed on the way to a nearer target brakes
/// instead. Each edge aims [`LAND_PX`] past its target and stops on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    omega: f32,
    /// Horizontal and vertical reach on this leg only.
    reach: Option<[Reach; 2]>,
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
            reach: None,
            from: edges,
            speed: [0.0; 4],
            to: edges,
            aim: edges,
            since: now,
        }
    }

    /// Sends it to `to` from `now`, from where it is and with the speed it has.
    pub fn retarget(&mut self, to: RectF, now: Instant) {
        self.aim_at(to, now, 0.);
    }

    /// Fly between peers. Only an axis on which both edges move in the
    /// same direction reaches ahead. A shared edge stays on its spring.
    pub fn retarget_peer(&mut self, to: RectF, scale_percent: u32, now: Instant) {
        let cap = dip_to_px(table::ZONE_REACH.cap_dip, scale_percent);
        self.aim_at(to, now, cap as f32);
    }

    fn aim_at(&mut self, to: RectF, now: Instant, cap: f32) {
        let sample = self
            .moving_edges(now)
            .unwrap_or_else(|| self.to.map(|x| (x, 0.)));
        let to = edges(to);
        // A quick turn can catch the outline still wider than its old
        // target. Include that remaining stretch in the push towards the
        // next peer. After a second turn it can surround the returning
        // peer entirely. Only hurry a near-full stretch, leaving short
        // hops and changes of size on their usual curve.
        let stretch = if cap > 0. && self.reach.is_some() {
            [0, 1].map(|i| {
                let j = i + 2;
                let current = sample[j].0 - sample[i].0;
                let old = self.to[j] - self.to[i];
                let retract = self.from[j] - self.from[i] > old
                    && current - old > 0.75 * cap
                    && to[j] - to[i] == old
                    && to[i] > sample[i].0
                    && to[j] < sample[j].0;
                ((current - old).clamp(0., cap), retract)
            })
        } else {
            [(0., false); 2]
        };
        self.reach = (cap > 0.).then(|| {
            [0, 1].map(|i| {
                let j = i + 2;
                // After a quick reversal the new card can still be ahead of
                // the outline. Its current position decides which edge leads.
                let d = to[i] - sample[i].0;
                let stretch = d * (to[j] - sample[j].0) > 0.
                    && (to[i] - self.to[i]) * (to[j] - self.to[j]) > 0.;
                let current = sample[j].0 - sample[i].0;
                let target = to[j] - to[i];
                let span = (self.to[j] - self.to[i]).max(target);
                // Retarget without snapping back from a wider flight or letting
                // a faster trailing edge fold the outline to a sliver.
                Reach {
                    forward: d > 0.,
                    stretch,
                    min_span: current.min(target),
                    max_span: (span + cap).max(current),
                }
            })
        });
        for i in 0..4 {
            let (x, mut v) = sample[i];
            let d = to[i] - x;
            let (remaining, retract) = stretch[i % 2];
            // Keep momentum when continuing toward the new target, but zero opposing
            // velocity on mid-flight reversals so fast Window-mode sweeps turn immediately
            // instead of continuing away from the hovered window for a refresh or two.
            if v * d < 0.0 || (d == 0.0 && self.reach.is_some()) {
                v = 0.0;
            }
            let aim = if d == 0.0 {
                to[i]
            } else {
                to[i] + LAND_PX.copysign(d)
            };
            let d = aim - x;
            let w = self.rate(i);
            let most = w * d.abs();
            if retract {
                // Turn the outgoing speed inward. Taper the extra speed
                // over the last cap so the final pixel still lands softly.
                let limit = most * (1. + 3. * (d.abs() / cap).min(1.));
                v = sample[i].1.abs().clamp(most, limit).copysign(d);
            } else if cap > 0. && v.abs() > most && (self.to[i] - to[i]) * d > 0. {
                // A nearer peer is still ahead, but we're already going fast
                // enough. Keep up to three times the usual speed without a
                // new push. Ease that allowance away over the last cap of travel.
                let limit = most * (1. + 2. * (d.abs() / cap).min(1.));
                v = v.abs().min(limit).copysign(v);
            } else {
                v += KICK * w * (d + remaining.copysign(d));
                v = if d >= 0.0 { v.min(most) } else { v.max(-most) };
            }
            self.from[i] = x;
            self.speed[i] = v;
            self.aim[i] = aim;
        }
        self.to = to;
        self.since = now;
    }

    /// Where it is at `now`: on its target once seated.
    pub fn at(&self, now: Instant) -> RectF {
        self.moving_at(now).unwrap_or_else(|| self.target())
    }

    fn moving_at(&self, now: Instant) -> Option<RectF> {
        self.moving_edges(now)
            .map(|edges| rect(edges.map(|(x, _)| x)))
    }

    /// Where it goes.
    pub fn target(&self) -> RectF {
        rect(self.to)
    }

    /// Whether it has come to rest on its target by `now`.
    pub fn seated(&self, now: Instant) -> bool {
        self.moving_edges(now).is_none()
    }

    /// Position and speed together, or None once all four edges have landed.
    fn moving_edges(&self, now: Instant) -> Option<[(f32, f32); 4]> {
        let edges = self.edges_at(now);
        let seated = edges
            .iter()
            .zip(self.to)
            .enumerate()
            .all(|(i, (&(x, v), to))| {
                (x - to).abs() <= SEATED_PX && v.abs() <= SEATED_PX * self.rate(i)
            });
        (!seated).then_some(edges)
    }

    fn rate(&self, i: usize) -> f32 {
        let Some(axes) = &self.reach else {
            return self.omega;
        };
        let axis = axes[i % 2];
        if !axis.stretch {
            self.omega
        } else if axis.forward == (i >= 2) {
            table::ZONE_REACH.front_per_s
        } else {
            table::ZONE_REACH.back_per_s
        }
    }

    /// Rounding each edge can add a pixel to the span at the cap. A
    /// turn may inherit a wider outline. It can keep that width, not grow.
    fn cap_pixels(&self, mut drawn: [f32; 4], before: Option<[f32; 4]>) -> [f32; 4] {
        if let Some(axes) = &self.reach {
            for (i, reach) in axes.iter().enumerate() {
                let j = i + 2;
                let width = before.map_or(0., |prev| prev[j] - prev[i]);
                let limit = reach.max_span.floor().max(width);
                if drawn[j] - drawn[i] > limit {
                    if reach.forward {
                        drawn[j] = drawn[i] + limit;
                    } else {
                        drawn[i] = drawn[j] - limit;
                    }
                }
            }
        }
        drawn
    }

    /// The ordinary spring shares a decay. Each reaching edge needs the
    /// exponential of its own rate, including when a turn samples its speed.
    fn edges_at(&self, now: Instant) -> [(f32, f32); 4] {
        let t = now.saturating_duration_since(self.since).as_secs_f32();
        if t == 0. && self.reach.is_some() {
            return [0, 1, 2, 3].map(|i| (self.from[i], self.speed[i]));
        }
        let common = (-self.omega * t).exp();
        let mut edges = [0, 1, 2, 3].map(|i| {
            let w = self.rate(i);
            let e = if w == self.omega {
                common
            } else {
                (-w * t).exp()
            };
            self.edge(i, t, w, e)
        });
        if let Some(axes) = &self.reach {
            for (axis, reach) in axes.iter().enumerate() {
                reach.limit(&mut edges, axis);
            }
        }
        edges
    }

    /// Edge `i`'s position and speed after `t` seconds, at rest once it reaches its target.
    fn edge(&self, i: usize, t: f32, w: f32, e: f32) -> (f32, f32) {
        let (to, aim) = (self.to[i], self.aim[i]);
        let c1 = self.from[i] - aim;
        let c2 = self.speed[i] + w * c1;
        let (x, v) = if c1 * c2 < 0. {
            // With excess incoming speed the ordinary solution would pass
            // the aim. Lose the excess in proportion to the distance left.
            // At t = 0 the derivative is the incoming speed. Near the aim
            // it tends to the usual ω times the remaining distance.
            let extra = -c2 / (w * c1);
            let left = e / (1. + extra * (1. - e));
            (aim + c1 * left, -w * c1 * left * (1. + extra * left))
        } else {
            (aim + (c1 + c2 * t) * e, (c2 - w * (c1 + c2 * t)) * e)
        };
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
    /// A selection's corner brackets and side handles; its outline went on as the zone line.
    Handles(Rect),
    /// A whole selection: its dashed outline and its handles.
    Selection(Rect),
}

impl MarksGhost {
    /// The outer edge of the marks.
    pub fn rect(&self) -> RectF {
        match self {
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

/// The zone line's opacity: linear from `from` at `since` to `to` (0.0 or 1.0), at the rate
/// of [`MARKS_FADE`] for the whole way, which the compositor runs by itself
/// ([`LineOpacity::curve`]). Two that hold the same value are equal whenever they began.
#[derive(Debug, Clone, Copy)]
pub struct LineOpacity {
    /// Its opacity at `since`.
    pub from: f32,
    /// Where it goes and stays.
    pub to: f32,
    /// When it set off from `from`.
    pub since: Instant,
}

impl PartialEq for LineOpacity {
    fn eq(&self, other: &LineOpacity) -> bool {
        self.from.to_bits() == other.from.to_bits()
            && self.to.to_bits() == other.to.to_bits()
            && (self.from == self.to || self.since == other.since)
    }
}

impl LineOpacity {
    /// In full from `now`.
    pub fn full(now: Instant) -> LineOpacity {
        LineOpacity {
            from: 1.0,
            to: 1.0,
            since: now,
        }
    }

    /// Its opacity at `now`.
    pub fn at(&self, now: Instant) -> f32 {
        let length = light_length(self.from, self.to).as_secs_f32();
        let t = now.saturating_duration_since(self.since).as_secs_f32();
        let k = if length > 0.0 {
            (t / length).min(1.0)
        } else {
            1.0
        };
        self.from + (self.to - self.from) * k
    }

    /// Whether it got to `to` by `now`.
    pub fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= light_length(self.from, self.to)
    }

    /// From where it is at `now` to `to`.
    fn towards(&self, to: f32, now: Instant) -> LineOpacity {
        LineOpacity {
            from: self.at(now),
            to,
            since: now,
        }
    }

    /// The curve the compositor runs from `since`: held at `to` when it holds.
    pub fn curve(&self) -> CubicCurve {
        let length = light_length(self.from, self.to).as_secs_f64();
        let pieces = if length > 0.0 {
            vec![CubicPiece {
                begin: 0.0,
                constant: self.from,
                linear: (self.to - self.from).signum() / MARKS_FADE.as_secs_f32(),
                quadratic: 0.0,
                cubic: 0.0,
            }]
        } else {
            Vec::new()
        };
        CubicCurve {
            pieces,
            duration: length,
            end: self.to,
        }
    }
}

/// The line over the window or zone the pointer lights, as its one drawer shows it (the
/// compositor's zone line, [`crate::ZoneLine`]): nothing else draws it, so it shows once.
/// [`SelectionAnimations::zone_line`] gives it at each moment, coming in, held, flying from
/// one window to another, and fading out where it went.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoneLineView {
    /// Where it is at that moment, by its outer edge, on whole pixels (virtual-desktop
    /// pixels): on its window, or on its way there.
    pub rect: Rect,
    /// Where it goes: the window or zone lit, or where it went.
    pub target: Rect,
    /// When it came in where there was none, while the compositor closes it in on `rect`
    /// from [`appear_out_px`] outside, by itself ([`appear_curves`]); `None` once it flew.
    pub entrance: Option<Instant>,
    /// Its opacity, which the compositor runs.
    pub opacity: LineOpacity,
}

/// The zone line while there is one ([`SelectionAnimations`]): shown, or leaving where it
/// went.
#[derive(Debug, Clone, Copy)]
struct LineState {
    /// Where it is and goes: closing in on its window while it comes in, flying to another
    /// after, at rest where it went once it goes.
    spring: Spring,
    opacity: LineOpacity,
    /// When it came in where there was none, until it flies elsewhere: the compositor
    /// closes it in meanwhile, following `spring` ([`appear_curves`]).
    entrance: Option<Instant>,
    /// Where the bars' acrylic shows the light while the line flies
    /// ([`SelectionMotion::bars_light`]): the window it was on when its flight from one
    /// highlighted window to another began; `None` for a flight from anything else.
    bars: Option<Rect>,
}

impl LineState {
    /// The line and the light share the same whole-pixel rectangle in flight.
    fn view(&self, flight: Option<Rect>) -> ZoneLineView {
        let target = whole(self.spring.target());
        ZoneLineView {
            rect: flight.unwrap_or(target),
            target,
            entrance: self.entrance,
            opacity: self.opacity,
        }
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
    /// Where the light (the dim's hole) over the window under the pointer is while it flies
    /// there with the zone line: the line's rectangle, but while a line comes in (the light
    /// is on its window at once); `None`: on the window.
    pub light: Option<Rect>,
    /// Where the bars' acrylic shows the light while it flies from one window to another:
    /// where it was before the flight, held until it lands, so the bars' blurred backdrop
    /// is not repainted at every frame of the flight; `None`: where [`Self::light`] is.
    pub bars_light: Option<Rect>,
    /// The outline's gaps while they open, as a share of the selection's gap (0.0: a solid
    /// line, 1.0: the selection's dashes); `None`: dashed.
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
    /// The light coming in or going, on the compositor; `None`: as the truth is.
    pub light_fade: Option<LightFade>,
    /// The zone line, for its one drawer, the compositor's ([`SelectionAnimations::zone_line`]);
    /// the marks never draw it.
    pub zone: Option<ZoneLineView>,
}

impl SelectionMotion {
    /// The marks where the truth is.
    pub const SETTLED: SelectionMotion = SelectionMotion {
        light: None,
        bars_light: None,
        gap: None,
        step: None,
        handles: None,
        label_fade: None,
        ghost: None,
        closing: None,
        light_fade: None,
        zone: None,
    };

    /// Everything but the light's place and the ghost, by their bits: what decides how the
    /// marks look where they are.
    /// The size label's fade is left out: it goes with the label.
    pub(crate) fn look(&self) -> [u32; 6] {
        let bits = |v: Option<f32>| v.map_or(u32::MAX, f32::to_bits);
        [
            bits(self.gap),
            bits(self.step),
            bits(self.handles.map(|h| h.0)),
            bits(self.handles.map(|h| h.1)),
            bits(self.closing.map(|c| c.0)),
            bits(self.closing.map(|c| c.1)),
        ]
    }

    /// Hashes the marks-only fields of [`SelectionMotion`] into `h`, excluding the
    /// compositor-owned zone line, `light_fade` cover, and hover light (which the caller
    /// hashes as the single effective marks hover hole so frame 1 of a flight matches the
    /// settled frame before it).
    pub fn hash_marks_into(&self, h: &mut impl Hasher) {
        self.look().hash(h);
        self.label_fade.map(f32::to_bits).hash(h);
        self.ghost
            .map(|(g, o)| {
                let kind = match g {
                    MarksGhost::Handles(_) => 1u8,
                    MarksGhost::Selection(_) => 2,
                };
                (kind, edges(g.rect()).map(f32::to_bits), o.to_bits())
            })
            .hash(h);
    }

    /// Hashes what the marks layer shows into `h`, for a frame's key: not the zone line,
    /// which is the compositor's, and not `light` while `bars_light` holds the marks layer's
    /// hole steady in flight (`Shape::lit_marks` reads `bars_light.or(light)`).
    pub fn hash_into(&self, h: &mut impl Hasher) {
        self.hash_marks_into(h);
        self.bars_light.or(self.light).hash(h);
        // Not its opacity: the compositor runs it, frames do not.
        self.light_fade.map(|f| (f.rect, f.since)).hash(h);
    }
}

/// Just enough of the picked chain to recognise another row, card, or
/// matching control in a neighbouring card. No chain storage on the paint path.
#[derive(Debug, Clone, Copy)]
struct ZoneTarget {
    window: u64,
    zone: Zone,
    parent: Zone,
    group: Option<Rect>,
    scale_percent: u32,
}

impl ZoneTarget {
    fn at(window: u64, lit: Rect, chain: &[Zone], scale_percent: u32) -> Option<Self> {
        let i = chain.iter().position(|z| z.rect == lit)?;
        let (&parent, above) = chain[..i].split_last()?;
        let zone = chain[i];
        matches!(zone.kind, ZoneKind::Child | ZoneKind::Part).then(|| Self {
            window,
            zone,
            parent,
            group: above.last().map(|z| z.rect),
            scale_percent,
        })
    }

    fn peer(&self, next: &Self) -> bool {
        let (a, b) = (self.zone, next.zone);
        if self.window != next.window
            || a.kind != b.kind
            || a.control != b.control
            || a.rect.intersect(&b.rect).is_some()
        {
            return false;
        }
        let (p, q) = (self.parent, next.parent);
        if p.rect == q.rect {
            return true;
        }
        // Cards can be different widths. Match a common corner within
        // one physical pixel of rounding, without requiring the same size.
        let aligned = |x: i32, px: i32, y: i32, py: i32| {
            (i64::from(x) - i64::from(px)).abs_diff(i64::from(y) - i64::from(py)) <= 1
        };
        p.control != 0
            && p.control == q.control
            && p.rect.intersect(&q.rect).is_none()
            && self.group.is_some()
            && self.group == next.group
            && (aligned(a.rect.left, p.rect.left, b.rect.left, q.rect.left)
                || aligned(a.rect.right, p.rect.right, b.rect.right, q.rect.right))
            && (aligned(a.rect.top, p.rect.top, b.rect.top, q.rect.top)
                || aligned(a.rect.bottom, p.rect.bottom, b.rect.bottom, q.rect.bottom))
    }
}

/// The running animations of the selection's marks. Tell it the selection before each frame
/// ([`SelectionAnimations::update`]), then paint [`SelectionAnimations::motion`].
#[derive(Debug, Clone)]
pub struct SelectionAnimations {
    enabled: bool,
    omega: f32,
    truth: Truth,
    /// Compare the next hit to the last frame's target. More than one hit
    /// can arrive before a frame, and the wheel need not use the hit at all.
    shown_zone: Option<ZoneTarget>,
    next_zone: Option<ZoneTarget>,
    /// The zone line, while there is one: shown, or leaving where it went.
    line: Option<LineState>,
    /// When a rectangle was selected, and whether by a click on a window (its line opens
    /// into dashes).
    commit: Option<(Instant, bool)>,
    /// When the size label first showed.
    label_in: Option<Instant>,
    /// Marks that went, and when.
    ghost: Option<(MarksGhost, Instant)>,
    /// When a freeform shape was closed.
    closed: Option<Instant>,
    /// Whether the light comes in and goes with the line's fade
    /// ([`SelectionAnimations::set_light_fade`]).
    fade_light: bool,
    /// The light's fade under way.
    light_run: Option<LightRun>,
    /// Whether a highlight that comes back takes the line that went on
    /// ([`SelectionAnimations::set_fly_on`]).
    fly_on: bool,
    /// The flight as its last frames drew it ([`SelectionAnimations::flying`]).
    drawn: Cell<Option<DrawnFlight>>,
    /// The latest moment a frame found the line's flight landed, with the moment its
    /// spring set off on that flight ([`SelectionAnimations::fly_line`]).
    landed: Cell<Option<(Instant, Instant)>>,
}

/// The line in flight as frames drew it: at the moment `at`, `drawn` (edges on whole
/// pixels), and what the frame before that moment drew, `before`.
#[derive(Debug, Clone, Copy)]
struct DrawnFlight {
    at: Instant,
    before: Option<[f32; 4]>,
    drawn: [f32; 4],
}

/// Where a flight's edges are drawn at a frame: where the spring has them (`spring`, on
/// whole pixels), but an edge that would show the same pixel as the frame before (`before`)
/// while it is not on its target (`to`) yet takes a pixel's step towards it, never past
/// it, and an edge that took such steps goes on from where it was drawn until the spring
/// passes it. So no frame of a flight shows an edge standing still before it lands: at
/// some 0.8 pixel a refresh in its last pixels, it stood on one for two refreshes.
fn drawn_edges(spring: [f32; 4], before: Option<[f32; 4]>, to: [f32; 4]) -> [f32; 4] {
    let Some(before) = before else {
        return spring;
    };
    let mut out = spring;
    for i in 0..4 {
        let (x, b, t) = (spring[i], before[i], to[i]);
        // A short edge can land by pixel stepping ahead of the spring.
        // Keep it there while longer edges finish, even on a short refresh.
        if x == t || b == t {
            out[i] = t;
            continue;
        }
        let dir = (t - x).signum();
        // Not past where the frame before drew it, towards the target, which that frame
        // had not reached: a pixel on from there.
        if (x - b) * dir <= 0.0 && (t - b) * dir > 0.0 {
            out[i] = b + dir;
        }
    }
    out
}

impl SelectionAnimations {
    /// The marks' animations; `enabled` is Windows' "Animation effects" setting.
    pub fn new(enabled: bool) -> SelectionAnimations {
        SelectionAnimations {
            enabled,
            omega: table::SPRING_PER_S,
            truth: Truth::None,
            shown_zone: None,
            next_zone: None,
            line: None,
            commit: None,
            label_in: None,
            ghost: None,
            closed: None,
            fade_light: true,
            light_run: None,
            fly_on: true,
            drawn: Cell::new(None),
            landed: Cell::new(None),
        }
    }

    /// Finish at the current selection. Turning effects back on must keep a lit
    /// zone in place until the pointer chooses another.
    pub fn set_enabled(&mut self, on: bool, now: Instant) {
        if self.enabled == on {
            return;
        }
        self.enabled = on;
        if !on {
            self.line = None;
            self.light_run = None;
            self.commit = None;
            self.label_in = None;
            self.ghost = None;
            self.closed = None;
            self.drawn.set(None);
            self.landed.set(None);
        } else if let Truth::Hover(rect) = self.truth {
            self.fly_line(rect, now, false, None);
        }
    }

    /// With `on` (the default), a highlight that comes back while the last one still fades
    /// where it went takes that one on: its line flies on to the window from where it is,
    /// at the opacity it has, and the light with it. Off, it comes in as from nothing, in
    /// place of the one that went (there is one line).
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

    /// A pointer hover lit `lit` on this monitor. Only a matching frame
    /// consumes it. Wheel steps and Window mode keep the ordinary spring.
    pub fn zone_hover(&mut self, window: u64, lit: Rect, chain: &[Zone], scale_percent: u32) {
        self.next_zone = ZoneTarget::at(window, lit, chain, scale_percent);
    }

    /// The selection is `selection` at `now`, at the bar's `scale_percent`: the marks set
    /// off after any change of what it shows.
    pub fn update(&mut self, selection: &Selection, scale_percent: u32, now: Instant) {
        if selection.zone().is_none() {
            self.shown_zone = None;
            self.next_zone = None;
        }
        self.show(Truth::of(selection), scale_percent, now);
    }

    /// The zone line at `now`, for its one drawer: coming in where there was none (faded
    /// in and closed in by the compositor), held, flying on a [`Spring`] from one window to
    /// another (picking up where it is and how fast it goes), and fading out where it went
    /// with nothing else to show; `None` once gone, and from the moment a click opens it
    /// into the selection's outline. With Windows' "Animation effects" off, on the window
    /// under the pointer, in full, or nothing.
    pub fn zone_line(&self, now: Instant) -> Option<ZoneLineView> {
        if !self.enabled {
            return match self.truth {
                Truth::Hover(r) => Some(ZoneLineView {
                    rect: r,
                    target: r,
                    entrance: None,
                    opacity: LineOpacity::full(now),
                }),
                _ => None,
            };
        }
        let l = self.line?;
        if l.opacity.to <= 0.0 && l.opacity.done(now) {
            return None;
        }
        let flight = match l.entrance {
            Some(_) => None,
            None => self.flying(now).map(whole),
        };
        Some(l.view(flight))
    }

    /// The zone line where it flies at `now`, on whole pixels; `None` while it comes in,
    /// rests, or there is none. Frames at later moments never draw an edge where the frame
    /// before drew it until it lands ([`drawn_edges`]); a frame at the same moment draws
    /// what the last one at that moment drew from the same frame before, and one at an
    /// earlier moment (a change set off in the past) the spring's place.
    fn flying(&self, now: Instant) -> Option<RectF> {
        let Some(l) = self.line.filter(|l| l.entrance.is_none()) else {
            self.drawn.set(None);
            return None;
        };
        let Some(at) = l.spring.moving_at(now) else {
            self.drawn.set(None);
            self.landed_at(&l, now);
            return None;
        };
        let spring = edges(on_pixels(at));
        let before = match self.drawn.get() {
            None => None,
            Some(d) if d.at == now => d.before,
            Some(d) if d.at < now => Some(d.drawn),
            Some(_) => return Some(rect(l.spring.cap_pixels(spring, None))),
        };
        let to = edges(on_pixels(l.spring.target()));
        let drawn = l.spring.cap_pixels(drawn_edges(spring, before, to), before);
        self.drawn.set(Some(DrawnFlight {
            at: now,
            before,
            drawn,
        }));
        // Drawn on its target: landed, though the spring still nears it.
        if drawn == to {
            self.landed_at(&l, now);
            return None;
        }
        Some(rect(drawn))
    }

    /// A frame at `now` found the flight of `l` landed.
    fn landed_at(&self, l: &LineState, now: Instant) {
        let since = l.spring.since;
        let at = match self.landed.get() {
            Some((at, s)) if s == since => at.max(now),
            _ => now,
        };
        self.landed.set(Some((at, since)));
    }

    /// Where the zone line is drawn at `now` while it is not coming in: in flight
    /// ([`Self::flying`]), on its target once landed there, or where its spring rests.
    fn line_at(&self, l: &LineState, now: Instant) -> RectF {
        self.flying(now)
            .unwrap_or_else(|| on_pixels(l.spring.target()))
    }

    /// The selection shows `to` from `now`.
    fn show(&mut self, to: Truth, scale_percent: u32, now: Instant) {
        let from = self.truth;
        let next = self
            .next_zone
            .take()
            .filter(|z| to == Truth::Hover(z.zone.rect));
        if to == from {
            if next.is_some() {
                self.shown_zone = next;
            }
            return;
        }
        let reach = self
            .shown_zone
            .zip(next)
            .filter(|(a, b)| a.peer(b))
            .map(|(_, b)| b.scale_percent);
        self.shown_zone = next;
        self.truth = to;
        if !self.enabled {
            self.line = None;
            return;
        }
        // What goes fades where it is.
        let goes = matches!(to, Truth::None | Truth::Drag(_) | Truth::Drawing);
        // The line that went, taken on by a highlight that comes back while it still fades
        // (with the light's fade, which it turns back with).
        let back = self.fly_on
            && self.fade_light
            && matches!((from, to), (Truth::None, Truth::Hover(_)))
            && self
                .line
                .is_some_and(|l| l.opacity.to <= 0.0 && !l.opacity.done(now));
        self.fade_the_light(from, to, back, now);
        match from {
            // The line stays where it is and fades out there; while it still came in, the
            // compositor closes it in on its window meanwhile.
            Truth::Hover(_) if goes => {
                let drawn = self.line.map(|l| self.line_at(&l, now));
                if let Some(l) = &mut self.line {
                    if l.entrance.is_none()
                        && let Some(at) = drawn
                    {
                        l.spring = Spring::new(self.omega, at, now);
                    }
                    l.opacity = l.opacity.towards(0.0, now);
                }
            }
            Truth::Selected(s) if goes => self.ghost = Some((MarksGhost::Selection(s), now)),
            _ => {}
        }
        // A selection's outline opens from the line: from this moment it is the marks'.
        if matches!(to, Truth::Selected(_) | Truth::Shape) {
            self.line = None;
        }
        match (from, to) {
            // Window to window, or back while the line that went still fades: it flies on
            // from where it is, with the speed it has; one that went turns back from the
            // opacity it got to.
            (Truth::Hover(_), Truth::Hover(r)) => self.fly_line(r, now, true, reach),
            (_, Truth::Hover(r)) if back => {
                self.fly_line(r, now, false, None);
                if let Some(l) = &mut self.line {
                    l.opacity = l.opacity.towards(1.0, now);
                }
            }
            // Started over over a window: the handles fade, and the line flies from the
            // selection to the window.
            (Truth::Selected(s), Truth::Hover(r)) => {
                self.ghost = Some((MarksGhost::Handles(s), now));
                let mut spring = Spring::new(self.omega, RectF::from(s), now);
                spring.retarget(RectF::from(r), now);
                self.line = Some(LineState {
                    spring,
                    opacity: LineOpacity::full(now),
                    entrance: None,
                    bars: None,
                });
            }
            // A highlight where there was none: it fades in and closes in on the window, in
            // place of any line that went.
            (_, Truth::Hover(r)) => {
                let out = dip_to_px(APPEAR_DIP, scale_percent) as f32;
                let mut spring = Spring::new(self.omega, RectF::from(r).grow(out), now);
                spring.retarget(RectF::from(r), now);
                self.line = Some(LineState {
                    spring,
                    opacity: LineOpacity {
                        from: 0.0,
                        to: 1.0,
                        since: now,
                    },
                    entrance: Some(now),
                    bars: None,
                });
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

    /// The line flies to `r` from `now`, from where it is (also from its way in) and with
    /// the speed it has. From a highlighted window (`from_window`), the bars' acrylic keeps
    /// showing the light on the window it was on until the flight lands
    /// ([`SelectionMotion::bars_light`]); a turn in flight keeps what it holds. A flight a
    /// frame already drew landed has landed, though `now` comes before that frame's
    /// moment (frames sample a refresh ahead): the bars' acrylic was repainted round its
    /// window then, so it holds that one.
    fn fly_line(&mut self, r: Rect, now: Instant, from_window: bool, reach: Option<u32>) {
        let shown_landed = self
            .line
            .zip(self.landed.get())
            .is_some_and(|(l, (at, since))| since == l.spring.since && at >= now);
        // Testing the flight by drawing it again can spend its final pixel
        // between frames. Keep the last frame's marks until one actually lands.
        let shown_flying = self.line.zip(self.drawn.get()).is_some_and(|(l, d)| {
            l.entrance.is_none() && d.at >= l.spring.since && d.drawn != l.spring.to
        });
        let flying = !shown_landed && (shown_flying || self.flying(now).is_some());
        match &mut self.line {
            Some(l) => {
                if !flying {
                    l.bars = from_window.then(|| whole(l.spring.target()));
                }
                if let Some(scale) = reach {
                    l.spring.retarget_peer(RectF::from(r), scale, now);
                } else {
                    l.spring.retarget(RectF::from(r), now);
                }
                l.entrance = None;
            }
            None => {
                self.line = Some(LineState {
                    spring: Spring::new(self.omega, RectF::from(r), now),
                    opacity: LineOpacity::full(now),
                    entrance: None,
                    bars: None,
                });
            }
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
                    .filter(|l| l.entrance.is_none())
                    .map_or(r, |l| whole(self.line_at(&l, now)));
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
        if self.enabled && matches!(self.truth, Truth::Hover(_)) {
            // A live hover always has a line heading to full opacity. Sample
            // its spring once, including the last pixel before landing.
            m.light = self.flying(now).map(whole);
            m.zone = self.line.map(|l| l.view(m.light));
            m.bars_light = m.light.and(self.line.and_then(|l| l.bars));
        } else {
            m.zone = self.zone_line(now);
        }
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
            Truth::None | Truth::Hover(_) | Truth::Drag(_) | Truth::Drawing => {}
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

    /// Whether anything still moves at `now` that needs frames: keep painting until it is
    /// false. The compositor runs the zone line's entrance and fades by itself, and the
    /// light's coming in; its flight takes a frame a refresh (with the light it lies on), and
    /// a light that goes holds the dim open until its end, which a frame closes.
    pub fn running(&self, now: Instant) -> bool {
        self.motion_and_running(now).1
    }

    /// Sample the marks and decide whether to request another frame from the
    /// same sample. Only the outgoing light needs frames during its fade.
    pub fn motion_and_running(&self, now: Instant) -> (SelectionMotion, bool) {
        let motion = self.motion(now);
        let mut m = motion;
        m.zone = None;
        m.light_fade = m.light_fade.filter(LightFade::goes);
        let running = m != SelectionMotion::SETTLED
            || (!matches!(self.truth, Truth::Hover(_)) && self.flying(now).is_some());
        (motion, running)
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

    /// Windows' "Animation effects" turned `on` or off: turned off, the crop marks are
    /// where they go at once.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.since = None;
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

/// The compositor's curves for the zone line coming in over `window` (pixels), `out` pixels
/// outside it at first ([`ZoneLineView::entrance`]): its scale about the window's centre
/// across and down, which keep the line's outer edge where its [`Spring`] has it (each edge
/// on its own spring, the same path for all four as they start equally far out and at rest,
/// aiming [`LAND_PX`] past the window), so a flight that starts on its way in goes on from
/// there: `1 + 2·r(t)/size`, `r(t) = (out + LAND_PX)·f(t) − LAND_PX` the pixels still to go,
/// `f(t) = (1 + ω(1 − KICK)t)·e^(−ωt)`, in cubic pieces, then 1 once on the window. Its fade in
/// is [`ZoneLineView::opacity`].
pub fn appear_curves(window: Rect, out: f32) -> (CubicCurve, CubicCurve) {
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
    (scale(window.width()), scale(window.height()))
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
        s.edges_at(now + t)[0].0 / 1000.0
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
    fn peer_edges_use_their_own_decay_and_turn_from_the_capped_span() {
        let start = Instant::now();
        let from = r(40., 80., 160., 148.);
        let to = r(240., 80., 360., 148.);
        let mut peer = Spring::new(table::SPRING_PER_S, from, start);
        peer.retarget_peer(to, 100, start);
        let reference = |rate| {
            let mut s = Spring::new(rate, from, start);
            s.retarget(to, start);
            s
        };
        let front = reference(table::ZONE_REACH.front_per_s);
        let back = reference(table::ZONE_REACH.back_per_s);
        for ms in 0..=240 {
            let t = start + Duration::from_millis(ms);
            let at = peer.at(t);
            assert_eq!(at.left, back.at(t).left);
            assert_eq!(at.right, front.at(t).right);
            assert_eq!((at.top, at.bottom), (from.top, from.bottom));
        }

        for scale in [100, 125, 150, 175, 200, 300] {
            let mut jump = Spring::new(table::SPRING_PER_S, from, start);
            jump.retarget_peer(r(1240., 80., 1360., 148.), scale, start);
            let turn = start + Duration::from_millis(30);
            let at = jump.at(turn);
            let cap = dip_to_px(table::ZONE_REACH.cap_dip, scale) as f32;
            assert!((at.right - at.left - 120. - cap).abs() < 0.001);
            let edges = jump.edges_at(turn);
            assert_eq!(edges[0].1, edges[2].1);
            jump.retarget_peer(from, scale, turn);
            let again = jump.at(turn);
            assert!((again.left - at.left).abs() < 0.001);
            assert!((again.right - at.right).abs() < 0.001);
            let first = jump.at(turn + FRAME);
            assert!(first.left < again.left && first.right < again.right);
            assert_eq!(jump.at(turn + Duration::from_secs(1)), from);
        }
    }

    #[test]
    fn a_reversal_still_ahead_of_the_outline_does_not_fold_it_to_a_sliver() {
        let start = Instant::now();
        let card = |x| r(x, 36., x + 60., 72.);
        let mut spring = Spring::new(table::SPRING_PER_S, card(-1800.), start);
        spring.retarget_peer(card(1800.), 100, start);
        let turn = start + Duration::from_millis(8);
        let target = card(1690.);
        assert!(spring.at(turn).right < target.left);
        spring.retarget_peer(target, 100, turn);
        let mut last = spring.at(turn);
        for n in 1..=240 {
            let at = spring.at(turn + Duration::from_millis(n));
            assert!(at.left >= last.left && at.right >= last.right);
            let width = at.right - at.left;
            let limit = 60. + table::ZONE_REACH.cap_dip + 0.001;
            assert!((59.5..=limit).contains(&width), "at {n} ms: {at:?}");
            last = at;
        }
        assert_eq!(last, target);
    }

    #[test]
    fn turning_onto_the_middle_card_spends_the_remaining_reach() {
        let start = Instant::now();
        let card = |n: f32| r(n * 208., 0., n * 208. + 190., 123.);
        let turn = start + Duration::from_millis(26);
        let target = card(1.);
        let crossing = |peer: bool| {
            let mut s = Spring::new(table::SPRING_PER_S, card(0.), start);
            if peer {
                s.retarget_peer(card(2.), 100, start);
                s.retarget_peer(target, 100, turn);
            } else {
                s.retarget(card(2.), start);
                s.retarget(target, turn);
            }
            let left = |at: RectF| {
                (target.left - at.left)
                    .abs()
                    .max((target.right - at.right).abs())
            };
            let travel = left(s.at(turn));
            (0..=200)
                .find(|ms| left(s.at(turn + Duration::from_millis(*ms))) <= travel * 0.05)
                .expect("crosses 95%")
        };
        let plain = crossing(false);
        let peer = crossing(true);
        assert!(peer <= plain + 10, "peer {peer} ms, plain {plain} ms");
    }

    #[test]
    fn a_brief_detour_returns_the_stretched_outline_to_the_middle_card() {
        let start = Instant::now();
        let card = |n: f32| r(n * 208., 60., n * 208. + 204., 112.);
        let target = card(1.);
        let turn = start + Duration::from_millis(50);
        let crossing = |peer: bool| {
            let mut s = Spring::new(table::SPRING_PER_S, card(0.), start);
            for (ms, to) in [(0, target), (44, card(2.)), (50, target)] {
                let at = start + Duration::from_millis(ms);
                let before = s.at(at);
                if peer {
                    s.retarget_peer(to, 100, at);
                } else {
                    s.retarget(to, at);
                }
                assert_eq!(s.at(at), before);
            }
            let error = |n: u64| {
                let at = s.at(turn + Duration::from_micros(n * 100));
                (at.left - target.left)
                    .abs()
                    .max((at.right - target.right).abs())
            };
            let tolerance = 0.05 * error(0);
            (0..=2000).find(|&n| error(n) <= tolerance).unwrap()
        };
        let (old, new) = (crossing(false), crossing(true));
        assert!(new <= old + 100, "tenths of a ms: {old} to {new}");
    }

    #[test]
    fn braking_onto_a_nearer_peer_keeps_up_and_lands_softly() {
        let start = Instant::now();
        for (size, far, near, ms) in [(440., 5., 3., 30), (1280., 5., 2., 18), (208., 2., 1., 19)] {
            let at = |i: f32| r(i * size, 60., (i + 1.) * size - 4., 112.);
            let turn = start + Duration::from_millis(ms);
            let goal = at(near);
            let remaining = |line: RectF| {
                (line.left - goal.left)
                    .abs()
                    .max((line.right - goal.right).abs())
            };
            let mut plain = Spring::new(table::SPRING_PER_S, at(0.), start);
            plain.retarget(at(far), start);
            plain.retarget(goal, turn);
            let mut peer = Spring::new(table::SPRING_PER_S, at(0.), start);
            peer.retarget_peer(at(far), 100, start);
            let before = peer.at(turn);
            peer.retarget_peer(goal, 100, turn);
            assert_eq!(peer.at(turn), before);

            let crossing = |line: &Spring| {
                let tolerance = 0.05 * remaining(line.at(turn));
                (0..=2000)
                    .find(|n| {
                        remaining(line.at(turn + Duration::from_micros(n * 100))) <= tolerance
                    })
                    .unwrap()
            };
            let (old, new) = (crossing(&plain), crossing(&peer));
            assert!(
                new <= old + 100,
                "{size} DIP, in tenths of a ms: {old} to {new}"
            );

            let end = (0..=2000)
                .map(|n| turn + Duration::from_micros(n * 100))
                .find(|&at| peer.seated(at))
                .unwrap();
            let last = peer.at(end - Duration::from_secs_f32(1. / 240.));
            assert!(
                remaining(last).round() <= 2.,
                "{size} DIP, {last:?} to {goal:?}"
            );
        }
    }

    #[test]
    fn an_ordinary_retarget_after_a_peer_uses_the_original_spring() {
        let now = Instant::now();
        let from = r(0., 0., 100., 100.);
        let to = r(400., 0., 500., 100.);
        let mut spring = Spring::new(table::SPRING_PER_S, from, now);
        spring.retarget_peer(to, 150, now);
        let back = now + Duration::from_secs(1);
        spring.retarget(from, back);
        let mut plain = Spring::new(table::SPRING_PER_S, to, back);
        plain.retarget(from, back);
        for n in 0..=50 {
            assert_eq!(spring.at(back + FRAME * n), plain.at(back + FRAME * n));
        }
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
        let before = s.edges_at(turn)[0];
        assert!(before.0 > 200.0 && before.1 > 0.0, "{before:?}");
        // Back the other way: from where it is, with the speed it had capped.
        s.retarget(r(200.0, 0.0, 300.0, 100.0), turn);
        assert_eq!(s.edges_at(turn)[0].0, before.0);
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
            let side = (s.edges_at(at)[0].0 - goal).signum();
            for n in 1..200u32 {
                let x = s.edges_at(at + FRAME * n)[0].0;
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

    /// The zone line at `now`; it must be there.
    #[track_caller]
    fn zone(a: &SelectionAnimations, now: Instant) -> ZoneLineView {
        a.zone_line(now).expect("a zone line")
    }

    #[test]
    fn effects_change_settles_the_zone_without_replaying() {
        let now = Instant::now();
        let mut marks = SelectionAnimations::new(true);
        marks.show(Truth::Hover(LEFT), 100, now);
        marks.show(Truth::Hover(RIGHT), 100, now);
        assert!(marks.running(now));
        marks.set_enabled(false, now);
        assert_eq!(zone(&marks, now).rect, RIGHT);
        assert!(!marks.running(now));
        marks.set_enabled(true, now);
        assert_eq!(zone(&marks, now).rect, RIGHT);
        assert!(!marks.running(now));
    }

    #[test]
    fn only_a_hover_between_peers_reaches_and_it_uses_the_destination_scale() {
        let start = Instant::now();
        let hop = start + Duration::from_millis(300);
        let at = hop + Duration::from_millis(30);
        let part = |rect, control| Zone {
            rect,
            control,
            kind: ZoneKind::Part,
            depth: 0,
            raw_depth: 0,
        };
        let row = part(LEFT.union(&RIGHT), 50_008);
        let a = part(LEFT, 50_007);
        let b = part(RIGHT, 50_007);
        let mut marks = SelectionAnimations::new(true);
        marks.zone_hover(1, a.rect, &[row, a], 100);
        marks.show(Truth::Hover(a.rect), 100, start);
        assert!(zone(&marks, start).entrance.is_some());

        let width = |mut m: SelectionAnimations, to: Rect| {
            m.show(Truth::Hover(to), 100, hop);
            let f = m.motion(at);
            let drawn = f.zone.unwrap().rect;
            assert_eq!(f.light, Some(drawn));
            drawn.width()
        };
        // Wheel steps, other roles and other windows take the ordinary spring.
        assert_eq!(width(marks.clone(), b.rect), a.rect.width());
        for (window, target) in [(2, b), (1, part(RIGHT, 50_000))] {
            let mut other = marks.clone();
            other.zone_hover(window, target.rect, &[row, target], 200);
            assert_eq!(width(other, target.rect), a.rect.width());
        }
        // An intervening hit was never painted. Leave from the last frame's row.
        marks.zone_hover(2, b.rect, &[row, b], 100);
        marks.zone_hover(1, b.rect, &[row, b], 200);
        let extra = dip_to_px(table::ZONE_REACH.cap_dip, 200) as u32;
        assert_eq!(width(marks, b.rect), a.rect.width() + extra);
    }

    #[test]
    fn rounding_the_two_edges_cannot_add_a_pixel_to_the_reach() {
        let start = Instant::now();
        let hop = start + Duration::from_millis(300);
        let mut m = SelectionAnimations::new(true);
        let from = Rect {
            left: 30,
            right: 165,
            top: 375,
            bottom: 555,
        };
        m.show(Truth::Hover(from), 150, start);
        m.fly_line(from.translate(480, 0), hop, true, Some(150));
        // Sample each time as the first frame after the hop, including
        // places where one edge is either side of the rounding boundary.
        for n in 1..=1_000 {
            let frame = m.clone().motion(hop + Duration::from_micros(n * 100));
            let ink = frame.zone.unwrap().rect;
            let max = from.width() + dip_to_px(table::ZONE_REACH.cap_dip, 150) as u32;
            assert!(ink.width() <= max, "{n} tenths of a ms: {ink:?}");
        }
    }

    #[test]
    fn matching_controls_in_neighbouring_cards_reach_but_unrelated_groups_do_not() {
        let start = Instant::now();
        let hop = start + Duration::from_millis(300);
        let part = |rect, control| Zone {
            rect,
            control,
            kind: ZoneKind::Part,
            depth: 0,
            raw_depth: 0,
        };
        let grid = part(LEFT.union(&RIGHT), 50_026);
        let a = part(
            Rect {
                bottom: 200,
                ..LEFT
            },
            50_005,
        );
        let b = part(
            Rect {
                bottom: 300,
                ..RIGHT
            },
            50_005,
        );
        let mut marks = SelectionAnimations::new(true);
        marks.zone_hover(1, a.rect, &[grid, part(LEFT, 50_026), a], 100);
        marks.show(Truth::Hover(a.rect), 100, start);

        let cap = dip_to_px(table::ZONE_REACH.cap_dip, 100) as u32;
        for (parent, extra) in [(50_026, cap), (50_008, 0)] {
            let mut m = marks.clone();
            m.zone_hover(1, b.rect, &[grid, part(RIGHT, parent), b], 100);
            m.show(Truth::Hover(b.rect), 100, hop);
            let at = zone(&m, hop + Duration::from_millis(30)).rect;
            assert_eq!(at.width(), a.rect.width() + extra);
        }
    }

    #[test]
    fn a_highlight_fades_in_and_closes_in_on_the_compositor_with_no_frame() {
        let now = Instant::now();
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Hover(LEFT), 150, now);
        let z = zone(&a, now);
        // On its window, closed in from outside it by the compositor, fading in from nothing.
        assert_eq!((z.rect, z.target, z.entrance), (LEFT, LEFT, Some(now)));
        assert_eq!(
            (z.opacity.from, z.opacity.to, z.opacity.since),
            (0.0, 1.0, now)
        );
        assert!((z.opacity.at(now + MARKS_FADE / 2) - 0.5).abs() < 0.01);
        // The marks show nothing of it, and no frame is asked for.
        assert_eq!(a.motion(now).light, None);
        assert!(!a.running(now));
        assert!(!a.running(now + MARKS_FADE / 2));
        // Held: the same line, the same curves, whenever asked.
        assert_eq!(a.zone_line(now + Duration::from_secs(1)), Some(z));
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
        // The zone line is gone in the click's frame: the selection's outline opens from it,
        // solid, the handles not grown yet.
        assert_eq!(m.zone, None);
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
        // Started over over a window: the handles fade, and the line flies from the
        // selection to the window, in full.
        let over = now + Duration::from_secs(1);
        a.show(Truth::Hover(RIGHT), 100, over);
        let m = a.motion(over);
        assert_eq!(m.ghost, Some((MarksGhost::Handles(LEFT), 1.0)));
        let z = m.zone.expect("the line");
        assert_eq!((z.rect, z.target, z.entrance), (LEFT, RIGHT, None));
        assert_eq!(z.opacity, LineOpacity::full(over));
        // The pointer leaves the last window: its line fades where it is, and stays there.
        let gone = over + FRAME * 2;
        let at = zone(&a, gone).rect;
        a.show(Truth::None, 100, gone);
        let z = zone(&a, gone);
        assert_eq!((z.rect, z.target), (at, at));
        assert_eq!((z.opacity.from, z.opacity.to), (1.0, 0.0));
        assert_eq!(zone(&a, gone + MARKS_FADE / 2).rect, at);
        assert_eq!(a.zone_line(gone + MARKS_FADE), None);
        assert!(!a.running(gone + MARKS_FADE));
    }

    #[test]
    fn a_single_frame_sample_matches_checking_then_drawing_the_highlight() {
        let start = Instant::now();
        let mut separate = SelectionAnimations::new(true);
        separate.set_light_fade(true);
        separate.set_fly_on(true);
        let mut together = separate.clone();
        for i in 0..120 {
            let now = start + FRAME * i;
            let truth = match i {
                0..8 | 20..24 => Truth::Hover(LEFT),
                24..28 | 80.. => Truth::None,
                _ => Truth::Hover(RIGHT),
            };
            separate.show(truth, 150, now);
            together.show(truth, 150, now);
            let at = now + FRAME;
            let moving = separate.running(at);
            let marks = separate.motion(at);
            assert_eq!(
                together.motion_and_running(at),
                (marks, moving),
                "frame {i}"
            );
            assert_eq!(marks.zone, separate.zone_line(at));
        }
    }

    #[test]
    fn the_light_flies_with_the_line_on_whole_pixels_and_lands_on_the_window() {
        let now = Instant::now();
        let mut a = SelectionAnimations::new(true);
        // Appearing: the light is on the window at once while the line closes in.
        a.show(Truth::Hover(LEFT), 150, now);
        assert_eq!(a.motion(now).light, None);
        let moved = now + Duration::from_secs(1);
        a.show(Truth::Hover(RIGHT), 150, moved);
        let mut seated = None;
        for n in 0..240u32 {
            let m = a.motion(moved + FRAME * n);
            let z = m.zone.expect("the line");
            assert_eq!((z.target, z.entrance), (RIGHT, None), "frame {n}");
            match m.light {
                // One piece: the light is the line's rectangle, on whole pixels.
                Some(light) => assert_eq!(light, z.rect, "frame {n}"),
                None => {
                    assert_eq!(z.rect, RIGHT, "frame {n}");
                    seated = Some(n);
                    break;
                }
            }
            assert!(a.running(moved + FRAME * n), "frame {n}");
        }
        // In the change's frame both are still on the window left; mid-flight between them.
        assert_eq!(a.motion(moved).light, Some(LEFT));
        let mid = a
            .motion(moved + Duration::from_secs_f32(1.0 / a.omega))
            .light;
        assert!(mid.is_some_and(|m| m.left > LEFT.left && m.left < RIGHT.left));
        assert!(seated.is_some());
        assert!(!a.running(moved + Duration::from_secs(1)));
    }

    #[test]
    fn a_glide_lands_on_whole_pixels_without_a_late_last_step() {
        // The refreshes (240 Hz) at which the line, on whole pixels, shows somewhere new,
        // until it rests.
        fn steps(a: &SelectionAnimations, from: Instant) -> Vec<u32> {
            let mut shown = None;
            let mut steps = Vec::new();
            for n in 0..240u32 {
                let now = from + FRAME * n;
                let at = a.zone_line(now).map(|z| z.rect);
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
            let steps = steps(&a, moved);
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
            assert_eq!(
                a.zone_line(moved + Duration::from_secs(1)).map(|z| z.rect),
                Some(to)
            );
        }
    }

    #[test]
    fn short_edges_stay_landed_while_the_other_edges_travel() {
        let start = Instant::now();
        let moved = start + Duration::from_secs(1);
        // The last cadence averages 240 Hz with an unevenly timed frame.
        for intervals in [[4167; 4], [2778; 4], [2083; 4], [4167, 2000, 3000, 7500]] {
            for dx in 1..=16 {
                let mut a = SelectionAnimations::new(true);
                let to = Rect {
                    left: LEFT.left + dx,
                    right: LEFT.right + 800,
                    ..LEFT
                };
                a.show(Truth::Hover(LEFT), 150, start);
                a.show(Truth::Hover(to), 150, moved);
                let mut last = LEFT.left;
                let mut at = moved;
                for frame in 0..120 {
                    let x = a.zone_line(at).unwrap().rect.left;
                    assert!(
                        (last..=to.left).contains(&x),
                        "{intervals:?}, {dx}px, frame {frame}: {last} -> {x}"
                    );
                    last = x;
                    at += Duration::from_micros(intervals[frame % 4]);
                }
                assert_eq!(last, to.left);
            }
        }
    }

    /// At 240 Hz, every frame of a flight shows the line somewhere new until it is on its
    /// window, long flights and short, whatever the phase; then it stays, with nothing
    /// left running. Drawn where the spring has it, the last pixels came two refreshes
    /// apart (the line stood still for a refresh just before it landed).
    #[test]
    fn a_flight_never_shows_the_same_place_twice_before_it_lands() {
        let now = Instant::now();
        for d in [8, 20, 40, 90, 250, 800] {
            let to = Rect {
                left: LEFT.left + d,
                top: LEFT.top + d / 2,
                right: LEFT.right + d,
                bottom: LEFT.bottom + d / 3,
            };
            for phase in 0..8u32 {
                let mut a = SelectionAnimations::new(true);
                a.show(Truth::Hover(LEFT), 150, now);
                let moved = now + Duration::from_secs(1) + FRAME * phase / 8;
                a.show(Truth::Hover(to), 150, moved);
                let mut shown = a.zone_line(moved).map(|z| z.rect);
                let mut n = 1;
                while shown != Some(to) {
                    let at = moved + FRAME * n;
                    let now_shown = a.zone_line(at).map(|z| z.rect);
                    assert_ne!(
                        now_shown, shown,
                        "{d} px, phase {phase}: still at refresh {n}"
                    );
                    shown = now_shown;
                    n += 1;
                    assert!(n < 240, "{d} px, phase {phase}: not landed");
                }
                let at = moved + FRAME * n;
                assert_eq!(a.zone_line(at).map(|z| z.rect), Some(to));
                assert!(!a.running(at), "{d} px, phase {phase}: still running");
            }
        }
    }

    #[test]
    fn turning_before_the_last_pixel_keeps_the_marks_on_the_last_painted_window() {
        let start = Instant::now();
        let hop = start + Duration::from_secs(1);
        let to = LEFT.translate(700, 0);
        for reach in [Some(150), None] {
            let mut a = SelectionAnimations::new(true);
            a.show(Truth::Hover(LEFT), 150, start);
            a.fly_line(to, hop, true, reach);
            for n in 1..=240 {
                let at = hop + FRAME * n;
                let frame = a.motion(at);
                if frame.light.is_none() {
                    assert!(n > 1);
                    break;
                }
                assert!(n < 240);
                // The next input arrives just after the last sample. Only
                // the next frame may take the line through its final pixel.
                let mut turn = a.clone();
                let next = at + Duration::from_nanos(1);
                turn.fly_line(to.translate(700, 0), next, true, reach);
                let changed = turn.motion(next + FRAME);
                assert_eq!(changed.bars_light, Some(LEFT), "frame {n}, reach {reach:?}");
            }
        }
    }

    /// Frames sample the marks a refresh ahead, so the frame that shows a flight landed
    /// (the bars' acrylic repainted round the window it landed on) is sampled at a moment
    /// the spring has not reached yet; a crossing that sets off before that moment holds
    /// the light where it landed, not where the flight before began: the bars' acrylic
    /// stays as that frame painted it.
    #[test]
    fn a_crossing_right_after_a_landing_holds_the_light_where_it_landed() {
        let now = Instant::now();
        let far = Rect {
            left: 1400,
            top: 0,
            right: 2000,
            bottom: 600,
        };
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Hover(LEFT), 150, now);
        let moved = now + Duration::from_secs(1);
        a.show(Truth::Hover(RIGHT), 150, moved);
        assert_eq!(a.motion(moved + FRAME).bars_light, Some(LEFT));
        // The first frame that shows it landed.
        let mut n = 1;
        while a.motion(moved + FRAME * n).light.is_some() {
            n += 1;
            assert!(n < 240, "not landed");
        }
        let landed = moved + FRAME * n;
        assert_eq!(a.motion(landed).bars_light, None);
        // A crossing a moment later takes that frame's place: set off a refresh before it,
        // sampled at its moment.
        a.show(Truth::Hover(far), 150, landed - FRAME);
        let m = a.motion(landed);
        assert!(m.light.is_some(), "the new flight shows");
        assert_eq!(m.bars_light, Some(RIGHT));
    }

    /// While a zone flight holds `bars_light` constant, the marks layer's hash stays
    /// identical across every in-flight frame so `paint_windows` skips `footprint`,
    /// `changed_parts`, and swap-chain pacing checks, then changes once on landing.
    #[test]
    fn flight_keeps_marks_hash_constant_until_landing() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::Hasher;

        let hash_of = |m: &SelectionMotion| {
            let mut h = DefaultHasher::new();
            m.hash_into(&mut h);
            h.finish()
        };
        let now = Instant::now();
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Hover(LEFT), 150, now);
        let moved = now + Duration::from_secs(1);
        a.show(Truth::Hover(RIGHT), 150, moved);

        let first = a.motion(moved + FRAME);
        assert!(first.light.is_some());
        assert_eq!(first.bars_light, Some(LEFT));
        let flight_hash = hash_of(&first);

        let mut in_flight_frames = 0u32;
        let mut n = 1;
        loop {
            let m = a.motion(moved + FRAME * n);
            if m.light.is_none() {
                assert_eq!(m.bars_light, None);
                assert_ne!(
                    hash_of(&m),
                    flight_hash,
                    "landing must change the marks hash so bar acrylic updates"
                );
                break;
            }
            assert_eq!(
                hash_of(&m),
                flight_hash,
                "frame {n} in flight must keep the marks hash constant"
            );
            in_flight_frames += 1;
            n += 1;
            assert!(n < 240, "flight did not land");
        }
        assert!(in_flight_frames >= 5, "expected multi-frame flight");
    }

    #[test]
    fn a_mid_flight_reversal_turns_towards_the_new_target_immediately() {
        let now = Instant::now();
        let mut s = Spring::new(table::SPRING_PER_S, r(0.0, 0.0, 100.0, 100.0), now);
        s.retarget(r(1000.0, 0.0, 1100.0, 100.0), now);
        let turn = now + Duration::from_millis(25);
        let at_turn = s.edges_at(turn)[0].0;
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
        let m = a.motion(now);
        // The line on the window under the pointer, in full, at once.
        assert_eq!(
            m.zone.map(|z| (z.rect, z.entrance, z.opacity)),
            Some((RIGHT, None, LineOpacity::full(now)))
        );
        assert_eq!(
            SelectionMotion { zone: None, ..m },
            SelectionMotion::SETTLED
        );
        a.show(Truth::Selected(RIGHT), 100, now);
        a.show(Truth::None, 100, now);
        assert_eq!(a.motion(now), SelectionMotion::SETTLED);
        assert!(!a.running(now));
    }

    #[test]
    fn a_line_coming_in_flown_elsewhere_goes_on_from_where_its_entrance_got_to() {
        let now = Instant::now();
        let ms = |n: u64| now + Duration::from_millis(n);
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Hover(LEFT), 150, now);
        // The pointer goes to another window mid-way: the line flies on from where the
        // compositor's close-in has it (the spring it follows), its fade not restarted.
        let mut spring = Spring::new(
            table::SPRING_PER_S,
            RectF::from(LEFT).grow(appear_out_px(150)),
            now,
        );
        spring.retarget(RectF::from(LEFT), now);
        a.show(Truth::Hover(RIGHT), 150, ms(30));
        let z = zone(&a, ms(30));
        assert_eq!((z.entrance, z.target), (None, RIGHT));
        assert_eq!(z.rect, whole(on_pixels(spring.at(ms(30)))));
        assert_eq!(
            z.opacity,
            LineOpacity {
                from: 0.0,
                to: 1.0,
                since: now
            }
        );
        // From now on it takes a frame a refresh until it rests on the window.
        assert!(a.running(ms(34)));
        assert!(!a.running(ms(1000)));
    }

    #[test]
    fn the_light_comes_in_and_goes_with_the_lines_fade_on_the_compositor() {
        let now = Instant::now();
        let ms = |n: u64| now + Duration::from_millis(n);
        let mut a = SelectionAnimations::new(true);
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
        let mut a = SelectionAnimations::new(true);
        a.show(Truth::Hover(LEFT), 100, now);
        let went = ms(500);
        a.show(Truth::None, 100, went);
        // Another window lights a quarter of the way into its fade.
        let back = went + MARKS_FADE / 4;
        a.show(Truth::Hover(RIGHT), 100, back);
        let m = a.motion(back);
        // One line, the one that went: where it was, at the opacity it had, rising again;
        // no entrance, no ghost.
        let z = m.zone.expect("the line");
        assert_eq!((z.rect, z.target, z.entrance), (LEFT, RIGHT, None));
        assert!(
            (z.opacity.from - 0.75).abs() < 0.01 && z.opacity.to == 1.0,
            "{z:?}"
        );
        assert_eq!(m.light, Some(LEFT));
        assert_eq!(m.ghost, None);
        // The light's cover turns back from where it got to, over the light as it flies.
        let f = m.light_fade.expect("turns back");
        assert!((f.from - 0.25).abs() < 0.01 && f.to == 0.0, "{f:?}");
        assert_eq!(f.rect, LEFT);
        // It flies to the other window, line and light as one, the opacity only rising.
        let (mut left, mut opacity) = (LEFT.left, z.opacity.at(back));
        for t in 1..=60 {
            let at = back + FRAME * t;
            let m = a.motion(at);
            let z = m.zone.expect("the line");
            assert!(z.rect.left >= left && z.rect.left <= RIGHT.left, "{z:?}");
            assert_eq!(m.light.unwrap_or(RIGHT), z.rect);
            if let Some(f) = m.light_fade {
                assert_eq!(f.rect, z.rect, "the cover lies on the light");
            }
            let o = z.opacity.at(at);
            assert!(o >= opacity, "{o} after {opacity}");
            (left, opacity) = (z.rect.left, o);
        }
        assert!(!a.running(ms(1200)));
        assert_eq!(zone(&a, ms(1200)).rect, RIGHT);
        // The same window again, mid-fade: the line turns back where it is.
        a.show(Truth::None, 100, ms(2000));
        a.show(Truth::Hover(RIGHT), 100, ms(2000) + MARKS_FADE / 2);
        let z = zone(&a, ms(2000) + MARKS_FADE / 2);
        assert_eq!((z.rect, z.entrance), (RIGHT, None));
        assert!((z.opacity.from - 0.5).abs() < 0.01 && z.opacity.to == 1.0);
        // Once its fade is over, a highlight comes in as from nothing.
        a.show(Truth::None, 100, ms(3000));
        let later = ms(3000) + MARKS_FADE + FRAME;
        a.show(Truth::Hover(LEFT), 100, later);
        let m = a.motion(later);
        assert_eq!(m.light_fade.map(|f| (f.rect, f.from)), Some((LEFT, 1.0)));
        assert_eq!(m.light, None, "the light is on its window at once");
        assert_eq!(m.zone.and_then(|z| z.entrance), Some(later));
        // Switched off: the other comes in as from nothing, in place of the one that went.
        let mut off = SelectionAnimations::new(true);
        off.set_fly_on(false);
        off.show(Truth::Hover(LEFT), 100, now);
        off.show(Truth::None, 100, ms(500));
        let lit = ms(500) + MARKS_FADE / 4;
        off.show(Truth::Hover(RIGHT), 100, lit);
        let m = off.motion(lit);
        assert_eq!(
            m.zone.map(|z| (z.rect, z.entrance, z.opacity.from)),
            Some((RIGHT, Some(lit), 0.0))
        );
        assert_eq!(m.light_fade.map(|f| (f.rect, f.from)), Some((RIGHT, 1.0)));
    }

    /// Every hand-off the zone line went through before it had one drawer (the overlay's log
    /// of 2026-12-12: settle, leave, hold's end, warm flight, fly-on, taken back mid-entrance,
    /// Space, a press, the exit's leave), as one run: at every refresh there is one line or
    /// none, never a copy in the marks, and once a fade is over nothing is left where a line
    /// was.
    #[test]
    fn the_zone_line_has_one_drawer_through_every_hand_off() {
        let now = Instant::now();
        let ms = |n: u64| now + Duration::from_millis(n);
        let a_zone = Rect {
            left: 340,
            top: 342,
            right: 672,
            bottom: 1281,
        };
        let b_zone = Rect {
            left: 340,
            top: 342,
            right: 2060,
            bottom: 469,
        };
        let mut a = SelectionAnimations::new(true);
        let steps: [(u64, Truth); 13] = [
            (0, Truth::Hover(a_zone)),       // settle: comes in
            (400, Truth::None),              // leave: fades where it is
            (900, Truth::Hover(a_zone)),     // lit again from nothing
            (1000, Truth::Hover(b_zone)),    // taken back mid-entrance: flies from its way in
            (1400, Truth::None),             // hold's end
            (1420, Truth::Hover(a_zone)),    // fly-on while it fades
            (1500, Truth::Hover(b_zone)),    // warm flight
            (1900, Truth::None),             // Space mutes: leaves
            (1930, Truth::Hover(b_zone)),    // Space again mid-leave: back
            (2300, Truth::Drag(b_zone)),     // a press that drags: leaves where it is
            (2700, Truth::Hover(a_zone)),    // released elsewhere and started over
            (3100, Truth::Selected(a_zone)), // a click: the selection's outline takes it
            (3500, Truth::None),
        ];
        let mut t = 0;
        for (i, (at, truth)) in steps.iter().enumerate() {
            let until = steps.get(i + 1).map_or(*at + 600, |s| s.0);
            a.show(*truth, 150, ms(*at));
            while t < until {
                let when = ms(t);
                let z = a.motion(when).zone;
                match truth {
                    // Lit: the one line goes to what is lit, from wherever it was.
                    Truth::Hover(r) => assert_eq!(z.map(|z| z.target), Some(*r), "{t} ms"),
                    // A click: the selection's outline took it at once.
                    Truth::Selected(_) => assert_eq!(z, None, "{t} ms"),
                    // Nothing lit: it fades where it went, then is gone.
                    _ => {
                        let left = ms(*at) + MARKS_FADE;
                        if when >= left {
                            assert_eq!(z, None, "{t} ms: left behind");
                        } else if let Some(z) = z {
                            assert_eq!((z.rect, z.opacity.to), (z.target, 0.0), "{t} ms");
                        }
                    }
                }
                t += 4;
            }
        }
        // A click took it: none, and none after the last leave.
        assert_eq!(a.zone_line(ms(3200)), None);
        assert_eq!(a.zone_line(ms(4100)), None);
        assert!(!a.running(ms(4100)));
    }

    #[test]
    fn the_compositors_scale_keeps_the_lines_outer_edge_where_the_spring_has_it() {
        let now = Instant::now();
        let out = appear_out_px(150);
        let (sx, sy) = appear_curves(LEFT, out);
        let opacity = LineOpacity {
            from: 0.0,
            to: 1.0,
            since: now,
        }
        .curve();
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
