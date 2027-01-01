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

use super::motion::{CLOSE, TOOLBAR_SLIDE, linear, popup_slide};
use crate::easing::{CubicCurve, CubicPiece, decelerate};

/// How long a mark takes to fade in or out, linear; the handles' opacity as they grow, and
/// the dashes closing back into the line when the selection is started over (decelerate).
pub const MARKS_FADE: Duration = Duration::from_millis(table::FASTER_MS);
/// How long the handles take to grow out of the corners, the line to open into dashes and
/// a freeform shape's inside to light up, on decelerate.
pub(crate) const MARKS_GROW: Duration = Duration::from_millis(table::FAST_MS);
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
    opacity: LineOpacity,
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
    /// The light's fade under way.
    light_run: Option<LightRun>,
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
            light_run: None,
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
        Some(l.view(self.flying(now).map(whole)))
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
        let back = matches!((from, to), (Truth::None, Truth::Hover(_)))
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
        self.light_run = match (from, to) {
            (Truth::None, Truth::Hover(r)) => {
                let from = match run {
                    Some(l) if l.at == Some(r) || (back && l.at.is_some()) => l.opacity.at(now),
                    _ => 1.0,
                };
                Some(LightRun {
                    at: None,
                    opacity: LineOpacity {
                        from,
                        to: 0.0,
                        since: now,
                    },
                })
            }
            (Truth::Hover(r), Truth::None) => {
                let at = self
                    .line
                    .filter(|l| l.entrance.is_none())
                    .map_or(r, |l| whole(self.line_at(&l, now)));
                let from = run.map_or(0.0, |l| l.opacity.at(now));
                Some(LightRun {
                    at: Some(at),
                    opacity: LineOpacity {
                        from,
                        to: 1.0,
                        since: now,
                    },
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
        m.light_fade = self
            .light_run
            .filter(|l| !l.opacity.done(now))
            .and_then(|l| {
                let rect = match (l.at, self.truth) {
                    (Some(at), Truth::None) => at,
                    (None, Truth::Hover(r)) => m.light.unwrap_or(r),
                    (None, Truth::Selected(s)) => s,
                    _ => return None,
                };
                Some(LightFade {
                    rect,
                    opacity: l.opacity.at(now),
                    from: l.opacity.from,
                    to: l.opacity.to,
                    since: l.opacity.since,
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
    CubicCurve {
        pieces: vec![CubicPiece {
            begin: 0.0,
            constant: 1.0,
            linear: -1.0 / MARKS_FADE.as_secs_f32(),
            quadratic: 0.0,
            cubic: 0.0,
        }],
        duration: MARKS_FADE.as_secs_f64(),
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
    let out = f64::from(out);
    let land = f64::from(LAND_PX);
    let reach = out + land;
    // On the window when what is left of the way to its aim is `LAND_PX` (the marks' spring,
    // drawn on whole pixels, stops half a pixel sooner): `f` falls from 1 to 0, so halve the
    // bracket.
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if reach * f(mid) > land {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let scale = |size: u32| {
        let k = 2.0 / f64::from(size.max(1));
        hermite(
            hi,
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
    let h = duration / n as f64;
    let pieces = (0..n)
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
        .collect();
    CubicCurve {
        pieces,
        duration,
        end: 1.0,
    }
}

#[cfg(test)]
mod tests;
